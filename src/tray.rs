use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::thread;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    BOOL, ERROR_FILE_NOT_FOUND, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    RegisterPowerSettingNotification, UnregisterPowerSettingNotification, HPOWERNOTIFY,
    POWERBROADCAST_SETTING,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CheckMenuRadioItem, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, EnumWindows,
    GetCursorPos, GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindow, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, KillTimer, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetMenuDefaultItem, SetTimer,
    ShowWindow, TrackPopupMenu, TranslateMessage, CHILDID_SELF, DEVICE_NOTIFY_WINDOW_HANDLE,
    EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_NAMECHANGE, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZESTART, GW_OWNER, HICON, HMENU, LR_DEFAULTCOLOR, MF_BYCOMMAND, MF_CHECKED,
    MF_DISABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, OBJID_WINDOW,
    PBT_APMRESUMEAUTOMATIC, PBT_POWERSETTINGCHANGE, SM_CXSMICON, SW_RESTORE, SW_SHOWNORMAL,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    WM_APP, WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
    WM_NULL, WM_POWERBROADCAST, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
};

use crate::actions::{self, Action, Followup, LastApp, LastSwitch, Live};
use crate::assign;
use crate::autoswitch::{AutoSwitch, SwitchReason};
use crate::config::{log_msg, AppConfig, ProfileDef};
use crate::display::nvidia_driver_version;
use crate::engine::Engine;
use crate::ipc;
use crate::jellyfin::JellyfinWatch;
use crate::winutil::wide_z;

const WM_TRAY: u32 = WM_APP + 1;
const WM_IPC_NOTIFY: u32 = WM_APP + 2;
const WM_IPC_OPEN_LAB: u32 = WM_APP + 3;
const WM_IPC_RELOAD: u32 = WM_APP + 4;
const WM_IPC_APPLY: u32 = WM_APP + 5;
const WM_IPC_LAB_END: u32 = WM_APP + 6;
const WM_AUTO_EVAL: u32 = WM_APP + 7;
const WM_IPC_OPEN_UI: u32 = WM_APP + 8;
const WM_IPC_TOGGLE_AUTO: u32 = WM_APP + 9;
const WM_IPC_MANUAL: u32 = WM_APP + 10;
const WM_HOLD_ENDED: u32 = WM_APP + 11;
const WM_HOLD_EXITED: u32 = WM_APP + 12;
const WM_IPC_ACTION: u32 = WM_APP + 13;

const TIMER_STARTUP: usize = 1;
const TIMER_COLOR_WATCH: usize = 2;
const TIMER_PERIODIC: usize = 3;
const TIMER_DISPLAY_DEBOUNCE: usize = 4;
const TIMER_STANDBY_RESUME: usize = 5;
const TIMER_AUTO_TICK: usize = 6;
const TIMER_OPEN_START_UI: usize = 7;

const HOTKEY_AUTO_TOGGLE_ID: i32 = 0x4000;
const AUTO_TOGGLE_HOTKEY: &str = "Ctrl+Alt+F12";

// Menu command IDs
const CMD_OPEN_DASHBOARD: u32 = 1000;
const CMD_OPEN_LAB: u32 = 1001;
const CMD_TOGGLE_AUTO: u32 = 1002;
const CMD_FIX_NOW: u32 = 1004;
const CMD_OPEN_LOG: u32 = 1006;
const CMD_OPEN_CONFIG: u32 = 1008;
const CMD_RELOAD: u32 = 1009;
const CMD_AUTOSTART: u32 = 1010;
const CMD_EXIT: u32 = 1011;
const CMD_UNASSIGN: u32 = 1012;
const CMD_HOLD: u32 = 1013;
const CMD_RESUME_AUTO: u32 = 1014;
const CMD_PROFILE_BASE: u32 = 2000;
const CMD_ASSIGN_BASE: u32 = 3000;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
// The autostart value keeps the old name so an older install is replaced, not doubled.
const RUN_NAME: &str = "MonitorProfile";

struct OwnedIcon(HICON);
impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

struct OwnedMenu(HMENU);
impl Drop for OwnedMenu {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyMenu(self.0);
            }
        }
    }
}

enum WorkerJob {
    Apply {
        profile: ProfileDef,
        force_lut: bool,
        reason: String,
        quiet_if_no_change: bool,
        allow_in_lab: bool,
    },
    ColorWatch,
    PeriodicCheck,
    RefreshStatus,
    Shutdown,
}

#[derive(Default)]
struct WorkerState {
    pending_apply: Option<WorkerJob>,
    consecutive_applies: u32,
    color_watch: bool,
    periodic: bool,
    refresh_status: bool,
    shutdown: bool,
}

#[derive(Clone)]
struct WorkerTx(Arc<(Mutex<WorkerState>, Condvar)>);

impl WorkerTx {
    fn send(&self, job: WorkerJob) -> Result<(), ()> {
        let (lock, cv) = &*self.0;
        let mut st = lock.lock().map_err(|_| ())?;
        if st.shutdown {
            return Err(());
        }
        match job {
            apply @ WorkerJob::Apply { .. } => st.pending_apply = Some(apply),
            WorkerJob::ColorWatch => st.color_watch = true,
            WorkerJob::PeriodicCheck => st.periodic = true,
            WorkerJob::RefreshStatus => st.refresh_status = true,
            WorkerJob::Shutdown => {
                st.shutdown = true;
                st.pending_apply = None;
                st.color_watch = false;
                st.periodic = false;
                st.refresh_status = false;
            }
        }
        cv.notify_one();
        Ok(())
    }
}

fn next_worker_job(shared: &(Mutex<WorkerState>, Condvar)) -> Option<WorkerJob> {
    let (lock, cv) = shared;
    let mut st = lock.lock().ok()?;
    loop {
        if st.shutdown {
            return None;
        }
        if st.pending_apply.is_some()
            && !(st.consecutive_applies >= 3
                && (st.periodic || st.color_watch || st.refresh_status))
        {
            st.consecutive_applies = st.consecutive_applies.saturating_add(1);
            return st.pending_apply.take();
        }
        st.consecutive_applies = 0;
        if st.periodic {
            st.periodic = false;
            return Some(WorkerJob::PeriodicCheck);
        }
        if st.color_watch {
            st.color_watch = false;
            return Some(WorkerJob::ColorWatch);
        }
        if st.refresh_status {
            st.refresh_status = false;
            return Some(WorkerJob::RefreshStatus);
        }
        st = cv.wait(st).ok()?;
    }
}

fn refresh_caches(
    engine: &Engine,
    status_cache: &Arc<RwLock<String>>,
    displays_cache: &Arc<RwLock<String>>,
) {
    // Compute slow DDC/NVAPI reads completely OUTSIDE the RwLock write guard so IPC never stalls.
    let fresh_status = engine.status_text();
    let fresh_displays =
        serde_json::to_string(&engine.displays_json()).unwrap_or_else(|e| format!("error: {e}"));
    if let Ok(mut w) = status_cache.write() {
        *w = fresh_status;
    }
    if let Ok(mut w) = displays_cache.write() {
        *w = fresh_displays;
    }
}

fn spawn_apply_worker(
    engine: Arc<Engine>,
    last_notified: Arc<Mutex<String>>,
    balloons: Arc<Mutex<VecDeque<String>>>,
    live: Arc<Mutex<Live>>,
    status_cache: Arc<RwLock<String>>,
    displays_cache: Arc<RwLock<String>>,
    hwnd_raw: isize,
) -> (WorkerTx, Option<thread::JoinHandle<()>>) {
    let shared = Arc::new((Mutex::new(WorkerState::default()), Condvar::new()));
    let tx = WorkerTx(Arc::clone(&shared));
    let handle = thread::Builder::new()
        .name("apply-worker".into())
        .spawn(move || {
            while let Some(job) = next_worker_job(&shared) {
                match job {
                    WorkerJob::Apply {
                        profile,
                        force_lut,
                        reason,
                        quiet_if_no_change,
                        allow_in_lab,
                    } => {
                        if engine.lab_active.load(Ordering::Relaxed) && !allow_in_lab {
                            log_msg(&format!(
                                "Skipped profile \"{}\" ({reason}): Color Lab is open",
                                profile.name
                            ));
                        } else {
                            let ch = engine.apply(&profile, force_lut, &reason).lines;
                            refresh_caches(&engine, &status_cache, &displays_cache);
                            if let Ok(mut ln) = last_notified.lock() {
                                ln.clear();
                            }
                            if !(quiet_if_no_change && ch.is_empty()) {
                                let body = if ch.is_empty() {
                                    "Everything already matched.".to_string()
                                } else {
                                    ch.join("\n")
                                };
                                post_balloon(
                                    hwnd_raw,
                                    &balloons,
                                    format!("{}\n{body}", profile.name),
                                );
                            } else {
                                unsafe {
                                    let _ = PostMessageW(
                                        HWND(hwnd_raw as *mut _),
                                        WM_IPC_NOTIFY,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        }
                    }
                    WorkerJob::ColorWatch => {
                        if !engine.lab_active.load(Ordering::Relaxed) {
                            let _ = engine.color_watch();
                        }
                    }
                    WorkerJob::PeriodicCheck => {
                        if !engine.lab_active.load(Ordering::Relaxed) {
                            run_periodic_check_inner(
                                &engine,
                                &last_notified,
                                &balloons,
                                &live,
                                hwnd_raw,
                            );
                            refresh_caches(&engine, &status_cache, &displays_cache);
                        }
                    }
                    WorkerJob::RefreshStatus => {
                        refresh_caches(&engine, &status_cache, &displays_cache);
                    }
                    WorkerJob::Shutdown => break,
                }
            }
        })
        .ok();
    (tx, handle)
}

struct TrayState {
    hwnd: HWND,
    engine: Arc<Engine>,
    jellyfin: Arc<JellyfinWatch>,
    auto_switch: AutoSwitch,
    icon: OwnedIcon,
    registered_hotkeys: Vec<i32>,
    last_targets: String,
    worker_tx: WorkerTx,
    worker_handle: Option<thread::JoinHandle<()>>,
    pending_balloons: Arc<Mutex<VecDeque<String>>>,
    pending_applies: Arc<Mutex<VecDeque<String>>>,
    /// Left to do for actions that came over the pipe.
    pending_followups: Arc<Mutex<Vec<Followup>>>,
    stop: Arc<AtomicBool>,
    /// Shared with the pipe server.
    live: Arc<Mutex<Live>>,
    fg_hook: HWINEVENTHOOK,
    name_hook: HWINEVENTHOOK,
    power_notify: Option<HPOWERNOTIFY>,
    /// Minimize and close hooks, by process of a window that keeps a profile.
    hold_hooks: BTreeMap<u32, [HWINEVENTHOOK; 2]>,
    exit_watched: BTreeSet<u32>,
    start_ui_tab: Option<&'static str>,
}

thread_local! {
    static STATE: RefCell<Option<TrayState>> = const { RefCell::new(None) };
    static HOOK_HWND: RefCell<isize> = const { RefCell::new(0) };
    /// The windows the hold hooks report on.
    static HELD_WINDOWS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

pub fn run(engine: Arc<Engine>, start_ui_tab: Option<&'static str>) {
    let engine_for_jf = Arc::clone(&engine);
    let jellyfin = JellyfinWatch::new(move || {
        engine_for_jf
            .config
            .read()
            .map(|c| c.jellyfin.clone())
            .unwrap_or_default()
    });
    jellyfin.start();

    let mut auto_switch = AutoSwitch::new(Arc::clone(&jellyfin), engine.auto_enabled());
    if let Ok(cfg) = engine.config.read() {
        let displays = engine.displays();
        auto_switch.refresh_monitor(&cfg, &displays);
    }
    auto_switch.track_foreground();

    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap_or_default().into() };
    // Old product name kept: an older install and this build share one window class.
    let class_name: Vec<u16> = "MonitorProfileTrayClass\0".encode_utf16().collect();
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(class_name.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        )
    }) else {
        log_msg("Error: CreateWindowExW failed");
        jellyfin.shutdown();
        return;
    };

    let icon = create_monitor_icon();
    add_tray_icon(hwnd, icon.0, &tray_tooltip(&engine, None, 0));

    let stop = Arc::new(AtomicBool::new(false));
    let pending_balloons: Arc<Mutex<VecDeque<String>>> = Arc::default();
    let pending_applies: Arc<Mutex<VecDeque<String>>> = Arc::default();
    let pending_followups: Arc<Mutex<Vec<Followup>>> = Arc::default();
    let last_notified: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let status_cache: Arc<RwLock<String>> = Arc::new(RwLock::new(String::new()));
    let displays_cache: Arc<RwLock<String>> = Arc::new(RwLock::new(String::new()));
    let live = Arc::new(Mutex::new(Live {
        last_app: auto_switch.last_app.clone(),
        ..Default::default()
    }));
    let (worker_tx, worker_handle) = spawn_apply_worker(
        Arc::clone(&engine),
        Arc::clone(&last_notified),
        Arc::clone(&pending_balloons),
        Arc::clone(&live),
        Arc::clone(&status_cache),
        Arc::clone(&displays_cache),
        hwnd.0 as isize,
    );
    // Warm IPC status/display caches asynchronously right away without blocking startup or pipe.
    let _ = worker_tx.send(WorkerJob::RefreshStatus);
    let power_notify = unsafe {
        RegisterPowerSettingNotification(
            hwnd,
            &GUID_CONSOLE_DISPLAY_STATE,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
        .ok()
    };

    HOOK_HWND.with(|h| {
        if let Ok(mut b) = h.try_borrow_mut() {
            *b = hwnd.0 as isize;
        }
    });
    let fg_hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    let name_hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_NAMECHANGE,
            EVENT_OBJECT_NAMECHANGE,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };

    let last_targets = target_signature(&engine);
    let check_ms = engine
        .config
        .read()
        .map(|c| c.check_interval_seconds.max(30).saturating_mul(1000))
        .unwrap_or(120_000);

    // IPC server (Named Pipe + legacy OpenLab event)
    {
        let hwnd_raw = hwnd.0 as isize;
        let engine_ipc = Arc::clone(&engine);
        let jf_ipc = Arc::clone(&jellyfin);
        let apply_queue = Arc::clone(&pending_applies);
        let live_ipc = Arc::clone(&live);
        let status_cache_ipc = Arc::clone(&status_cache);
        let displays_cache_ipc = Arc::clone(&displays_cache);
        let worker_tx_ipc = worker_tx.clone();
        let followups = Arc::clone(&pending_followups);
        let labs = Arc::new(ipc::LabSessions::default());
        ipc::start_server(Arc::clone(&stop), move |cmd, sender| {
            let hwnd = HWND(hwnd_raw as *mut _);
            if cmd == "noop" {
                return "ok".into();
            }
            if let Some(msg) = posted_message(cmd) {
                unsafe {
                    let _ = PostMessageW(hwnd, msg, WPARAM(0), LPARAM(0));
                }
                return "ok".into();
            }
            if cmd == "lab-start" {
                if sender == 0 {
                    return "error: unidentified client".into();
                }
                if labs.start(sender, &engine_ipc.lab_active)
                    && !watch_color_lab(sender, &labs, &engine_ipc, hwnd_raw)
                {
                    labs.rollback(sender, &engine_ipc.lab_active);
                    return "error: cannot watch Color Lab process".into();
                }
                return "ok".into();
            }
            if cmd == "lab-end" {
                if labs.end(sender, &engine_ipc.lab_active) {
                    unsafe {
                        let _ = PostMessageW(hwnd, WM_IPC_LAB_END, WPARAM(0), LPARAM(0));
                    }
                }
                return "ok".into();
            }
            if cmd == "status" || cmd == ipc::STATUS_NEUTRAL {
                let jellyfin = if cmd == "status" {
                    format!("Jellyfin: {}", jf_ipc.status().text)
                } else {
                    jf_ipc.neutral_line()
                };
                let pause_line = live_ipc
                    .lock()
                    .ok()
                    .and_then(|l| l.paused_remaining_secs)
                    .filter(|&s| s > 0)
                    .map(|s| format!("\nAuto switch paused ({}m remaining)", s.div_ceil(60)))
                    .unwrap_or_default();
                let body = status_cache_ipc
                    .read()
                    .ok()
                    .filter(|s| !s.is_empty())
                    .map(|s| s.clone())
                    .unwrap_or_else(|| {
                        let _ = worker_tx_ipc.send(WorkerJob::RefreshStatus);
                        "Status cache warming up; retry shortly.".into()
                    });
                return format!("{jellyfin}{pause_line}\n{body}");
            }
            if cmd == "display-info" {
                return displays_cache_ipc
                    .read()
                    .ok()
                    .filter(|s| !s.is_empty())
                    .map(|s| s.clone())
                    .unwrap_or_else(|| {
                        let _ = worker_tx_ipc.send(WorkerJob::RefreshStatus);
                        serde_json::json!({"displays": [], "status": "warming_up"}).to_string()
                    });
            }
            if cmd == "jf-status" {
                return jf_ipc.status().to_wire();
            }
            if cmd == ipc::SNAPSHOT {
                return snapshot_reply(&engine_ipc, &live_ipc);
            }
            if let Some(reply) = action_reply(&engine_ipc, &followups, cmd) {
                unsafe {
                    let _ = PostMessageW(hwnd, WM_IPC_ACTION, WPARAM(0), LPARAM(0));
                }
                return reply;
            }
            if let Some(name) = ipc::chosen_profile(cmd) {
                let known = engine_ipc
                    .config
                    .read()
                    .ok()
                    .and_then(|c| c.find_profile(name).map(|p| p.name.clone()));
                if let Some(profile) = known {
                    note_switch(&live_ipc, &profile, &SwitchReason::Window);
                    unsafe {
                        let _ = PostMessageW(hwnd, WM_IPC_MANUAL, WPARAM(0), LPARAM(0));
                    }
                    return "ok".into();
                }
                return format!("error: profile \"{name}\" not found");
            }
            if let Some(name) = cmd.strip_prefix("apply ") {
                let target = name.trim();
                let valid = engine_ipc
                    .config
                    .read()
                    .ok()
                    .and_then(|c| c.find_profile(target).map(|p| p.name.clone()));
                let Some(profile_name) = valid else {
                    return format!("error: profile \"{target}\" not found");
                };
                if let Ok(mut queue) = apply_queue.lock() {
                    if queue.len() >= 16 {
                        return "error: busy".into();
                    }
                    queue.push_back(profile_name);
                }
                unsafe {
                    let _ = PostMessageW(hwnd, WM_IPC_APPLY, WPARAM(0), LPARAM(0));
                }
                return "ok".into();
            }
            "unknown".into()
        });
    }

    let state = TrayState {
        hwnd,
        engine: Arc::clone(&engine),
        jellyfin,
        auto_switch,
        icon,
        registered_hotkeys: Vec::new(),
        last_targets,
        worker_tx,
        worker_handle,
        pending_balloons,
        pending_applies,
        pending_followups,
        stop,
        live,
        fg_hook,
        name_hook,
        power_notify,
        hold_hooks: BTreeMap::new(),
        exit_watched: BTreeSet::new(),
        start_ui_tab,
    };

    STATE.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = Some(state);
        }
    });

    with_state(|st| {
        register_hotkeys(st);
        unsafe {
            SetTimer(st.hwnd, TIMER_STARTUP, 5000, None);
            SetTimer(st.hwnd, TIMER_PERIODIC, check_ms, None);
            SetTimer(st.hwnd, TIMER_AUTO_TICK, 1500, None);
            if st.start_ui_tab.is_some() {
                SetTimer(st.hwnd, TIMER_OPEN_START_UI, 600, None);
            }
        }
    });

    log_msg("Colorway started");

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    STATE.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            if let Some(mut st) = slot.take() {
                st.stop.store(true, Ordering::SeqCst);
                ipc::wake_server_for_shutdown();
                let _ = st.worker_tx.send(WorkerJob::Shutdown);
                if let Some(h) = st.worker_handle.take() {
                    let _ = h.join();
                }
                st.jellyfin.shutdown();
                unregister_hotkeys(&mut st);
                watch_held(&mut st, &[]);
                unsafe {
                    if let Some(notify) = st.power_notify.take() {
                        let _ = UnregisterPowerSettingNotification(notify);
                    }
                    if !st.fg_hook.is_invalid() {
                        let _ = UnhookWinEvent(st.fg_hook);
                    }
                    if !st.name_hook.is_invalid() {
                        let _ = UnhookWinEvent(st.name_hook);
                    }
                }
                remove_tray_icon(st.hwnd);
            }
        }
    });
}

fn snapshot_reply(engine: &Engine, live: &Mutex<Live>) -> String {
    let live = live.lock().map(|l| l.clone()).unwrap_or_default();
    let active = engine.active_profile().map(|p| p.name);
    let auto = engine.auto_enabled();
    let Ok(cfg) = engine.config.read() else {
        return "error: the configuration cannot be read".into();
    };
    serde_json::to_string(&actions::snapshot(&cfg, active, auto, live))
        .unwrap_or_else(|e| format!("error: {e}"))
}

/// An `action` command: checked and saved here, the rest is queued for the window thread,
/// which alone applies profiles. `None` for other commands.
fn action_reply(engine: &Engine, queue: &Mutex<Vec<Followup>>, cmd: &str) -> Option<String> {
    let action = Action::from_command(cmd)?;
    if queue.lock().is_ok_and(|q| q.len() >= 64) {
        return Some("error: busy".into());
    }
    let done = action.and_then(|a| actions::perform(engine, &a));
    Some(match done {
        Ok((reply, followup)) => match queue.lock() {
            Ok(mut queue) => {
                queue.push(followup);
                reply
            }
            Err(_) => "error: the tray cannot take requests".into(),
        },
        Err(e) => format!("error: {e}"),
    })
}

fn follow_up(st: &mut TrayState, followup: Followup) {
    match followup {
        Followup::Apply(name) => {
            st.engine.reload_state();
            let profile = st
                .engine
                .config
                .read()
                .ok()
                .and_then(|c| c.find_profile(&name).cloned());
            if let Some(p) = profile {
                st.auto_switch.manual_override();
                refresh_holds(st);
                note_switch(&st.live, &p.name, &SwitchReason::Assistant);
                run_apply_async(st, p, false, "AI assistant", false);
            }
        }
        Followup::Auto(on) => set_auto(st, on),
        Followup::Pause(minutes) => {
            st.auto_switch
                .pause_for_minutes(minutes, std::time::SystemTime::now());
            sync_pause_live(st);
            update_tray_tooltip(st);
            let msg = if minutes == 0 {
                "Auto switch pause cleared.".to_string()
            } else {
                format!("Auto switch paused for {minutes} minutes.")
            };
            show_balloon(st.hwnd, st.icon.0, &msg);
        }
        Followup::Rules(app) => rules_changed(st, &app),
    }
}

fn note_switch(live: &Mutex<Live>, profile: &str, reason: &SwitchReason) {
    if let Ok(mut live) = live.lock() {
        live.last_switch = Some(LastSwitch {
            profile: profile.to_string(),
            at: chrono::Local::now(),
            reason: reason.to_string(),
        });
    }
}

/// Remembers the window in front and tells the pipe about the app in it.
fn track_foreground(st: &mut TrayState) {
    st.auto_switch.track_foreground();
    if let Ok(mut live) = st.live.lock() {
        live.last_app.clone_from(&st.auto_switch.last_app);
    }
}

/// A Color Lab that crashes sends no `lab-end`; its process handle tells us instead.
fn watch_color_lab(
    pid: u32,
    labs: &Arc<ipc::LabSessions>,
    engine: &Arc<Engine>,
    hwnd_raw: isize,
) -> bool {
    let (labs, engine) = (Arc::clone(labs), Arc::clone(engine));
    let watched = ipc::on_process_exit(pid, move || {
        if labs.exited(pid, &engine.lab_active) {
            log_msg("Color Lab ended unexpectedly");
            unsafe {
                let hwnd = HWND(hwnd_raw as *mut _);
                let _ = PostMessageW(hwnd, WM_IPC_LAB_END, WPARAM(0), LPARAM(0));
            }
        }
    });
    if !watched {
        log_msg("Color Lab process cannot be watched");
    }
    watched
}

/// Explorer broadcasts this when it has (re)built the taskbar; all tray icons are gone then.
fn is_taskbar_created(msg: u32) -> bool {
    static ID: OnceLock<u32> = OnceLock::new();
    // 0 means the registration failed; it is also WM_NULL.
    let id = *ID.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    id != 0 && msg == id
}

/// IPC commands that only hand over to the window thread.
fn posted_message(cmd: &str) -> Option<u32> {
    match cmd {
        "open-ui" => Some(WM_IPC_OPEN_UI),
        "open-lab" => Some(WM_IPC_OPEN_LAB),
        "toggle-auto" => Some(WM_IPC_TOGGLE_AUTO),
        "reload" => Some(WM_IPC_RELOAD),
        ipc::MANUAL_CHOICE => Some(WM_IPC_MANUAL),
        _ => None,
    }
}

/// What an event of a process with a held window means for the window thread.
fn hold_message(
    event: u32,
    hwnd: isize,
    id_object: i32,
    id_child: i32,
    held: &[isize],
) -> Option<u32> {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || !held.contains(&hwnd) {
        return None;
    }
    match event {
        EVENT_SYSTEM_MINIMIZESTART | EVENT_OBJECT_DESTROY => Some(WM_HOLD_ENDED),
        // Closed to the tray, for example; the next look decides.
        EVENT_OBJECT_HIDE => Some(WM_AUTO_EVAL),
        _ => None,
    }
}

unsafe extern "system" fn hold_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let window = hwnd.0 as isize;
    let message = HELD_WINDOWS.with(|held| {
        let held = held.try_borrow().ok()?;
        hold_message(event, window, id_object, id_child, &held)
    });
    let Some(message) = message else {
        return;
    };
    HOOK_HWND.with(|h| {
        if let Ok(tray) = h.try_borrow() {
            let tray = HWND(*tray as *mut _);
            let _ = PostMessageW(tray, message, WPARAM(window as usize), LPARAM(0));
        }
    });
}

/// Hooks the processes of the held windows and drops the hooks no longer needed, so that
/// closing or minimizing one is noticed without looking for it.
fn watch_held(st: &mut TrayState, held: &[(isize, u32)]) {
    HELD_WINDOWS.with(|w| {
        if let Ok(mut w) = w.try_borrow_mut() {
            *w = held.iter().map(|&(window, _)| window).collect();
        }
    });
    st.hold_hooks.retain(|pid, hooks| {
        let keep = held.iter().any(|(_, p)| p == pid);
        if !keep {
            for hook in hooks.iter().filter(|h| !h.is_invalid()) {
                unsafe {
                    let _ = UnhookWinEvent(*hook);
                }
            }
        }
        keep
    });
    for &(_, pid) in held {
        st.hold_hooks.entry(pid).or_insert_with(|| {
            let hook = |first, last| unsafe {
                SetWinEventHook(
                    first,
                    last,
                    None,
                    Some(hold_event_proc),
                    pid,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            [
                hook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZESTART),
                hook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
            ]
        });
        if st.exit_watched.insert(pid) {
            // A killed process may not report its windows any more.
            let tray = st.hwnd.0 as isize;
            let watched = ipc::on_process_exit(pid, move || unsafe {
                let tray = HWND(tray as *mut _);
                let _ = PostMessageW(tray, WM_HOLD_EXITED, WPARAM(pid as usize), LPARAM(0));
            });
            if !watched {
                st.exit_watched.remove(&pid);
            }
        }
    }
}

/// After anything that can start or end a hold.
fn refresh_holds(st: &mut TrayState) {
    let held = st
        .engine
        .config
        .read()
        .map(|c| st.auto_switch.held_windows(&c))
        .unwrap_or_default();
    watch_held(st, &held);
    // The tooltip is rewritten only when the holding app changes; this runs on every
    // title change. A new active profile updates it when the apply reports back.
    let before = st.live.lock().ok().and_then(|l| l.held_by.clone());
    if held_by(st) != before {
        update_tray_tooltip(st);
    }
}

/// Safe non-panicking state accessor (uses `try_borrow_mut` so Win32 re-entrancy can NEVER crash).
fn with_state<F, R>(f: F) -> Option<R>
where
    F: FnOnce(&mut TrayState) -> R,
{
    STATE.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        guard.as_mut().map(f)
    })
}

/// Name changes arrive for every object in the system (list items, tabs, tooltips …); only a
/// new title of the window in front matters.
fn is_relevant_event(
    event: u32,
    hwnd: isize,
    id_object: i32,
    id_child: i32,
    foreground: isize,
) -> bool {
    event != EVENT_OBJECT_NAMECHANGE
        || (hwnd != 0
            && hwnd == foreground
            && id_object == OBJID_WINDOW.0
            && id_child == CHILDID_SELF as i32)
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let foreground = GetForegroundWindow().0 as isize;
    if !is_relevant_event(event, hwnd.0 as isize, id_object, id_child, foreground) {
        return;
    }
    HOOK_HWND.with(|h| {
        if let Ok(b) = h.try_borrow() {
            let raw = *b;
            if raw != 0 {
                let _ = PostMessageW(HWND(raw as *mut _), WM_AUTO_EVAL, WPARAM(0), LPARAM(0));
            }
        }
    });
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            match ev {
                WM_RBUTTONUP => {
                    // IMPORTANT: show_context_menu does NOT hold STATE.borrow_mut() during TrackPopupMenu!
                    show_context_menu_safe(hwnd);
                }
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    with_state(|st| spawn_self_ui(&st.engine, &["--ui", "overview"]));
                }
                NIN_BALLOONUSERCLICK => {
                    with_state(|st| {
                        if let Some(p) = st.engine.active_profile() {
                            run_apply_async(st, p, false, "notification clicked", false);
                        }
                    });
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            let id = wparam.0 as i32;
            with_state(|st| on_hotkey(st, id));
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            let code = wparam.0 as u32;
            if code == PBT_APMRESUMEAUTOMATIC {
                SetTimer(hwnd, TIMER_STANDBY_RESUME, 8000, None);
            } else if code == PBT_POWERSETTINGCHANGE && lparam.0 != 0 {
                let ps = &*(lparam.0 as *const POWERBROADCAST_SETTING);
                // Microsoft Learn: GUID_CONSOLE_DISPLAY_STATE values are 0=Off, 1=On, 2=Dim.
                if ps.PowerSetting == GUID_CONSOLE_DISPLAY_STATE
                    && ps.DataLength >= std::mem::size_of::<u32>() as u32
                    && std::ptr::read_unaligned(ps.Data.as_ptr() as *const u32) == 1
                {
                    SetTimer(hwnd, TIMER_STANDBY_RESUME, 2000, None);
                }
            }
            LRESULT(1)
        }
        WM_DISPLAYCHANGE => {
            SetTimer(hwnd, TIMER_DISPLAY_DEBOUNCE, 6000, None);
            LRESULT(0)
        }
        WM_AUTO_EVAL => {
            with_state(|st| {
                // Also while the automatic is off: a manual choice finds its window, and the
                // app can be assigned.
                track_foreground(st);
                run_auto_eval(st);
            });
            LRESULT(0)
        }
        WM_HOLD_ENDED => {
            with_state(|st| {
                st.auto_switch.end_hold(wparam.0 as isize);
                run_auto_eval(st);
            });
            LRESULT(0)
        }
        WM_HOLD_EXITED => {
            with_state(|st| {
                let pid = wparam.0 as u32;
                st.exit_watched.remove(&pid);
                // Not left to the next check: with the Color Lab open there is none, and
                // the dead process would be watched again at once.
                st.auto_switch.end_holds_of(pid);
                run_auto_eval(st);
            });
            LRESULT(0)
        }
        WM_IPC_OPEN_UI => {
            with_state(|st| spawn_self_ui(&st.engine, &["--ui", "overview"]));
            LRESULT(0)
        }
        WM_IPC_OPEN_LAB => {
            with_state(|st| spawn_self_ui(&st.engine, &["--ui", "lab"]));
            LRESULT(0)
        }
        WM_IPC_TOGGLE_AUTO => {
            with_state(toggle_auto);
            LRESULT(0)
        }
        WM_IPC_MANUAL => {
            with_state(|st| {
                st.auto_switch.manual_override();
                refresh_holds(st);
            });
            LRESULT(0)
        }
        WM_IPC_RELOAD => {
            with_state(reload);
            LRESULT(0)
        }
        WM_IPC_LAB_END => {
            with_state(|st| {
                st.engine.reload_config();
                if let Some(p) = st.engine.active_profile() {
                    run_apply_async(st, p, true, "Color Lab closed", true);
                }
            });
            LRESULT(0)
        }
        WM_IPC_APPLY => {
            with_state(|st| {
                let names: Vec<String> = st
                    .pending_applies
                    .lock()
                    .map(|mut q| q.drain(..).collect())
                    .unwrap_or_default();
                if let Some(name) = names.into_iter().last() {
                    st.engine.reload_state();
                    let prof = st
                        .engine
                        .config
                        .read()
                        .ok()
                        .and_then(|c| c.find_profile(&name).cloned());
                    if let Some(p) = prof {
                        st.auto_switch.manual_override();
                        refresh_holds(st);
                        note_switch(&st.live, &p.name, &SwitchReason::Window);
                        run_apply_async(st, p, false, "Dashboard / IPC", false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_IPC_ACTION => {
            with_state(|st| {
                let queued = st
                    .pending_followups
                    .lock()
                    .map(|mut q| std::mem::take(&mut *q))
                    .unwrap_or_default();
                for followup in queued {
                    follow_up(st, followup);
                }
            });
            LRESULT(0)
        }
        WM_IPC_NOTIFY => {
            with_state(|st| {
                update_tray_tooltip(st);
                let msgs: Vec<String> = st
                    .pending_balloons
                    .lock()
                    .map(|mut q| q.drain(..).collect())
                    .unwrap_or_default();
                for text in msgs {
                    show_balloon(st.hwnd, st.icon.0, &text);
                }
            });
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_STARTUP => {
                    let _ = KillTimer(hwnd, TIMER_STARTUP);
                    with_state(startup_check);
                }
                TIMER_OPEN_START_UI => {
                    let _ = KillTimer(hwnd, TIMER_OPEN_START_UI);
                    with_state(|st| {
                        if let Some(tab) = st.start_ui_tab.take() {
                            spawn_self_ui(&st.engine, &["--ui", tab]);
                        }
                    });
                }
                TIMER_COLOR_WATCH => {
                    with_state(|st| run_color_watch_async(st));
                }
                TIMER_PERIODIC => {
                    with_state(|st| run_periodic_check_async(st));
                }
                TIMER_DISPLAY_DEBOUNCE => {
                    let _ = KillTimer(hwnd, TIMER_DISPLAY_DEBOUNCE);
                    with_state(on_display_changed);
                }
                TIMER_STANDBY_RESUME => {
                    let _ = KillTimer(hwnd, TIMER_STANDBY_RESUME);
                    with_state(|st| {
                        if let Some(p) = st.engine.active_profile() {
                            note_switch(&st.live, &p.name, &SwitchReason::Standby);
                            run_apply_async(st, p, true, "after standby", true);
                        }
                    });
                }
                TIMER_AUTO_TICK => {
                    with_state(|st| {
                        let had_pause = st.auto_switch.has_pause();
                        let paused_now = st
                            .auto_switch
                            .pause_remaining_secs(std::time::SystemTime::now());
                        if had_pause {
                            sync_pause_live(st);
                        }
                        if st.auto_switch.enabled
                            && (had_pause
                                || st.auto_switch.has_pending_candidate()
                                || st.jellyfin.current().is_some())
                        {
                            run_auto_eval(st);
                            if had_pause && paused_now == 0 {
                                sync_pause_live(st);
                                update_tray_tooltip(st);
                            }
                        } else if had_pause && paused_now == 0 {
                            sync_pause_live(st);
                            update_tray_tooltip(st);
                        }
                    });
                }
                _ => {}
            }
            LRESULT(0)
        }
        m if is_taskbar_created(m) => {
            with_state(|st| {
                let held = held_by(st);
                let paused_mins = paused_minutes(st);
                let tip = tray_tooltip(&st.engine, held.as_deref(), paused_mins);
                add_tray_icon(st.hwnd, st.icon.0, &tip);
            });
            LRESULT(0)
        }
        WM_COMMAND => LRESULT(0),
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Snapshot of menu items built BEFORE calling `TrackPopupMenu`, so `STATE` is NEVER borrowed
/// during the nested Win32 modal menu message loop!
struct MenuSnapshot {
    active_name: Option<String>,
    auto_enabled: bool,
    paused_mins: u64,
    profiles: Vec<ProfileDef>,
    assign: AssignEntry,
}

/// The "Assign …" entry of the tray menu, for the app used last.
#[derive(Debug, PartialEq)]
enum AssignEntry {
    NoApp,
    NotAssignable {
        label: String,
    },
    Submenu {
        app: String,
        label: String,
        current: Option<String>,
        /// "Keep while running".
        hold: bool,
    },
}

fn assign_entry(cfg: &AppConfig, last_app: Option<&LastApp>) -> AssignEntry {
    let Some(app) = last_app else {
        return AssignEntry::NoApp;
    };
    let name = menu_text(&short_app(&app.exe));
    if assign::not_assignable(&app.exe).is_some() {
        return AssignEntry::NotAssignable {
            label: format!("{name} cannot be assigned"),
        };
    }
    let rule = assign::assigned_rule(cfg, &app.exe);
    AssignEntry::Submenu {
        app: app.exe.clone(),
        label: format!("Assign {name} to"),
        current: rule.map(|r| cfg.profile_name(&r.profile)),
        hold: rule.is_some_and(|r| r.hold),
    }
}

/// Long program names would make the menu very wide.
fn short_app(name: &str) -> String {
    if name.chars().count() <= 32 {
        return name.to_string();
    }
    let mut cut: String = name.chars().take(32).collect();
    cut.push('…');
    cut
}

fn show_context_menu_safe(hwnd: HWND) {
    // Step 1: Take snapshot under a brief borrow, then DROP borrow immediately
    let Some(snap) = with_state(|st| {
        // Before SetForegroundWindow below puts our own window in front.
        track_foreground(st);
        let active_name = st.engine.active_profile().map(|p| p.name);
        let (profiles, assign) = st
            .engine
            .config
            .read()
            .map(|c| {
                let assign = assign_entry(&c, st.auto_switch.last_app.as_ref());
                (c.profiles.clone(), assign)
            })
            .unwrap_or_else(|_| (Vec::new(), AssignEntry::NoApp));
        MenuSnapshot {
            active_name,
            auto_enabled: st.auto_switch.enabled,
            paused_mins: paused_minutes(st),
            profiles,
            assign,
        }
    }) else {
        return;
    };

    // Step 2: Run modal Win32 TrackPopupMenu with ZERO RefCell borrows held!
    let cmd = unsafe {
        let Ok(raw_menu) = CreatePopupMenu() else {
            return;
        };
        let owned_menu = OwnedMenu(raw_menu);
        let menu = owned_menu.0;
        let append = |m, flags, id: usize, text: &str| {
            let w = wide_z(text);
            let _ = AppendMenuW(m, flags, id, PCWSTR(w.as_ptr()));
        };

        append(
            menu,
            MF_STRING | MF_DISABLED | MF_GRAYED,
            0,
            &menu_text(&format!(
                "Active: {}",
                snap.active_name.as_deref().unwrap_or("-")
            )),
        );
        let separator = |m| {
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        };
        let checked = |on: bool| if on { MF_CHECKED } else { Default::default() };
        separator(menu);

        for (i, p) in snap.profiles.iter().enumerate() {
            let name = menu_text(&p.name);
            let label = match &p.hotkey {
                Some(hk) if !hk.is_empty() => format!("{name}\t{hk}"),
                _ => name,
            };
            append(menu, MF_STRING, (CMD_PROFILE_BASE as usize) + i, &label);
        }
        let active = snap
            .profiles
            .iter()
            .position(|p| snap.active_name.as_deref() == Some(p.name.as_str()));
        if let Some(i) = active {
            let _ = CheckMenuRadioItem(
                menu,
                CMD_PROFILE_BASE,
                CMD_PROFILE_BASE + snap.profiles.len() as u32 - 1,
                CMD_PROFILE_BASE + i as u32,
                MF_BYCOMMAND.0,
            );
        }
        separator(menu);

        append(
            menu,
            MF_STRING | checked(snap.auto_enabled),
            CMD_TOGGLE_AUTO as usize,
            &format!("Auto switch\t{AUTO_TOGGLE_HOTKEY}"),
        );
        if snap.paused_mins > 0 {
            append(
                menu,
                MF_STRING,
                CMD_RESUME_AUTO as usize,
                &format!("Resume auto switch ({}m left)", snap.paused_mins),
            );
        }
        match &snap.assign {
            AssignEntry::NoApp => append(
                menu,
                MF_STRING | MF_DISABLED | MF_GRAYED,
                0,
                "Assign app to profile",
            ),
            AssignEntry::NotAssignable { label } => {
                append(menu, MF_STRING | MF_DISABLED | MF_GRAYED, 0, label)
            }
            AssignEntry::Submenu {
                label,
                current,
                hold,
                ..
            } => {
                let Ok(sub) = CreatePopupMenu() else { return };
                for (i, p) in snap.profiles.iter().enumerate() {
                    let id = (CMD_ASSIGN_BASE as usize) + i;
                    append(sub, MF_STRING, id, &menu_text(&p.name));
                }
                let chosen = current
                    .as_deref()
                    .and_then(|c| snap.profiles.iter().position(|p| p.name == c));
                if let Some(i) = chosen {
                    let _ = CheckMenuRadioItem(
                        sub,
                        CMD_ASSIGN_BASE,
                        CMD_ASSIGN_BASE + snap.profiles.len() as u32 - 1,
                        CMD_ASSIGN_BASE + i as u32,
                        MF_BYCOMMAND.0,
                    );
                }
                separator(sub);
                let unassigned = if current.is_none() {
                    MF_DISABLED | MF_GRAYED
                } else {
                    Default::default()
                };
                append(
                    sub,
                    MF_STRING | unassigned | checked(*hold),
                    CMD_HOLD as usize,
                    "Keep while running",
                );
                append(
                    sub,
                    MF_STRING | unassigned,
                    CMD_UNASSIGN as usize,
                    "Remove assignment",
                );
                let w = wide_z(label);
                if AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(w.as_ptr())).is_err() {
                    let _ = DestroyMenu(sub);
                }
            }
        }
        append(menu, MF_STRING, CMD_FIX_NOW as usize, "Check and fix now");
        separator(menu);

        append(
            menu,
            MF_STRING,
            CMD_OPEN_DASHBOARD as usize,
            "Open Colorway",
        );
        let _ = SetMenuDefaultItem(menu, CMD_OPEN_DASHBOARD, 0);
        append(menu, MF_STRING, CMD_OPEN_LAB as usize, "Color Lab");
        separator(menu);

        let Ok(files) = CreatePopupMenu() else { return };
        append(
            files,
            MF_STRING | checked(autostart_enabled()),
            CMD_AUTOSTART as usize,
            "Start with Windows",
        );
        append(
            files,
            MF_STRING,
            CMD_OPEN_CONFIG as usize,
            "Open config file",
        );
        append(files, MF_STRING, CMD_OPEN_LOG as usize, "Open log file");
        append(
            files,
            MF_STRING,
            CMD_RELOAD as usize,
            "Reload configuration",
        );
        let fw = wide_z("Settings and files");
        if AppendMenuW(menu, MF_POPUP, files.0 as usize, PCWSTR(fw.as_ptr())).is_err() {
            let _ = DestroyMenu(files);
        }
        separator(menu);
        append(menu, MF_STRING, CMD_EXIT as usize, "Exit");

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let picked = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        )
        .0 as u32;
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        picked
    };

    // Step 3: Handle chosen command cleanly
    if cmd == CMD_EXIT {
        log_msg("Colorway exited");
        // DestroyWindow synchronously invokes WM_DESTROY -> call outside with_state!
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    }

    with_state(|st| match cmd {
        0 => {}
        CMD_OPEN_DASHBOARD => spawn_self_ui(&st.engine, &["--ui", "overview"]),
        CMD_OPEN_LAB => spawn_self_ui(&st.engine, &["--ui", "lab"]),
        CMD_TOGGLE_AUTO => toggle_auto(st),
        CMD_RESUME_AUTO => {
            st.auto_switch
                .pause_for_minutes(0, std::time::SystemTime::now());
            sync_pause_live(st);
            update_tray_tooltip(st);
            show_balloon(st.hwnd, st.icon.0, "Auto switch pause cleared.");
        }
        CMD_FIX_NOW => {
            if let Some(p) = st.engine.active_profile() {
                run_apply_async(st, p, true, "manual", false);
            }
        }
        CMD_OPEN_LOG => open_file(&st.engine.paths.log()),
        CMD_OPEN_CONFIG => open_file(&st.engine.paths.config()),
        CMD_RELOAD => {
            reload(st);
            if st.engine.config_problem().is_none() {
                show_balloon(st.hwnd, st.icon.0, "Configuration reloaded");
            }
        }
        CMD_AUTOSTART => {
            if let Err(e) = set_autostart(!autostart_enabled()) {
                show_balloon(st.hwnd, st.icon.0, &format!("Autostart not changed: {e}"));
            }
        }
        c if c >= CMD_PROFILE_BASE && (c - CMD_PROFILE_BASE) < snap.profiles.len() as u32 => {
            let p = snap.profiles[(c - CMD_PROFILE_BASE) as usize].clone();
            st.auto_switch.manual_override();
            refresh_holds(st);
            note_switch(&st.live, &p.name, &SwitchReason::TrayMenu);
            run_apply_async(st, p, false, "menu", false);
        }
        CMD_HOLD => {
            if let AssignEntry::Submenu { app, hold, .. } = &snap.assign {
                let saved = st
                    .engine
                    .try_change_config(|cfg| assign::set_hold(cfg, app, !hold));
                match saved {
                    Ok(()) => reload(st),
                    Err(e) => show_balloon(
                        st.hwnd,
                        st.icon.0,
                        &format!("Could not save the assignment: {e}"),
                    ),
                }
            }
        }
        CMD_UNASSIGN => {
            if let AssignEntry::Submenu { app, .. } = &snap.assign {
                assign_from_tray(st, app, None);
            }
        }
        c if c >= CMD_ASSIGN_BASE && (c - CMD_ASSIGN_BASE) < snap.profiles.len() as u32 => {
            if let AssignEntry::Submenu { app, .. } = &snap.assign {
                let profile = &snap.profiles[(c - CMD_ASSIGN_BASE) as usize].name;
                assign_from_tray(st, app, Some(profile));
            }
        }
        _ => {}
    });
}

/// Assigns `app` to `profile`, or removes its assignment with `None`.
fn assign_from_tray(st: &mut TrayState, app: &str, profile: Option<&str>) {
    let saved = st.engine.try_change_config(|cfg| match profile {
        Some(p) => assign::assign(cfg, app, p).map(|_| format!("{app} now uses {p}.")),
        None => assign::unassign(cfg, app).map(|_| format!("Removed the assignment for {app}.")),
    });
    match saved {
        Ok(done) => {
            log_msg(&done);
            show_balloon(st.hwnd, st.icon.0, &done);
            rules_changed(st, app);
        }
        Err(e) => show_balloon(
            st.hwnd,
            st.icon.0,
            &format!("Could not save the assignment: {e}"),
        ),
    }
}

/// After the assignment of `app` was changed and saved.
fn rules_changed(st: &mut TrayState, app: &str) {
    st.auto_switch.assignment_changed(app);
    reload(st);
}

/// Menu and IPC reload.
fn reload(st: &mut TrayState) {
    st.engine.reload_config();
    st.engine.reload_state();
    let enabled = st.engine.auto_enabled();
    let displays = st.engine.displays();
    if let Ok(cfg) = st.engine.config.read() {
        st.auto_switch.reload(&cfg, &displays, enabled);
        let check_ms = cfg.check_interval_seconds.max(30).saturating_mul(1000);
        unsafe {
            SetTimer(st.hwnd, TIMER_PERIODIC, check_ms, None);
        }
    }
    register_hotkeys(st);
    update_tray_tooltip(st);
    let _ = st.worker_tx.send(WorkerJob::RefreshStatus);
    show_config_problem(st);
    // Restarts a delay that the reload dropped; the timer only runs with a candidate.
    run_auto_eval(st);
}

fn show_config_problem(st: &TrayState) {
    if let Some(problem) = st.engine.config_problem() {
        show_balloon(st.hwnd, st.icon.0, &problem);
    }
}

fn startup_check(st: &mut TrayState) {
    show_config_problem(st);
    repair_autostart(&st.engine.paths.dir);
    let drv = nvidia_driver_version();
    let mut reason = String::from("start");
    let mut updated = false;
    // Logged by `update_state`; the profile is applied either way.
    let _ = st.engine.update_state(|state| {
        if let (Some(old), Some(new)) = (&state.last_driver_version, &drv) {
            if old != new {
                reason = format!("start after driver update {old} → {new}");
                updated = true;
            }
        }
        state.last_driver_version = drv;
    });

    if let Some(p) = st.engine.active_profile() {
        if updated {
            note_switch(&st.live, &p.name, &SwitchReason::DriverUpdate);
        }
        run_apply_async(st, p, false, &reason, true);
    } else {
        let _ = st.worker_tx.send(WorkerJob::RefreshStatus);
    }

    unsafe {
        SetTimer(st.hwnd, TIMER_COLOR_WATCH, 15_000, None);
    }
}

fn on_display_changed(st: &mut TrayState) {
    let now = target_signature(&st.engine);
    if now == st.last_targets {
        return;
    }
    log_msg(&format!(
        "Monitors changed: [{}] → [{}]",
        st.last_targets, now
    ));
    st.last_targets = now;
    if let Ok(cfg) = st.engine.config.read() {
        let displays = st.engine.displays();
        st.auto_switch.refresh_monitor(&cfg, &displays);
    }
    if let Some(p) = st.engine.active_profile() {
        note_switch(&st.live, &p.name, &SwitchReason::DisplayReconnected);
        run_apply_async(st, p, false, "display reconnected", true);
    } else {
        let _ = st.worker_tx.send(WorkerJob::RefreshStatus);
    }
}

fn run_auto_eval(st: &mut TrayState) {
    switch_if_due(st);
    refresh_holds(st);
}

fn switch_if_due(st: &mut TrayState) {
    if st.engine.lab_active.load(Ordering::Relaxed) || !st.auto_switch.enabled {
        return;
    }
    let cfg = match st.engine.config.read() {
        Ok(c) => c.clone(),
        Err(_) => return,
    };
    let active_name = st.engine.active_profile().map(|p| p.name);
    if let Some((target_name, reason)) = st.auto_switch.evaluate(&cfg, active_name.as_deref()) {
        if let Some(p) = cfg.find_profile(&target_name).cloned() {
            note_switch(&st.live, &p.name, &reason);
            let log = format!("Auto switch – {}", reason.log_text());
            run_apply_async(st, p, false, &log, false);
        }
    }
}

fn run_color_watch_async(st: &TrayState) {
    if st.engine.lab_active.load(Ordering::Relaxed) {
        return;
    }
    let _ = st.worker_tx.send(WorkerJob::ColorWatch);
}

fn run_periodic_check_async(st: &TrayState) {
    if st.engine.lab_active.load(Ordering::Relaxed) {
        return;
    }
    let _ = st.worker_tx.send(WorkerJob::PeriodicCheck);
}

fn run_periodic_check_inner(
    engine: &Arc<Engine>,
    last_notified: &Arc<Mutex<String>>,
    balloons: &Arc<Mutex<VecDeque<String>>>,
    live: &Arc<Mutex<Live>>,
    hwnd_raw: isize,
) {
    let Some(profile) = engine.active_profile() else {
        return;
    };

    let drv = nvidia_driver_version();
    let driver_changed =
        engine
            .state
            .read()
            .ok()
            .and_then(|s| match (&s.last_driver_version, &drv) {
                (Some(old), Some(new)) if old != new => Some((old.clone(), new.clone())),
                _ => None,
            });

    if let Some((old, new)) = driver_changed {
        let _ = engine.update_state(|s| s.last_driver_version = Some(new.clone()));
        note_switch(live, &profile.name, &SwitchReason::DriverUpdate);
        let ch = engine
            .apply(&profile, true, &format!("driver update {old} → {new}"))
            .lines;
        let msg = if ch.is_empty() {
            format!("NVIDIA driver {new} detected, profile re-applied.")
        } else {
            format!(
                "NVIDIA driver {new} detected, profile re-applied:\n{}",
                ch.join("\n")
            )
        };
        post_balloon(hwnd_raw, balloons, msg);
        return;
    }

    let diffs = engine.verify(&profile);
    let key = diffs.join("|");
    if let Ok(mut last) = last_notified.lock() {
        if !diffs.is_empty() && *last != key {
            log_msg(&format!("Differences from profile: {}", diffs.join("; ")));
            post_balloon(
                hwnd_raw,
                balloons,
                format!(
                    "Differences from profile (click to fix):\n{}",
                    diffs.join("\n")
                ),
            );
        }
        *last = key;
    }
}

fn run_apply_async(
    st: &TrayState,
    profile: ProfileDef,
    force_lut: bool,
    reason: &str,
    quiet_if_no_change: bool,
) {
    let _ = st.worker_tx.send(WorkerJob::Apply {
        profile,
        force_lut,
        reason: reason.to_string(),
        quiet_if_no_change,
        allow_in_lab: false,
    });
}

fn post_balloon(hwnd_raw: isize, queue: &Mutex<VecDeque<String>>, msg: String) {
    if let Ok(mut q) = queue.lock() {
        if q.len() >= 8 {
            q.pop_front();
        }
        q.push_back(msg);
    }
    unsafe {
        let _ = PostMessageW(
            HWND(hwnd_raw as *mut _),
            WM_IPC_NOTIFY,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

fn on_hotkey(st: &mut TrayState, id: i32) {
    if id == HOTKEY_AUTO_TOGGLE_ID {
        toggle_auto(st);
        return;
    }
    let prof = st
        .engine
        .config
        .read()
        .ok()
        .and_then(|c| c.profiles.get((id - 1) as usize).cloned());
    if let Some(p) = prof {
        st.auto_switch.manual_override();
        refresh_holds(st);
        note_switch(&st.live, &p.name, &SwitchReason::Hotkey);
        let reason = format!("Hotkey {}", p.hotkey.as_deref().unwrap_or(""));
        run_apply_async(st, p, false, &reason, false);
    }
}

fn toggle_auto(st: &mut TrayState) {
    let on = !st.auto_switch.enabled;
    set_auto(st, on);
}

fn set_auto(st: &mut TrayState, on: bool) {
    st.auto_switch.set_enabled(on);
    refresh_holds(st);
    let saved = st.engine.set_auto_enabled(on);
    let word = if on { "on" } else { "off" };
    match &saved {
        Ok(()) => log_msg(&format!("Auto switch {word}")),
        Err(e) => log_msg(&format!("Auto switch {word}, saving failed: {e}")),
    }
    show_balloon(st.hwnd, st.icon.0, &auto_switch_message(on, &saved));
}

fn auto_switch_message(on: bool, saved: &Result<(), String>) -> String {
    match saved {
        Ok(()) if on => "Auto switch on: movies and games are detected.".into(),
        Ok(()) => "Auto switch off: profiles change only by hotkey or menu.".into(),
        Err(e) => format!(
            "Auto switch {} for now only. Not saved: {e}",
            if on { "on" } else { "off" }
        ),
    }
}

fn register_hotkeys(st: &mut TrayState) {
    unregister_hotkeys(st);
    let profiles = st
        .engine
        .config
        .read()
        .map(|c| c.profiles.clone())
        .unwrap_or_default();

    for (i, p) in profiles.iter().enumerate() {
        let Some(ref hk) = p.hotkey else { continue };
        if hk.trim().is_empty() {
            continue;
        }
        match parse_hotkey(hk) {
            Some((mods, vk)) => {
                let id = (i + 1) as i32;
                let ok = unsafe { RegisterHotKey(st.hwnd, id, mods | MOD_NOREPEAT, vk).is_ok() };
                if ok {
                    st.registered_hotkeys.push(id);
                } else {
                    log_msg(&format!("Hotkey {hk} is already taken"));
                }
            }
            None => log_msg(&format!("Hotkey \"{hk}\" cannot be read")),
        }
    }

    if let Some((mods, vk)) = parse_hotkey(AUTO_TOGGLE_HOTKEY) {
        let ok = unsafe {
            RegisterHotKey(st.hwnd, HOTKEY_AUTO_TOGGLE_ID, mods | MOD_NOREPEAT, vk).is_ok()
        };
        if ok {
            st.registered_hotkeys.push(HOTKEY_AUTO_TOGGLE_ID);
        } else {
            log_msg(&format!("Hotkey {AUTO_TOGGLE_HOTKEY} is already taken"));
        }
    }
}

fn unregister_hotkeys(st: &mut TrayState) {
    for &id in &st.registered_hotkeys {
        unsafe {
            let _ = UnregisterHotKey(st.hwnd, id);
        }
    }
    st.registered_hotkeys.clear();
}

pub fn parse_hotkey(text: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut vk = 0u32;
    for raw in text.split('+') {
        let part = raw.trim();
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "strg" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" | "umschalt" => mods |= MOD_SHIFT,
            "win" => mods |= MOD_WIN,
            other => {
                vk = parse_vk(other)?;
            }
        }
    }
    if vk == 0 {
        None
    } else {
        Some((mods, vk))
    }
}

fn parse_vk(key: &str) -> Option<u32> {
    if let Some(num) = key.strip_prefix('f') {
        if let Ok(n) = num.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x6F + n);
            }
        }
    }
    if key.len() == 1 {
        let b = key.as_bytes()[0].to_ascii_uppercase();
        if b.is_ascii_alphanumeric() {
            return Some(b as u32);
        }
    }
    match key {
        "home" | "pos1" => Some(0x24),
        "end" | "ende" => Some(0x23),
        "insert" | "einfg" => Some(0x2D),
        "delete" | "entf" => Some(0x2E),
        "pageup" => Some(0x21),
        "pagedown" => Some(0x22),
        "space" => Some(0x20),
        _ => None,
    }
}

struct WindowSearch {
    pid: u32,
    found: Option<HWND>,
}

unsafe extern "system" fn find_child_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let search = &mut *(lparam.0 as *mut WindowSearch);
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.0.is_null()) {
        return BOOL(1);
    }
    let mut win_pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
    if win_pid == search.pid {
        let mut title = [0u16; 32];
        let len = GetWindowTextW(hwnd, &mut title) as usize;
        if String::from_utf16_lossy(&title[..len]) == "Colorway" {
            search.found = Some(hwnd);
            return BOOL(0);
        }
    }
    BOOL(1)
}

fn focus_window_of_pid(pid: u32) -> bool {
    let mut search = WindowSearch { pid, found: None };
    unsafe {
        let _ = EnumWindows(
            Some(find_child_window_proc),
            LPARAM(&mut search as *mut WindowSearch as isize),
        );
        let Some(hwnd) = search.found else {
            return false;
        };
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
        true
    }
}

fn spawn_self_ui(engine: &Engine, args: &[&str]) {
    static UI_CHILD: OnceLock<Mutex<Option<std::process::Child>>> = OnceLock::new();
    let slot = UI_CHILD.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        if let Some(child) = guard.as_mut() {
            match child.try_wait() {
                Ok(None) => {
                    // Intentionally focuses the single open Colorway window (even if another tab
                    // was requested) so unsaved Color Lab edits are never silently discarded.
                    if !focus_window_of_pid(child.id()) {
                        log_msg("UI process is already running without a visible Colorway window");
                    }
                    return;
                }
                _ => {
                    *guard = None;
                }
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            let mut cmd = Command::new(exe);
            cmd.args(args);
            cmd.arg("--config-dir").arg(&engine.paths.dir);
            if let Ok(child) = cmd.spawn() {
                *guard = Some(child);
            }
        }
    }
}

pub fn open_file(path: &std::path::Path) {
    if !path.exists() {
        let _ = std::fs::write(path, b"");
    }
    let p: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let op: Vec<u16> = "open\0".encode_utf16().collect();
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(p.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn target_signature(engine: &Engine) -> String {
    let mut labels: Vec<String> = engine
        .displays()
        .into_iter()
        .map(|d| {
            let id = crate::display::extract_edid_id(&d.device_path)
                .unwrap_or_else(|| d.label().to_string());
            format!("{id}:{}", d.target_id)
        })
        .collect();
    labels.sort();
    labels.join(",")
}

/// In menu text a single "&" underlines the next letter and is not shown itself.
fn menu_text(text: &str) -> String {
    text.replace('&', "&&")
}

fn paused_minutes(st: &mut TrayState) -> u64 {
    let secs = st
        .auto_switch
        .pause_remaining_secs(std::time::SystemTime::now());
    if let Ok(mut l) = st.live.lock() {
        l.paused_remaining_secs = (secs > 0).then_some(secs);
    }
    secs.div_ceil(60)
}

fn sync_pause_live(st: &mut TrayState) {
    let _ = paused_minutes(st);
}

fn tray_tooltip(engine: &Engine, held_by: Option<&str>, paused_mins: u64) -> String {
    let active = engine.active_profile().map(|p| p.name);
    tooltip_text(active.as_deref(), held_by, paused_mins)
}

fn tooltip_text(active: Option<&str>, held_by: Option<&str>, paused_mins: u64) -> String {
    let active = active.unwrap_or("-");
    let mut base = match held_by {
        Some(app) => format!("Colorway — {active}, held by {app}"),
        None => format!("Colorway — {active}"),
    };
    if paused_mins > 0 {
        base.push_str(&format!(", auto paused ({paused_mins}m)"));
    }
    base
}

/// The app that keeps the active profile; also told to the pipe.
fn held_by(st: &TrayState) -> Option<String> {
    let active = st.engine.active_profile().map(|p| p.name);
    let held = st
        .engine
        .config
        .read()
        .ok()
        .and_then(|c| st.auto_switch.held_by(&c, active.as_deref()));
    if let Ok(mut live) = st.live.lock() {
        live.held_by.clone_from(&held);
    }
    held
}

fn update_tray_tooltip(st: &mut TrayState) {
    let held = held_by(st);
    let paused_mins = paused_minutes(st);
    let tip = tray_tooltip(&st.engine, held.as_deref(), paused_mins);
    let mut nid = make_nid(st.hwnd, st.icon.0);
    nid.uFlags = NIF_TIP;
    fill_wide(&mut nid.szTip, &tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn add_tray_icon(hwnd: HWND, icon: HICON, tip: &str) {
    let mut nid = make_nid(hwnd, icon);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    fill_wide(&mut nid.szTip, tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn remove_tray_icon(hwnd: HWND) {
    let nid = make_nid(hwnd, HICON::default());
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn show_balloon(hwnd: HWND, icon: HICON, text: &str) {
    let mut nid = make_nid(hwnd, icon);
    nid.uFlags = NIF_INFO;
    fill_wide(&mut nid.szInfoTitle, "Colorway");
    fill_wide(&mut nid.szInfo, text);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn make_nid(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        hIcon: icon,
        ..Default::default()
    }
}

fn fill_wide(dst: &mut [u16], text: &str) {
    dst.fill(0);
    for (i, ch) in text
        .encode_utf16()
        .take(dst.len().saturating_sub(1))
        .enumerate()
    {
        dst[i] = ch;
    }
}

/// The images of `assets/icon.ico`, hand-fitted for the small sizes.
const APP_ICON: &[u8] = include_bytes!("../assets/icon.ico");

/// The image of an `.ico` file for a wanted size: the smallest one that is large enough,
/// else the largest.
fn icon_image(ico: &[u8], wanted: u32) -> Option<&[u8]> {
    let long = |at: usize| Some(u32::from_le_bytes(ico.get(at..at + 4)?.try_into().ok()?));
    let count = u16::from_le_bytes(ico.get(4..6)?.try_into().ok()?);
    let entries = (0..usize::from(count)).filter_map(|i| {
        let at = 6 + 16 * i;
        // A width of 0 stands for 256.
        let width = match *ico.get(at)? {
            0 => 256,
            w => u32::from(w),
        };
        let (size, offset) = (long(at + 8)? as usize, long(at + 12)? as usize);
        let end = offset.checked_add(size)?;
        Some((width, ico.get(offset..end)?))
    });
    entries
        .min_by_key(|&(width, _)| (width < wanted, width.abs_diff(wanted)))
        .map(|(_, image)| image)
}

fn create_monitor_icon() -> OwnedIcon {
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
    let icon = icon_image(APP_ICON, size as u32).and_then(|image| unsafe {
        // 0x00030000: the icon format version Windows expects.
        CreateIconFromResourceEx(image, true, 0x0003_0000, size, size, LR_DEFAULTCOLOR).ok()
    });
    if icon.is_none() {
        log_msg("Error: the tray icon could not be created");
    }
    OwnedIcon(icon.unwrap_or_default())
}

pub fn autostart_enabled() -> bool {
    let key_w: Vec<u16> = RUN_KEY.encode_utf16().chain(Some(0)).collect();
    let name_w: Vec<u16> = RUN_NAME.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_w.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let exists =
            RegQueryValueExW(hkey, PCWSTR(name_w.as_ptr()), None, None, None, None).is_ok();
        let _ = RegCloseKey(hkey);
        exists
    }
}

/// The command line stored in the Run value, if there is one.
fn run_value() -> Option<String> {
    let key_w: Vec<u16> = RUN_KEY.encode_utf16().chain(Some(0)).collect();
    let name_w: Vec<u16> = RUN_NAME.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_w.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .ok()
        .ok()?;
        let mut buf = [0u16; 1024];
        let mut size = std::mem::size_of_val(&buf) as u32;
        let mut kind = REG_VALUE_TYPE::default();
        let read = RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        read.ok().ok()?;
        // Only the plain string this program writes; anything else was set by hand.
        if kind != REG_SZ {
            return None;
        }
        let len = (size as usize / 2).min(buf.len());
        let text = String::from_utf16_lossy(&buf[..len]);
        Some(text.trim_end_matches('\0').to_string())
    }
}

/// The program a Run value starts: the quoted path, or the text up to and including ".exe".
fn run_target(value: &str) -> &str {
    let value = value.trim();
    match value.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(rest),
        None => match value.to_ascii_lowercase().find(".exe") {
            Some(at) => &value[..at + 4],
            None => value,
        },
    }
}

fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// The upgrade case only: an autostart for the old MonitorProfile.exe, or for a program
/// that is gone, in this program's own folder. A target in any other folder is a choice
/// the user made (or another copy) and stays.
fn autostart_needs_repair(
    value: &str,
    own_exe: &std::path::Path,
    exists: impl Fn(&std::path::Path) -> bool,
) -> bool {
    let target = std::path::Path::new(run_target(value));
    if same_path(target, own_exe) {
        return false;
    }
    let same_folder = match (target.parent(), own_exe.parent()) {
        (Some(a), Some(b)) => same_path(a, b),
        _ => false,
    };
    let legacy = target
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("MonitorProfile.exe"));
    same_folder && (legacy || !exists(target))
}

/// Called once at tray start: points an outdated autostart at this program. Runs with
/// `--config-dir` (development and tests) leave the autostart alone.
fn repair_autostart(config_dir: &std::path::Path) {
    let Ok(own_exe) = std::env::current_exe() else {
        return;
    };
    if !own_exe.parent().is_some_and(|d| same_path(d, config_dir)) {
        return;
    }
    let Some(value) = run_value() else {
        return;
    };
    if autostart_needs_repair(&value, &own_exe, |p| p.is_file()) {
        match write_run_value(RUN_KEY, true) {
            Ok(()) => log_msg("Autostart now starts this program"),
            Err(e) => log_msg(&format!("Autostart could not be updated: {e}")),
        }
    }
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    let word = if on { "on" } else { "off" };
    let written = write_run_value(RUN_KEY, on);
    match &written {
        Ok(()) => log_msg(&format!("Autostart {word}")),
        Err(e) => log_msg(&format!("Autostart {word} failed: {e}")),
    }
    written
}

fn write_run_value(key: &str, on: bool) -> Result<(), String> {
    let key_w: Vec<u16> = key.encode_utf16().chain(Some(0)).collect();
    let name_w: Vec<u16> = RUN_NAME.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_w.as_ptr()),
            0,
            KEY_WRITE,
            &mut hkey,
        )
        .ok()
        .map_err(|e| e.to_string())?;
        let written = if on {
            std::env::current_exe()
                .map_err(|e| e.to_string())
                .and_then(|exe| {
                    // --tray: quiet start, so a second autostart does not open the window.
                    let val = format!("\"{}\" --tray", exe.to_string_lossy());
                    let val_w: Vec<u16> = val.encode_utf16().chain(Some(0)).collect();
                    let bytes = std::slice::from_raw_parts(
                        val_w.as_ptr() as *const u8,
                        val_w.len() * std::mem::size_of::<u16>(),
                    );
                    RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), 0, REG_SZ, Some(bytes))
                        .ok()
                        .map_err(|e| e.to_string())
                })
        } else {
            match RegDeleteValueW(hkey, PCWSTR(name_w.as_ptr())) {
                // No value means it is off already.
                ERROR_FILE_NOT_FOUND => Ok(()),
                rc => rc.ok().map_err(|e| e.to_string()),
            }
        };
        let _ = RegCloseKey(hkey);
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tray_icon_comes_from_the_embedded_file() {
        let png = b"\x89PNG";
        for (wanted, width) in [(16, 16), (20, 24), (24, 24), (32, 32), (500, 256)] {
            let image = icon_image(APP_ICON, wanted).unwrap();
            assert!(image.starts_with(png), "{wanted}");
            // The width in the PNG header.
            let found = u32::from_be_bytes(image[16..20].try_into().unwrap());
            assert_eq!(found, width, "{wanted}");
        }
        assert_eq!(icon_image(&APP_ICON[..10], 16), None);
    }

    #[test]
    fn an_autostart_that_cannot_be_written_says_so() {
        // Opening a key that does not exist fails and creates nothing.
        const MISSING: &str = r"Software\MonitorProfile-test\missing";
        assert!(write_run_value(MISSING, true).is_err());
        assert!(write_run_value(MISSING, false).is_err());
    }

    #[test]
    fn only_an_old_autostart_in_this_folder_is_moved_to_this_program() {
        use std::path::Path;
        let present = |_: &Path| true;
        let missing = |_: &Path| false;
        let own = Path::new(r"X:\app\Colorway.exe");
        let old = r#""X:\app\MonitorProfile.exe" --tray"#;
        assert_eq!(run_target(old), r"X:\app\MonitorProfile.exe");
        assert_eq!(
            run_target(r"X:\Program Files\c\Colorway.EXE --tray"),
            r"X:\Program Files\c\Colorway.EXE"
        );
        // Upgrade in place: the old program in the same folder, any letter case.
        assert!(autostart_needs_repair(old, own, present));
        assert!(autostart_needs_repair(&old.to_uppercase(), own, present));
        // A program in this folder that is gone.
        assert!(autostart_needs_repair(r#""X:\app\Gone.exe""#, own, missing));
        // Already this program.
        let this = r#""x:\APP\colorway.exe" --tray"#;
        assert!(!autostart_needs_repair(this, own, missing));
        // Another folder, old or new name, present or gone: another copy or the user's choice.
        let elsewhere = r#""Y:\old\MonitorProfile.exe" --tray"#;
        assert!(!autostart_needs_repair(elsewhere, own, present));
        assert!(!autostart_needs_repair(elsewhere, own, missing));
        let copy = r#""Y:\c\Colorway.exe""#;
        assert!(!autostart_needs_repair(copy, own, missing));
    }

    #[test]
    fn an_unsaved_switch_is_not_announced_as_done() {
        let saved = auto_switch_message(true, &Ok(()));
        assert_eq!(saved, "Auto switch on: movies and games are detected.");
        assert_eq!(
            auto_switch_message(false, &Err("locked".into())),
            "Auto switch off for now only. Not saved: locked"
        );
    }

    #[test]
    fn dashboard_choice_reaches_the_window_thread() {
        assert_eq!(posted_message(ipc::MANUAL_CHOICE), Some(WM_IPC_MANUAL));
        assert_eq!(posted_message("reload"), Some(WM_IPC_RELOAD));
        assert_eq!(posted_message("status"), None);
    }

    #[test]
    fn recognises_the_message_of_a_restarted_explorer() {
        let msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        assert!(is_taskbar_created(msg));
        assert!(!is_taskbar_created(0));
        assert!(!is_taskbar_created(WM_TIMER));
    }

    #[test]
    fn only_a_new_title_of_the_window_in_front_counts() {
        let title = |hwnd, object, child| {
            is_relevant_event(EVENT_OBJECT_NAMECHANGE, hwnd, object, child, 7)
        };
        assert!(title(7, OBJID_WINDOW.0, 0));
        // Another window, an object inside the window, a child element, no window.
        assert!(!title(8, OBJID_WINDOW.0, 0));
        assert!(!title(7, -4, 0));
        assert!(!title(7, OBJID_WINDOW.0, 3));
        assert!(!is_relevant_event(EVENT_OBJECT_NAMECHANGE, 0, 0, 0, 0));
        assert!(is_relevant_event(EVENT_SYSTEM_FOREGROUND, 8, 0, 0, 7));
    }

    #[test]
    fn an_ampersand_in_a_profile_name_shows_in_the_menu() {
        assert_eq!(menu_text("Movies & HDR games"), "Movies && HDR games");
        assert_eq!(menu_text("Desktop"), "Desktop");
    }

    fn app(exe: &str) -> LastApp {
        LastApp {
            exe: exe.into(),
            path: String::new(),
            title: String::new(),
        }
    }

    #[test]
    fn the_assign_entry_has_three_forms() {
        let mut cfg = AppConfig::default_with_monitors(Vec::new());
        assert_eq!(assign_entry(&cfg, None), AssignEntry::NoApp);
        assert_eq!(
            assign_entry(&cfg, Some(&app("chrome.exe"))),
            AssignEntry::NotAssignable {
                label: "chrome.exe cannot be assigned".into()
            }
        );
        let submenu = |current: Option<&str>, hold| AssignEntry::Submenu {
            app: "R&D.exe".into(),
            label: "Assign R&&D.exe to".into(),
            current: current.map(String::from),
            hold,
        };
        assert_eq!(
            assign_entry(&cfg, Some(&app("R&D.exe"))),
            submenu(None, false)
        );
        assign::assign(&mut cfg, "r&d.exe", "Desktop").unwrap();
        assert_eq!(
            assign_entry(&cfg, Some(&app("R&D.exe"))),
            submenu(Some("Desktop"), false)
        );
        assign::set_hold(&mut cfg, "r&d.exe", true).unwrap();
        assert_eq!(
            assign_entry(&cfg, Some(&app("R&D.exe"))),
            submenu(Some("Desktop"), true)
        );
    }

    #[test]
    fn long_app_names_are_cut_in_the_menu() {
        let long = format!("{}.exe", "a".repeat(40));
        assert_eq!(short_app(&long), format!("{}…", "a".repeat(32)));
        assert_eq!(short_app("game.exe"), "game.exe");
    }

    #[test]
    fn a_switch_is_remembered_with_its_reason() {
        let live = Mutex::new(Live::default());
        note_switch(&live, "Desktop", &SwitchReason::TrayMenu);
        let last = live.lock().unwrap().last_switch.clone().unwrap();
        assert_eq!(last.profile, "Desktop");
        assert_eq!(last.reason, "chosen in the tray menu");
    }

    #[test]
    fn only_a_held_window_can_end_its_hold() {
        let held = [7, 8];
        let on = |event, hwnd| hold_message(event, hwnd, OBJID_WINDOW.0, 0, &held);
        assert_eq!(on(EVENT_SYSTEM_MINIMIZESTART, 7), Some(WM_HOLD_ENDED));
        assert_eq!(on(EVENT_OBJECT_DESTROY, 8), Some(WM_HOLD_ENDED));
        assert_eq!(on(EVENT_OBJECT_HIDE, 7), Some(WM_AUTO_EVAL));
        // Showing a window, other windows of the process, parts inside a window.
        assert_eq!(on(EVENT_OBJECT_DESTROY + 1, 7), None);
        assert_eq!(on(EVENT_OBJECT_DESTROY, 9), None);
        assert_eq!(hold_message(EVENT_OBJECT_DESTROY, 7, -4, 0, &held), None);
        assert_eq!(
            hold_message(EVENT_OBJECT_HIDE, 7, OBJID_WINDOW.0, 2, &held),
            None
        );
    }

    #[test]
    fn an_action_from_the_pipe_is_checked_and_queued() {
        use crate::config::{AppPaths, PROFILE_DESKTOP};
        let dir = std::env::temp_dir().join(format!("mp-test-queue-{}", std::process::id()));
        let cfg = AppConfig::default_with_monitors(Vec::new());
        let engine = Engine::for_test(AppPaths { dir }, cfg);
        let queue = Mutex::new(Vec::new());
        let apply = |p: &str| Action::Apply { profile: p.into() }.command();
        let reply = |cmd: &str| action_reply(&engine, &queue, cmd);

        assert_eq!(reply("reload"), None);
        for bad in [apply("Nope"), "action {}".to_string()] {
            assert!(reply(&bad).unwrap().starts_with("error: "), "{bad}");
        }
        assert!(queue.lock().unwrap().is_empty());
        reply(&apply(PROFILE_DESKTOP)).unwrap();
        assert_eq!(
            *queue.lock().unwrap(),
            [Followup::Apply(PROFILE_DESKTOP.into())]
        );
    }

    #[test]
    fn the_tooltip_names_the_app_that_holds() {
        assert_eq!(
            tooltip_text(Some("Game"), Some("game.exe"), 0),
            "Colorway — Game, held by game.exe"
        );
        assert_eq!(
            tooltip_text(Some("Desktop"), None, 15),
            "Colorway — Desktop, auto paused (15m)"
        );
        assert_eq!(tooltip_text(None, None, 0), "Colorway — -");
    }

    #[test]
    fn hotkey_parser_supports_german_and_english_modifiers() {
        let (m, vk) = parse_hotkey("Ctrl+Alt+F1").unwrap();
        assert_eq!(m, MOD_CONTROL | MOD_ALT);
        assert_eq!(vk, 0x70);

        let (m2, vk2) = parse_hotkey("Strg+Umschalt+F12").unwrap();
        assert_eq!(m2, MOD_CONTROL | MOD_SHIFT);
        assert_eq!(vk2, 0x7B);
    }

    #[test]
    fn apply_worker_coalesces_to_last_profile_and_auto_hotkey_does_not_collide() {
        const { assert!(HOTKEY_AUTO_TOGGLE_ID > 1000) };
        let shared = Arc::new((Mutex::new(WorkerState::default()), Condvar::new()));
        let tx = WorkerTx(Arc::clone(&shared));
        let make = |name: &str| WorkerJob::Apply {
            profile: ProfileDef {
                name: name.into(),
                hotkey: None,
                settings: BTreeMap::new(),
            },
            force_lut: false,
            reason: "test".into(),
            quiet_if_no_change: false,
            allow_in_lab: false,
        };
        tx.send(make("A")).unwrap();
        tx.send(WorkerJob::ColorWatch).unwrap();
        tx.send(make("B")).unwrap();
        tx.send(WorkerJob::ColorWatch).unwrap();
        match next_worker_job(&shared).unwrap() {
            WorkerJob::Apply { profile, .. } => assert_eq!(profile.name, "B"),
            _ => panic!("expected Apply(B)"),
        }
        assert!(matches!(
            next_worker_job(&shared),
            Some(WorkerJob::ColorWatch)
        ));
        // Shutdown must discard queued Apply jobs immediately.
        tx.send(make("C")).unwrap();
        tx.send(WorkerJob::Shutdown).unwrap();
        assert!(next_worker_job(&shared).is_none());
    }
}

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
};

use crate::actions::LastApp;
use crate::config::{AppConfig, AutoRule};
use crate::display::{utf16_z, Display};
use crate::jellyfin::{JellyfinWatch, Playing};

/// Taskbar and tray flyout: passed on the way to the tray icon.
const TASKBAR_CLASSES: [&str; 4] = [
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflowXamlIsland",
];

/// Alt+Tab and task view, shown on the way to another window.
const SWITCHER_CLASSES: [&str; 4] = [
    "XamlExplorerHostIslandWindow",
    "ForegroundStaging",
    "MultitaskingViewFrame",
    "TaskSwitcherWnd",
];

/// Start menu and Search.
const FLYOUT_PROCESSES: [&str; 3] = [
    "StartMenuExperienceHost.exe",
    "SearchHost.exe",
    "SearchApp.exe",
];

/// The desktop. A choice by hand can belong to it, but it is no app to assign.
const DESKTOP_CLASSES: [&str; 2] = ["Progman", "WorkerW"];

/// Notification centre and quick settings.
const SHELL_PANEL_PROCESS: &str = "ShellExperienceHost.exe";

/// Why a profile became active. `Display` is the wording of "Last switch: …".
#[derive(Debug, Clone, PartialEq)]
pub enum SwitchReason {
    Rule {
        rule: String,
        app: String,
    },
    Default,
    Jellyfin {
        title: String,
        range: String,
    },
    /// "Keep while running": `app` is still open, so its profile stands in for the default.
    Held {
        app: String,
    },
    Window,
    TrayMenu,
    Hotkey,
    /// Asked for over `--mcp`.
    Assistant,
    Standby,
    DriverUpdate,
    DisplayReconnected,
}

impl SwitchReason {
    /// The wording in log.txt for a switch of the automatic. Media titles are redacted.
    pub fn log_text(&self) -> String {
        match self {
            Self::Rule { rule, app } => format!("{rule}: {app}"),
            Self::Default => "no game or movie in the foreground".into(),
            Self::Jellyfin { range, .. } => format!("Jellyfin playback ({range})"),
            other => other.to_string(),
        }
    }
}

/// Start of the words for `SwitchReason::Jellyfin`; what follows names the title.
pub const JELLYFIN_REASON: &str = "Jellyfin: ";

impl std::fmt::Display for SwitchReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rule { rule, app } => write!(f, "rule “{rule}” matched {app}"),
            Self::Default => f.write_str("no rule matched, default profile"),
            Self::Jellyfin { title, range } => {
                write!(f, "{JELLYFIN_REASON}{title} ({range})")
            }
            Self::Held { app } => write!(f, "kept while {app} is open"),
            Self::Window => f.write_str("chosen in the window"),
            Self::TrayMenu => f.write_str("chosen in the tray menu"),
            Self::Hotkey => f.write_str("hotkey"),
            Self::Assistant => f.write_str("chosen by an AI assistant"),
            Self::Standby => f.write_str("restored after standby"),
            Self::DriverUpdate => f.write_str("restored after a driver update"),
            Self::DisplayReconnected => f.write_str("restored after a display reconnected"),
        }
    }
}

/// Foreground window: exe name, full path, title, GDI monitor name, process id, class.
type Foreground = (String, String, String, Option<String>, u32, String);

/// A window that matched a rule while it was in front. If that rule has `Hold`, it keeps
/// its profile while it stays open on the watched monitor.
struct Matched {
    window: isize,
    pid: u32,
    exe: String,
    path: String,
    title: String,
    /// The rule's profile has been active for this window.
    reached: bool,
}

/// What the decision logic sees of Windows and Jellyfin.
struct Observed {
    /// Set only while a Jellyfin client window is visible on the monitored display.
    playing: Option<Playing>,
    foreground: Option<Foreground>,
}

pub struct AutoSwitch {
    own_pid: u32,
    /// Image path of this program; dashboard, Color Lab and test pattern run from it too.
    own_exe: String,
    pub enabled: bool,
    pub last_seen: String,
    monitor_gdi_name: Option<String>,
    candidate: Option<String>,
    candidate_reason: Option<SwitchReason>,
    candidate_since: Option<Instant>,
    manual_window: isize,
    /// Last window in front that belonged neither to this program nor to the Windows shell UI.
    last_app_window: isize,
    /// The app to offer for an assignment; tracked also while the automatic is off.
    pub last_app: Option<LastApp>,
    /// Windows that matched a rule, the one that matched last at the end.
    matched: Vec<Matched>,
    jellyfin: Arc<JellyfinWatch>,
    /// Temporary runtime-only pause deadline (`SystemTime` stays accurate across standby/hibernate).
    pause_until: Option<std::time::SystemTime>,
}

impl AutoSwitch {
    pub fn new(jellyfin: Arc<JellyfinWatch>, enabled: bool) -> Self {
        Self {
            own_pid: std::process::id(),
            own_exe: process_image_path(std::process::id()),
            enabled,
            last_seen: "-".into(),
            monitor_gdi_name: None,
            candidate: None,
            candidate_reason: None,
            candidate_since: None,
            manual_window: 0,
            last_app_window: 0,
            last_app: None,
            matched: Vec::new(),
            jellyfin,
            pause_until: None,
        }
    }

    /// Temporarily pauses automatic switching for `1..=480` minutes without changing `auto.enabled`.
    /// Passing `0` clears the pause immediately.
    pub fn pause_for_minutes(&mut self, minutes: u64, now: std::time::SystemTime) {
        if minutes == 0 {
            self.pause_until = None;
            return;
        }
        let clamped = minutes.clamp(1, 480);
        self.pause_until = Some(now + std::time::Duration::from_secs(clamped * 60));
        self.reset();
    }

    pub fn has_pause(&self) -> bool {
        self.pause_until.is_some()
    }

    pub fn pause_remaining_secs(&mut self, now: std::time::SystemTime) -> u64 {
        let Some(until) = self.pause_until else {
            return 0;
        };
        let max_pause = std::time::Duration::from_secs(480 * 60);
        match until.duration_since(now) {
            Ok(d) if d <= max_pause && !d.is_zero() => (d.as_millis() as u64).div_ceil(1000),
            Ok(d) if d > max_pause => {
                // Guard against backwards system-clock jumps freezing auto-switch indefinitely.
                self.pause_until = None;
                0
            }
            _ => {
                self.pause_until = None;
                0
            }
        }
    }

    pub fn is_paused(&mut self, now: std::time::SystemTime) -> bool {
        self.pause_remaining_secs(now) > 0
    }

    pub fn refresh_monitor(&mut self, cfg: &AppConfig, displays: &[Display]) {
        let Some(ref key) = cfg.auto.monitor else {
            self.monitor_gdi_name = displays.first().map(|d| d.gdi_name.clone());
            return;
        };
        self.monitor_gdi_name = displays
            .iter()
            .find(|d| d.def.as_ref().map(|x| x.key == *key).unwrap_or(false))
            .map(|d| d.gdi_name.clone());
    }

    /// After config and state were read again. A manual choice stays.
    pub fn reload(&mut self, cfg: &AppConfig, displays: &[Display], enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.end_holds();
        }
        self.reset();
        self.refresh_monitor(cfg, displays);
    }

    pub fn reset(&mut self) {
        self.candidate = None;
        self.candidate_reason = None;
        self.candidate_since = None;
    }

    /// Remembers the window in front. Call it on foreground changes and before the tray
    /// window takes the foreground.
    pub fn track_foreground(&mut self) {
        let hwnd = unsafe { GetForegroundWindow() };
        let front = self.app_window(hwnd);
        self.note_app_window(front);
        if front != 0 {
            if let Some(info) = foreground_info(hwnd) {
                self.note_last_app(&info);
            }
        }
    }

    /// Keeps the previous app for our own windows, the shell UI and the desktop.
    fn note_last_app(&mut self, (exe, path, title, _, pid, class): &Foreground) {
        if exe.is_empty()
            || self.filter_app_window(1, *pid, path, class) == 0
            || DESKTOP_CLASSES.contains(&class.as_str())
            || exe.eq_ignore_ascii_case(SHELL_PANEL_PROCESS)
        {
            return;
        }
        self.last_app = Some(LastApp {
            exe: exe.clone(),
            path: path.clone(),
            title: title.clone(),
        });
    }

    /// Switching it to what it already is changes nothing.
    pub fn set_enabled(&mut self, on: bool) {
        if self.enabled != on {
            self.enabled = on;
            self.reset();
            self.end_holds();
        }
    }

    pub fn end_holds(&mut self) {
        self.matched.clear();
    }

    /// The process is gone, and its windows with it.
    pub fn end_holds_of(&mut self, pid: u32) {
        self.matched.retain(|m| m.pid != pid);
    }

    /// The window was minimized or destroyed.
    pub fn end_hold(&mut self, window: isize) {
        self.matched.retain(|m| m.window != window);
    }

    /// `title_of` gives the title of a window that is still open on the watched monitor.
    fn prune_holds(&mut self, title_of: impl Fn(isize, u32) -> Option<String>) {
        self.matched
            .retain_mut(|m| match title_of(m.window, m.pid) {
                Some(title) => {
                    m.title = title;
                    true
                }
                None => false,
            });
    }

    /// Windows whose closing or minimizing has to be noticed, with their process ids.
    pub fn held_windows(&self, cfg: &AppConfig) -> Vec<(isize, u32)> {
        self.matched
            .iter()
            .filter(|m| {
                cfg.auto
                    .rule_for(&m.exe, &m.path, &m.title)
                    .is_some_and(|r| r.hold)
            })
            .map(|m| (m.window, m.pid))
            .collect()
    }

    /// The app that matched last among those that hold, and its profile.
    fn holder(&self, cfg: &AppConfig) -> Option<(String, String)> {
        self.matched
            .iter()
            .rev()
            .filter(|m| m.reached)
            .find_map(|m| {
                let rule = cfg.auto.rule_for(&m.exe, &m.path, &m.title)?;
                let profile = cfg.find_profile(&rule.profile).filter(|_| rule.hold)?;
                Some((m.exe.clone(), profile.name.clone()))
            })
    }

    /// The app that keeps the active profile, if one does.
    pub fn held_by(&self, cfg: &AppConfig, active_profile: Option<&str>) -> Option<String> {
        self.holder(cfg)
            .filter(|(_, profile)| self.enabled && active_profile == Some(profile.as_str()))
            .map(|(app, _)| app)
    }

    /// Puts the window in front at the end of the list, or drops it if no rule matches it.
    fn note_match(
        &mut self,
        cfg: &AppConfig,
        window: isize,
        (exe, path, title, _, pid, _): &Foreground,
        rule: Option<&AutoRule>,
        active_profile: Option<&str>,
    ) {
        let before = self.matched.iter().position(|m| m.window == window);
        let reached = before.map(|i| self.matched.remove(i).reached) == Some(true);
        let Some(rule) = rule else {
            return;
        };
        self.matched.push(Matched {
            window,
            pid: *pid,
            exe: exe.clone(),
            path: path.clone(),
            title: title.clone(),
            reached: reached
                || cfg
                    .find_profile(&rule.profile)
                    .is_some_and(|p| active_profile == Some(p.name.as_str())),
        });
    }

    /// `app` was assigned or unassigned: a choice by hand for one of its windows gives way
    /// to the rule.
    pub fn assignment_changed(&mut self, app: &str) {
        self.assignment_changed_with(app, window_exe);
    }

    fn assignment_changed_with(&mut self, app: &str, exe_of: impl Fn(isize) -> Option<String>) {
        if self.manual_window != 0
            && exe_of(self.manual_window).is_some_and(|e| e.eq_ignore_ascii_case(app))
        {
            self.manual_window = 0;
        }
    }

    /// `hwnd` as a number, or 0 if it is no window a manual choice can belong to.
    fn app_window(&self, hwnd: HWND) -> isize {
        if hwnd.0.is_null() {
            return 0;
        }
        let mut pid = 0u32;
        let mut class = [0u16; 64];
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            GetClassNameW(hwnd, &mut class);
        }
        self.filter_app_window(
            hwnd.0 as isize,
            pid,
            &process_image_path(pid),
            &utf16_z(&class),
        )
    }

    /// Daemon, dashboard, Color Lab or test pattern.
    fn is_own(&self, pid: u32, path: &str) -> bool {
        pid == self.own_pid || (!path.is_empty() && path.eq_ignore_ascii_case(&self.own_exe))
    }

    fn filter_app_window(&self, window: isize, pid: u32, path: &str, class: &str) -> isize {
        if pid == 0
            || self.is_own(pid, path)
            || TASKBAR_CLASSES.contains(&class)
            || is_shell_flyout(path, class)
        {
            0
        } else {
            window
        }
    }

    fn note_app_window(&mut self, window: isize) {
        if window != 0 {
            self.last_app_window = window;
        }
    }

    /// A profile chosen by hand holds while the window it was made for stays in front.
    pub fn manual_override(&mut self) {
        let front = self.app_window(unsafe { GetForegroundWindow() });
        self.manual_override_for(front);
    }

    /// `front` is 0 if one of our own windows, shell UI or nothing is in front; the choice
    /// then belongs to the window used before.
    fn manual_override_for(&mut self, front: isize) {
        self.note_app_window(front);
        self.reset();
        self.end_holds();
        self.manual_window = self.last_app_window;
    }

    /// Evaluates current foreground & Jellyfin playback.
    /// Returns `Some((profile_name, reason))` once hysteresis delay has elapsed.
    pub fn evaluate(
        &mut self,
        cfg: &AppConfig,
        active_profile: Option<&str>,
    ) -> Option<(String, SwitchReason)> {
        if self.is_paused(std::time::SystemTime::now()) {
            return None;
        }
        let hwnd = unsafe { GetForegroundWindow() };
        let front = self.app_window(hwnd);
        self.note_app_window(front);
        let jellyfin = Arc::clone(&self.jellyfin);
        let watched = self.monitor_gdi_name.clone().unwrap_or_default();
        let open = |window, pid| open_window_title(window, pid, &watched);
        self.prune_holds(open);
        let switch = self.decide(cfg, active_profile, front, Instant::now(), |target_gdi| {
            Observed {
                // Fix Bug 4: looked up even if the foreground window is temporarily null!
                playing: jellyfin
                    .current()
                    .filter(|_| client_visible_on_monitor(&cfg.jellyfin.clients, target_gdi)),
                foreground: foreground_info(hwnd),
            }
        });
        // The window in front may be on its way to the taskbar.
        self.prune_holds(open);
        switch
    }

    /// `evaluate` without Win32 calls or a clock of its own. `window` is the app window in
    /// front (see `app_window`). `observe` gets the monitored GDI name and is only called
    /// if a switch is possible at all.
    fn decide(
        &mut self,
        cfg: &AppConfig,
        active_profile: Option<&str>,
        window: isize,
        now: Instant,
        observe: impl FnOnce(&str) -> Observed,
    ) -> Option<(String, SwitchReason)> {
        if !self.enabled {
            return None;
        }
        let target_gdi = self.monitor_gdi_name.as_deref()?;

        if self.manual_window != 0 {
            // Our own windows, shell UI or no window at all do not end a manual choice.
            if window == 0 || window == self.manual_window {
                return None;
            }
            self.manual_window = 0;
        }

        let seen = observe(target_gdi);
        let mut want: Option<String> = None;
        let mut reason: Option<SwitchReason> = None;

        // 1. Jellyfin active locally AND a Jellyfin client window is visible on the monitored display
        if let Some(jf) = seen.playing {
            want = Some(if jf.hdr {
                cfg.jellyfin.hdr_profile.clone()
            } else {
                cfg.jellyfin.sdr_profile.clone()
            });
            reason = Some(SwitchReason::Jellyfin {
                title: jf.title,
                range: jf.range,
            });
        }

        if let Some(front) = seen.foreground {
            let (exe, path, title, gdi, pid, class) = &front;
            if self.is_own(*pid, path) || is_shell_flyout(path, class) {
                self.reset();
                return None;
            }
            self.last_seen = format!(
                "{exe} “{}” on {}",
                short(title),
                gdi.as_deref().unwrap_or("?")
            );
            // Rules apply only on the watched monitor.
            let watched = gdi
                .as_deref()
                .is_some_and(|g| g.eq_ignore_ascii_case(target_gdi));
            let rule = cfg.auto.rule_for(exe, path, title).filter(|_| watched);
            if window != 0 {
                self.note_match(cfg, window, &front, rule, active_profile);
            }

            if want.is_none() {
                if !watched {
                    self.reset();
                    return None;
                }
                if let Some(r) = rule {
                    want = Some(r.profile.clone());
                    reason = Some(SwitchReason::Rule {
                        rule: r.name.clone(),
                        app: exe.clone(),
                    });
                } else {
                    want = cfg.auto.default_profile.clone();
                    reason = Some(SwitchReason::Default);
                    // "Keep while running": instead of the return to the default profile.
                    // Without one, or with one that no longer exists, there is no return.
                    let returns = want.as_deref().and_then(|n| cfg.find_profile(n)).is_some();
                    if let Some((app, profile)) = self.holder(cfg).filter(|_| returns) {
                        want = Some(profile);
                        reason = Some(SwitchReason::Held { app });
                    }
                }
            }
        } else if want.is_none() {
            self.reset();
            return None;
        }

        // A reference may still carry an old default name; one to no profile does nothing.
        let resolve = |name: &str| cfg.find_profile(name).map(|p| p.name.as_str());
        let Some(want) = want.as_deref().and_then(resolve).map(String::from) else {
            self.reset();
            return None;
        };
        if active_profile == Some(want.as_str()) {
            self.reset();
            return None;
        }

        let held = |r: &Option<SwitchReason>| matches!(r, Some(SwitchReason::Held { .. }));
        if self.candidate.as_deref() != Some(want.as_str()) {
            self.candidate = Some(want);
            self.candidate_reason = reason;
            self.candidate_since = Some(now);
            return None;
        }
        // The same profile for another cause. Between a hold and anything else the delay
        // differs, so it starts again.
        if held(&self.candidate_reason) != held(&reason) {
            self.candidate_since = Some(now);
        }
        self.candidate_reason = reason;

        let default = cfg.auto.default_profile.as_deref().and_then(resolve);
        let is_return = default == Some(want.as_str()) || held(&self.candidate_reason);
        let delay = Duration::from_secs(if is_return {
            cfg.auto.return_delay_seconds as u64
        } else {
            cfg.auto.switch_delay_seconds as u64
        });

        if self
            .candidate_since
            .map(|t| now.saturating_duration_since(t) < delay)
            .unwrap_or(true)
        {
            return None;
        }

        let final_reason = self.candidate_reason.take();
        self.reset();
        if matches!(final_reason, Some(SwitchReason::Rule { .. })) {
            if let Some(m) = self.matched.iter_mut().find(|m| m.window == window) {
                m.reached = true;
            }
        }
        Some((want, final_reason?))
    }

    pub fn has_pending_candidate(&self) -> bool {
        self.candidate.is_some()
    }
}

/// Alt+Tab, task view, Start menu or Search.
fn is_shell_flyout(path: &str, class: &str) -> bool {
    let exe = Path::new(path).file_name().and_then(|s| s.to_str());
    SWITCHER_CLASSES.contains(&class)
        || exe.is_some_and(|e| FLYOUT_PROCESSES.iter().any(|f| f.eq_ignore_ascii_case(e)))
}

fn short(s: &str) -> String {
    if s.chars().count() <= 40 {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(40).collect();
        out.push('…');
        out
    }
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

/// Checks in a SINGLE EnumWindows pass whether any matching client process has a visible,
/// non-minimized, titled window on `target_gdi`. Zero system-wide process snapshots!
fn client_visible_on_monitor(clients: &[String], target_gdi: &str) -> bool {
    if clients.is_empty() {
        return false;
    }
    struct Ctx<'a> {
        clients: &'a [String],
        target_gdi: &'a str,
        found: bool,
    }
    unsafe extern "system" fn enum_cb(hwnd: HWND, data: LPARAM) -> BOOL {
        let ctx = &mut *(data.0 as *mut Ctx<'_>);
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || is_cloaked(hwnd) {
            return BOOL(1);
        }
        if GetWindowTextLengthW(hwnd) == 0 {
            return BOOL(1);
        }
        // Check monitor first (very cheap) before opening process handle
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(hmon, &mut mi.monitorInfo as *mut _).as_bool() {
            return BOOL(1);
        }
        let dev = utf16_z(&mi.szDevice);
        if !dev.eq_ignore_ascii_case(ctx.target_gdi) {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return BOOL(1);
        }
        if let Some(exe) = process_exe_name(pid) {
            if ctx.clients.iter().any(|c| c.eq_ignore_ascii_case(&exe)) {
                ctx.found = true;
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    let mut ctx = Ctx {
        clients,
        target_gdi,
        found: false,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.found
}

fn process_image_path(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
                .is_ok();
        let _ = CloseHandle(h);
        if ok {
            utf16_z(&buf[..len as usize])
        } else {
            String::new()
        }
    }
}

/// The title of a window that is still open, not minimized and on `target_gdi`.
fn open_window_title(window: isize, pid: u32, target_gdi: &str) -> Option<String> {
    let hwnd = HWND(window as *mut _);
    unsafe {
        if !IsWindow(hwnd).as_bool()
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
            || is_cloaked(hwnd)
        {
            return None;
        }
    }
    // The handle of a closed window can be given to a new one.
    let (_, _, title, gdi, owner, _) = foreground_info(hwnd)?;
    let watched = gdi.is_some_and(|g| g.eq_ignore_ascii_case(target_gdi));
    (owner == pid && watched).then_some(title)
}

/// File name of the program a window belongs to.
fn window_exe(window: isize) -> Option<String> {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(HWND(window as *mut _), Some(&mut pid));
    }
    (pid != 0).then(|| process_exe_name(pid)).flatten()
}

fn process_exe_name(pid: u32) -> Option<String> {
    let path = process_image_path(pid);
    if path.is_empty() {
        return None;
    }
    Path::new(&path)
        .file_name()
        .and_then(|s| s.to_str())
        .map(String::from)
}

fn foreground_info(hwnd: HWND) -> Option<Foreground> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return None;
    }

    let mut class = [0u16; 64];
    unsafe {
        GetClassNameW(hwnd, &mut class);
    }

    let mut title_buf = [0u16; 512];
    let title_len = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
    let title = if title_len > 0 {
        utf16_z(&title_buf[..title_len as usize])
    } else {
        String::new()
    };

    let path = process_image_path(pid);
    let exe = Path::new(&path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();

    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    let gdi = unsafe {
        if GetMonitorInfoW(hmon, &mut mi.monitorInfo as *mut _).as_bool() {
            Some(utf16_z(&mi.szDevice))
        } else {
            None
        }
    };

    Some((exe, path, title, gdi, pid, utf16_z(&class)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{JellyfinConfig, MonitorDef, ProfileDef};
    use windows::Win32::Foundation::LUID;

    const WATCHED: &str = r"\\.\DISPLAY1";
    const OTHER: &str = r"\\.\DISPLAY2";
    const OWN_PID: u32 = 1;
    const OWN_EXE: &str = r"X:\app\Colorway.exe";
    const GAME: isize = 10;
    const EDITOR: isize = 20;

    fn config() -> AppConfig {
        let mut cfg: AppConfig = serde_json::from_str("{}").unwrap();
        cfg.auto.default_profile = Some("Desktop".into());
        cfg.auto.switch_delay_seconds = 3;
        cfg.auto.return_delay_seconds = 20;
        cfg.auto.rules = vec![
            rule("Game", "Vivid", "game.exe"),
            rule("Movie", "Cinema", "player.exe"),
        ];
        cfg.jellyfin.hdr_profile = "JfHdr".into();
        cfg.jellyfin.sdr_profile = "JfSdr".into();
        cfg.profiles = ["Desktop", "Vivid", "Cinema", "JfHdr", "JfSdr", "Game (SDR)"]
            .map(profile)
            .into();
        cfg
    }

    fn profile(name: &str) -> ProfileDef {
        ProfileDef {
            name: name.into(),
            hotkey: None,
            settings: Default::default(),
        }
    }

    fn rule(name: &str, profile: &str, exe: &str) -> AutoRule {
        AutoRule {
            name: name.into(),
            profile: profile.into(),
            processes: vec![exe.into()],
            ..Default::default()
        }
    }

    fn window(exe: &str) -> Foreground {
        (
            exe.into(),
            exe.into(),
            "Title".into(),
            Some(WATCHED.into()),
            2,
            "AppWindow".into(),
        )
    }

    fn playing(hdr: bool) -> Playing {
        Playing {
            title: "Movie".into(),
            range: if hdr { "HDR10" } else { "SDR" }.into(),
            hdr,
            client: "Test".into(),
        }
    }

    struct Sim {
        auto: AutoSwitch,
        cfg: AppConfig,
        start: Instant,
    }

    impl Sim {
        fn new() -> Self {
            let mut auto = AutoSwitch::new(JellyfinWatch::new(JellyfinConfig::default), true);
            auto.own_pid = OWN_PID;
            auto.own_exe = OWN_EXE.into();
            auto.monitor_gdi_name = Some(WATCHED.into());
            Self {
                auto,
                cfg: config(),
                start: Instant::now(),
            }
        }

        fn step(
            &mut self,
            ms: u64,
            active: &str,
            hwnd: isize,
            foreground: Option<Foreground>,
            playing: Option<Playing>,
        ) -> Option<(String, SwitchReason)> {
            let now = self.start + Duration::from_millis(ms);
            self.auto
                .decide(&self.cfg, Some(active), hwnd, now, |_| Observed {
                    playing,
                    foreground,
                })
        }

        /// `exe` in front on the watched monitor; returns the profile to switch to.
        fn see(&mut self, ms: u64, active: &str, hwnd: isize, exe: &str) -> Option<String> {
            self.step(ms, active, hwnd, Some(window(exe)), None)
                .map(|(profile, _)| profile)
        }
    }

    #[test]
    fn switches_only_after_the_switch_delay() {
        let mut s = Sim::new();
        assert_eq!(s.see(0, "Desktop", GAME, "game.exe"), None);
        assert!(s.auto.has_pending_candidate());
        assert_eq!(s.see(2_999, "Desktop", GAME, "game.exe"), None);
        assert_eq!(
            s.step(3_000, "Desktop", GAME, Some(window("game.exe")), None),
            Some((
                "Vivid".into(),
                SwitchReason::Rule {
                    rule: "Game".into(),
                    app: "game.exe".into()
                }
            ))
        );
        assert!(!s.auto.has_pending_candidate());
    }

    #[test]
    fn returning_to_the_default_profile_waits_longer() {
        let mut s = Sim::new();
        assert_eq!(s.see(0, "Vivid", EDITOR, "editor.exe"), None);
        assert_eq!(s.see(19_999, "Vivid", EDITOR, "editor.exe"), None);
        assert_eq!(
            s.step(20_000, "Vivid", EDITOR, Some(window("editor.exe")), None),
            Some(("Desktop".into(), SwitchReason::Default))
        );
    }

    #[test]
    fn first_matching_rule_wins() {
        let mut s = Sim::new();
        s.cfg.auto.rules = vec![
            rule("First", "Vivid", "game.exe"),
            rule("Second", "Cinema", "game.exe"),
        ];
        s.see(0, "Desktop", GAME, "game.exe");
        assert_eq!(
            s.see(3_000, "Desktop", GAME, "game.exe"),
            Some("Vivid".into())
        );
    }

    #[test]
    fn excluded_process_falls_through_to_the_next_rule() {
        let mut s = Sim::new();
        s.cfg.auto.rules = vec![
            AutoRule {
                exclude_processes: vec!["game.exe".into()],
                ..rule("First", "Vivid", "game.exe")
            },
            rule("Second", "Cinema", "game.exe"),
        ];
        s.see(0, "Desktop", GAME, "game.exe");
        assert_eq!(
            s.see(3_000, "Desktop", GAME, "game.exe"),
            Some("Cinema".into())
        );
    }

    #[test]
    fn another_wanted_profile_restarts_the_delay() {
        let mut s = Sim::new();
        s.see(0, "Desktop", GAME, "game.exe");
        assert_eq!(s.see(2_000, "Desktop", EDITOR, "player.exe"), None);
        assert_eq!(s.see(4_999, "Desktop", EDITOR, "player.exe"), None);
        assert_eq!(
            s.see(5_000, "Desktop", EDITOR, "player.exe"),
            Some("Cinema".into())
        );
    }

    #[test]
    fn active_profile_drops_the_pending_switch() {
        let mut s = Sim::new();
        s.see(0, "Desktop", GAME, "game.exe");
        assert_eq!(s.see(1_000, "Desktop", EDITOR, "editor.exe"), None);
        assert!(!s.auto.has_pending_candidate());
        assert_eq!(s.see(10_000, "Desktop", GAME, "game.exe"), None);
    }

    #[test]
    fn without_default_profile_an_unmatched_window_drops_the_pending_switch() {
        let mut s = Sim::new();
        s.cfg.auto.default_profile = None;
        s.see(0, "Desktop", GAME, "game.exe");
        assert_eq!(s.see(1_000, "Desktop", EDITOR, "editor.exe"), None);
        assert!(!s.auto.has_pending_candidate());
        assert_eq!(s.see(60_000, "Desktop", GAME, "game.exe"), None);
    }

    #[test]
    fn window_on_another_monitor_drops_the_pending_switch() {
        let mut s = Sim::new();
        s.see(0, "Desktop", GAME, "game.exe");
        let mut elsewhere = window("game.exe");
        elsewhere.3 = Some(OTHER.into());
        assert_eq!(s.step(5_000, "Desktop", GAME, Some(elsewhere), None), None);
        assert!(!s.auto.has_pending_candidate());
    }

    #[test]
    fn missing_or_own_window_does_not_switch() {
        let mut own = window("game.exe");
        own.4 = OWN_PID;
        for front in [None, Some(own)] {
            let mut s = Sim::new();
            s.see(0, "Desktop", GAME, "game.exe");
            assert!(s.auto.has_pending_candidate());
            assert_eq!(s.step(60_000, "Desktop", 0, front, None), None);
            assert!(!s.auto.has_pending_candidate());
            // Coming back starts the delay anew.
            assert_eq!(s.see(61_000, "Desktop", GAME, "game.exe"), None);
        }
    }

    #[test]
    fn the_dashboard_over_a_game_does_not_return_to_the_default_profile() {
        let mut s = Sim::new();
        // Dashboard, Color Lab and test pattern: other process, same executable.
        let mut dashboard = window("Colorway.exe");
        dashboard.1 = OWN_EXE.to_uppercase();
        for ms in [0, 60_000] {
            assert_eq!(s.step(ms, "Vivid", 0, Some(dashboard.clone()), None), None);
            assert!(!s.auto.has_pending_candidate());
        }
    }

    #[test]
    fn open_switcher_start_or_search_does_not_return_to_the_default_profile() {
        let mut switcher = window("explorer.exe");
        switcher.5 = "XamlExplorerHostIslandWindow".into();
        let mut flyouts = vec![switcher];
        for exe in [
            "StartMenuExperienceHost.exe",
            "SearchHost.exe",
            "searchapp.exe",
        ] {
            flyouts.push(window(exe));
        }
        for front in flyouts {
            let mut s = Sim::new();
            // Longer open than the return delay.
            for ms in [0, 60_000] {
                assert_eq!(s.step(ms, "Vivid", 0, Some(front.clone()), None), None);
                assert!(!s.auto.has_pending_candidate(), "{} {}", front.0, front.5);
            }
        }
    }

    #[test]
    fn manual_choice_holds_while_the_same_window_is_in_front() {
        let mut s = Sim::new();
        s.see(0, "Desktop", GAME, "game.exe");
        s.auto.manual_override_for(GAME);
        assert!(!s.auto.has_pending_candidate());
        assert_eq!(s.see(60_000, "Cinema", GAME, "game.exe"), None);
        assert!(!s.auto.has_pending_candidate());

        // Another window ends the override, also for the first one later on.
        assert_eq!(s.see(61_000, "Cinema", EDITOR, "editor.exe"), None);
        assert_eq!(s.see(62_000, "Cinema", GAME, "game.exe"), None);
        assert_eq!(
            s.see(65_000, "Cinema", GAME, "game.exe"),
            Some("Vivid".into())
        );
    }

    #[test]
    fn choice_from_the_tray_menu_belongs_to_the_window_used_before() {
        let mut s = Sim::new();
        s.auto.note_app_window(GAME);
        // Taskbar, then the tray menu: neither is an app window.
        s.auto.note_app_window(0);
        s.auto.manual_override_for(0);
        // Events while the tray window or the taskbar is still in front keep the choice.
        assert_eq!(s.step(1_000, "Cinema", 0, None, None), None);
        assert_eq!(s.see(2_000, "Cinema", GAME, "game.exe"), None);
        assert_eq!(s.see(60_000, "Cinema", GAME, "game.exe"), None);
        assert!(!s.auto.has_pending_candidate());
    }

    #[test]
    fn own_and_taskbar_windows_are_no_app_windows() {
        let auto = Sim::new().auto;
        let other = "other.exe";
        let check = |pid, path, class| auto.filter_app_window(GAME, pid, path, class);
        assert_eq!(check(2, other, "UnrealWindow"), GAME);
        assert_eq!(check(2, other, "Progman"), GAME);
        assert_eq!(check(OWN_PID, other, "x"), 0);
        assert_eq!(check(0, other, "x"), 0);
        for class in TASKBAR_CLASSES {
            assert_eq!(check(2, other, class), 0);
        }
        // Further processes of the same executable, whatever the case of the path.
        assert_eq!(check(3, OWN_EXE, "x"), 0);
        let upper = OWN_EXE.to_uppercase();
        assert_eq!(auto.filter_app_window(GAME, 3, &upper, "x"), 0);
        // An unreadable path is not ours.
        assert_eq!(check(2, "", "x"), GAME);
    }

    #[test]
    fn task_switcher_start_and_search_do_not_end_a_manual_choice() {
        let mut s = Sim::new();
        let explorer = r"X:\Windows\explorer.exe";
        let core = "Windows.UI.Core.CoreWindow";
        let mut flyouts: Vec<(String, &str)> = [
            "XamlExplorerHostIslandWindow",
            "ForegroundStaging",
            "MultitaskingViewFrame",
            "TaskSwitcherWnd",
        ]
        .map(|class| (explorer.to_string(), class))
        .into();
        for exe in [
            "StartMenuExperienceHost.exe",
            "SearchHost.exe",
            "searchapp.exe",
        ] {
            flyouts.push((format!(r"X:\Windows\SystemApps\{exe}"), core));
        }
        s.auto.note_app_window(GAME);
        s.auto.manual_override_for(GAME);
        for (path, class) in &flyouts {
            let front = s.auto.filter_app_window(40, 2, path, class);
            assert_eq!(front, 0, "{path} {class}");
            s.auto.note_app_window(front);
            assert_eq!(s.see(1_000, "Cinema", front, "explorer.exe"), None);
            // A choice made while it is open belongs to the game, too.
            s.auto.manual_override_for(front);
        }
        assert_eq!(s.see(2_000, "Cinema", GAME, "game.exe"), None);
        assert_eq!(s.see(60_000, "Cinema", GAME, "game.exe"), None);
        assert!(!s.auto.has_pending_candidate());
        // Other store apps and Explorer's own windows still count.
        for class in [core, "CabinetWClass"] {
            assert_eq!(s.auto.filter_app_window(40, 2, explorer, class), 40);
        }
    }

    #[test]
    fn choice_made_in_the_dashboard_belongs_to_the_window_used_before() {
        // Dashboard, Color Lab and test pattern are further processes of the daemon exe.
        for (previous, exe) in [(EDITOR, "browser.exe"), (GAME, "game.exe")] {
            let mut s = Sim::new();
            let before = s.auto.filter_app_window(previous, 2, exe, "AppWindow");
            s.auto.note_app_window(before);
            let dashboard = s.auto.filter_app_window(30, 3, OWN_EXE, "Window Class");
            s.auto.note_app_window(dashboard);
            s.auto.manual_override_for(dashboard);
            assert_eq!(s.see(1_000, "Cinema", dashboard, "Colorway.exe"), None);
            // Back to the window used before: the choice stays.
            assert_eq!(s.see(2_000, "Cinema", previous, exe), None);
            assert_eq!(s.see(60_000, "Cinema", previous, exe), None);
            assert!(!s.auto.has_pending_candidate());
        }
    }

    #[test]
    fn disabled_automatic_never_switches() {
        let mut s = Sim::new();
        s.auto.enabled = false;
        for ms in [0, 60_000] {
            assert_eq!(s.see(ms, "Desktop", GAME, "game.exe"), None);
        }
        assert!(!s.auto.has_pending_candidate());
    }

    #[test]
    fn jellyfin_playback_beats_rules_and_needs_no_foreground_window() {
        for (hdr, profile) in [(true, "JfHdr"), (false, "JfSdr")] {
            let mut s = Sim::new();
            s.step(
                0,
                "Desktop",
                GAME,
                Some(window("game.exe")),
                Some(playing(hdr)),
            );
            assert_eq!(
                s.step(3_000, "Desktop", 0, None, Some(playing(hdr)))
                    .map(|(p, _)| p),
                Some(profile.into())
            );
        }
    }

    #[test]
    fn jellyfin_profile_equal_to_the_default_uses_the_return_delay() {
        let mut s = Sim::new();
        s.cfg.jellyfin.sdr_profile = "Desktop".into();
        s.step(0, "Vivid", 0, None, Some(playing(false)));
        assert_eq!(s.step(19_999, "Vivid", 0, None, Some(playing(false))), None);
        assert!(s
            .step(20_000, "Vivid", 0, None, Some(playing(false)))
            .is_some());
    }

    #[test]
    fn an_old_name_in_a_reference_does_not_apply_the_active_profile_again() {
        const OLD: &str = "Spiel (SDR)";
        let mut s = Sim::new();
        s.cfg.auto.rules = vec![rule("Game", OLD, "game.exe")];
        s.cfg.auto.default_profile = Some(OLD.into());
        s.cfg.jellyfin.sdr_profile = OLD.into();
        for ms in [0, 60_000] {
            assert_eq!(s.see(ms, "Game (SDR)", GAME, "game.exe"), None);
            assert_eq!(s.see(ms, "Game (SDR)", EDITOR, "editor.exe"), None);
            assert_eq!(
                s.step(ms, "Game (SDR)", 0, None, Some(playing(false))),
                None
            );
            assert!(!s.auto.has_pending_candidate());
        }
    }

    #[test]
    fn an_old_name_switches_to_the_profile_that_replaced_it() {
        const OLD: &str = "Spiel (SDR)";
        let mut s = Sim::new();
        s.cfg.auto.default_profile = Some(OLD.into());
        s.see(0, "Desktop", EDITOR, "editor.exe");
        // It is still the default profile, so the longer delay holds.
        assert_eq!(s.see(19_999, "Desktop", EDITOR, "editor.exe"), None);
        assert_eq!(
            s.see(20_000, "Desktop", EDITOR, "editor.exe").as_deref(),
            Some("Game (SDR)")
        );
    }

    #[test]
    fn a_reference_to_no_profile_does_nothing() {
        let mut s = Sim::new();
        s.cfg.auto.rules = vec![rule("Game", "Gone", "game.exe")];
        for ms in [0, 60_000] {
            assert_eq!(s.see(ms, "Desktop", GAME, "game.exe"), None);
            assert!(!s.auto.has_pending_candidate());
        }
    }

    fn shell_window(exe: &str, class: &str) -> Foreground {
        let mut w = window(exe);
        w.1 = format!(r"X:\Windows\{exe}");
        w.5 = class.into();
        w
    }

    #[test]
    fn the_last_app_skips_the_shell_and_our_own_windows() {
        let mut s = Sim::new();
        // Tracked also while the automatic is off.
        s.auto.enabled = false;
        s.auto.note_last_app(&window("game.exe"));
        let core = "Windows.UI.Core.CoreWindow";
        let mut skipped = vec![
            shell_window("explorer.exe", "Progman"),
            shell_window("explorer.exe", "WorkerW"),
            shell_window("StartMenuExperienceHost.exe", core),
            shell_window("SearchHost.exe", core),
            shell_window("SearchApp.exe", core),
            shell_window("ShellExperienceHost.exe", core),
            shell_window("", "x"),
        ];
        for class in TASKBAR_CLASSES.iter().chain(&SWITCHER_CLASSES) {
            skipped.push(shell_window("explorer.exe", class));
        }
        // Tray menu, dashboard, Color Lab and test pattern.
        let mut own_process = window("other.exe");
        own_process.4 = OWN_PID;
        let mut own_exe = window("Colorway.exe");
        own_exe.1 = OWN_EXE.to_uppercase();
        skipped.extend([own_process, own_exe]);

        for front in skipped {
            s.auto.note_last_app(&front);
            let app = s.auto.last_app.as_ref().map(|a| a.exe.as_str());
            assert_eq!(app, Some("game.exe"), "{} {}", front.0, front.5);
        }
        // Explorer's own windows are apps (that cannot be assigned).
        s.auto
            .note_last_app(&shell_window("explorer.exe", "CabinetWClass"));
        assert_eq!(
            s.auto.last_app,
            Some(LastApp {
                exe: "explorer.exe".into(),
                path: r"X:\Windows\explorer.exe".into(),
                title: "Title".into(),
            })
        );
    }

    #[test]
    fn an_assigned_app_wins_over_a_general_rule_on_the_watched_monitor_only() {
        let assigned = AutoRule {
            assigned: true,
            ..rule("game.exe", "Cinema", "game.exe")
        };
        let mut s = Sim::new();
        s.cfg.auto.rules.push(assigned);
        s.see(0, "Desktop", GAME, "game.exe");
        assert_eq!(
            s.see(3_000, "Desktop", GAME, "game.exe"),
            Some("Cinema".into())
        );

        let mut elsewhere = window("game.exe");
        elsewhere.3 = Some(OTHER.into());
        for ms in [10_000, 60_000] {
            assert_eq!(
                s.step(ms, "Desktop", GAME, Some(elsewhere.clone()), None),
                None
            );
        }

        // Playback in Jellyfin still goes before every rule.
        s.step(
            70_000,
            "Desktop",
            GAME,
            Some(window("game.exe")),
            Some(playing(true)),
        );
        assert_eq!(
            s.step(
                73_000,
                "Desktop",
                GAME,
                Some(window("game.exe")),
                Some(playing(true))
            )
            .map(|(p, _)| p),
            Some("JfHdr".into())
        );
    }

    #[test]
    fn assigning_an_app_ends_the_choice_by_hand_made_for_it() {
        let exe_of = |w| (w == GAME).then(|| "Game.exe".to_string());
        let mut s = Sim::new();
        s.auto.manual_override_for(GAME);
        s.auto.assignment_changed_with("other.exe", exe_of);
        assert_eq!(s.auto.manual_window, GAME);
        s.auto.assignment_changed_with("game.exe", exe_of);
        assert_eq!(s.auto.manual_window, 0);
    }

    #[test]
    fn reasons_are_worded_for_the_window() {
        let rule = SwitchReason::Rule {
            rule: "Games".into(),
            app: "game.exe".into(),
        };
        assert_eq!(rule.to_string(), "rule “Games” matched game.exe");
        assert_eq!(rule.log_text(), "Games: game.exe");
        assert_eq!(
            SwitchReason::Default.to_string(),
            "no rule matched, default profile"
        );
        assert_eq!(
            SwitchReason::Jellyfin {
                title: "Movie".into(),
                range: "HDR10".into()
            }
            .to_string(),
            "Jellyfin: Movie (HDR10)"
        );
    }

    const PLAYER: isize = 40;

    /// The game and the player rule keep their profiles while they run.
    fn holding() -> Sim {
        let mut s = Sim::new();
        for r in &mut s.cfg.auto.rules {
            r.hold = true;
        }
        s
    }

    /// The game comes to the front and gets its profile.
    fn start_game(s: &mut Sim) {
        s.see(0, "Desktop", GAME, "game.exe");
        assert_eq!(
            s.see(3_000, "Desktop", GAME, "game.exe"),
            Some("Vivid".into())
        );
    }

    /// An app without a rule stays in front far longer than the return delay.
    fn work(s: &mut Sim, ms: u64, active: &str) -> Option<String> {
        s.see(ms, active, EDITOR, "editor.exe")
            .or_else(|| s.see(ms + 60_000, active, EDITOR, "editor.exe"))
    }

    fn held_by(s: &Sim, active: &str) -> Option<String> {
        s.auto.held_by(&s.cfg, Some(active))
    }

    #[test]
    fn a_holding_app_stops_the_return_to_the_default_profile() {
        let mut s = holding();
        start_game(&mut s);
        assert_eq!(work(&mut s, 10_000, "Vivid"), None);
        assert!(!s.auto.has_pending_candidate());
        assert_eq!(held_by(&s, "Vivid"), Some("game.exe".into()));
        assert_eq!(held_by(&s, "Desktop"), None);
        assert_eq!(s.auto.held_windows(&s.cfg), [(GAME, 2)]);
    }

    #[test]
    fn without_hold_the_app_does_not_keep_its_profile() {
        let mut s = holding();
        s.cfg.auto.rules[0].hold = false;
        start_game(&mut s);
        assert_eq!(work(&mut s, 10_000, "Vivid"), Some("Desktop".into()));
        assert!(s.auto.held_windows(&s.cfg).is_empty());

        // Turned on afterwards it counts for the window that already had its profile.
        s.cfg.auto.rules[0].hold = true;
        assert_eq!(held_by(&s, "Vivid"), Some("game.exe".into()));
    }

    #[test]
    fn another_rule_in_front_still_switches_and_the_holder_gets_its_profile_back() {
        let mut s = holding();
        s.cfg.auto.rules[1].hold = false;
        start_game(&mut s);
        s.see(10_000, "Vivid", PLAYER, "player.exe");
        assert_eq!(
            s.see(13_000, "Vivid", PLAYER, "player.exe"),
            Some("Cinema".into())
        );
        // Not the default profile, and with the delay of a return.
        assert_eq!(s.see(20_000, "Cinema", EDITOR, "editor.exe"), None);
        assert_eq!(s.see(39_999, "Cinema", EDITOR, "editor.exe"), None);
        assert_eq!(
            s.step(40_000, "Cinema", EDITOR, Some(window("editor.exe")), None),
            Some((
                "Vivid".into(),
                SwitchReason::Held {
                    app: "game.exe".into()
                }
            ))
        );
    }

    #[test]
    fn of_two_holding_apps_the_one_that_matched_last_counts() {
        let mut s = holding();
        start_game(&mut s);
        s.see(10_000, "Vivid", PLAYER, "player.exe");
        s.see(13_000, "Vivid", PLAYER, "player.exe");
        assert_eq!(work(&mut s, 20_000, "Cinema"), None);
        assert_eq!(held_by(&s, "Cinema"), Some("player.exe".into()));

        // Back to the game and out again: now the game counts.
        s.see(100_000, "Cinema", GAME, "game.exe");
        s.see(103_000, "Cinema", GAME, "game.exe");
        assert_eq!(work(&mut s, 110_000, "Vivid"), None);

        // It closes: the other one is still running and gets its profile back.
        s.auto.end_hold(GAME);
        assert_eq!(work(&mut s, 200_000, "Vivid"), Some("Cinema".into()));
    }

    #[test]
    fn an_app_that_never_got_its_profile_holds_nothing() {
        let mut s = holding();
        s.see(0, "Desktop", GAME, "game.exe");
        assert_eq!(work(&mut s, 1_000, "Desktop"), None);
        assert!(!s.auto.has_pending_candidate());
        assert_eq!(held_by(&s, "Vivid"), None);
    }

    #[test]
    fn closing_or_minimizing_the_window_ends_the_hold() {
        let ways: [fn(&mut AutoSwitch); 2] = [
            |a| a.end_hold(GAME),
            // Gone, minimized or moved to another monitor when looked at again.
            |a| a.prune_holds(|_, _| None),
        ];
        for end in ways {
            let mut s = holding();
            start_game(&mut s);
            end(&mut s.auto);
            assert_eq!(held_by(&s, "Vivid"), None);
            assert_eq!(work(&mut s, 10_000, "Vivid"), Some("Desktop".into()));
        }
    }

    #[test]
    fn a_choice_by_hand_ends_the_hold() {
        let mut s = holding();
        start_game(&mut s);
        s.auto.manual_override_for(EDITOR);
        assert_eq!(held_by(&s, "Vivid"), None);
        assert_eq!(s.see(10_000, "Cinema", EDITOR, "editor.exe"), None);
        // Another window ends the choice; nothing holds any more.
        assert_eq!(
            s.see(20_000, "Cinema", 50, "browser.exe").or_else(|| s.see(
                80_000,
                "Cinema",
                50,
                "browser.exe"
            )),
            Some("Desktop".into())
        );
    }

    #[test]
    fn a_holding_window_moved_to_another_monitor_lets_go() {
        let mut s = holding();
        start_game(&mut s);
        let mut elsewhere = window("game.exe");
        elsewhere.3 = Some(OTHER.into());
        s.step(10_000, "Vivid", GAME, Some(elsewhere), None);
        assert_eq!(work(&mut s, 20_000, "Vivid"), Some("Desktop".into()));
    }

    #[test]
    fn a_title_rule_holds_only_while_the_title_matches() {
        let mut s = holding();
        s.cfg.auto.rules[0].title_contains = vec!["Title".into()];
        start_game(&mut s);
        s.auto.prune_holds(|_, _| Some("something else".into()));
        assert_eq!(work(&mut s, 10_000, "Vivid"), Some("Desktop".into()));
    }

    #[test]
    fn jellyfin_goes_before_a_holding_app() {
        let mut s = holding();
        start_game(&mut s);
        s.step(10_000, "Vivid", 0, None, Some(playing(true)));
        assert_eq!(
            s.step(13_000, "Vivid", 0, None, Some(playing(true)))
                .map(|(p, _)| p),
            Some("JfHdr".into())
        );
    }

    #[test]
    fn a_holding_rule_with_an_old_name_keeps_the_profile_that_replaced_it() {
        for start in ["Desktop", "Game (SDR)"] {
            let mut s = holding();
            s.cfg.auto.rules[0].profile = "Spiel (SDR)".into();
            s.see(0, start, GAME, "game.exe");
            s.see(3_000, start, GAME, "game.exe");
            assert_eq!(work(&mut s, 10_000, "Game (SDR)"), None, "{start}");
            assert_eq!(held_by(&s, "Game (SDR)"), Some("game.exe".into()));
        }
    }

    #[test]
    fn without_a_default_profile_that_exists_a_hold_switches_nothing() {
        for default in [None, Some("Gone".to_string())] {
            let mut s = holding();
            start_game(&mut s);
            s.cfg.auto.default_profile = default;
            assert_eq!(work(&mut s, 10_000, "Cinema"), None);
            assert!(!s.auto.has_pending_candidate());
        }
    }

    #[test]
    fn a_holding_rule_for_no_profile_leaves_the_return_alone() {
        let mut s = holding();
        start_game(&mut s);
        s.cfg.auto.rules[0].profile = "Gone".into();
        assert_eq!(work(&mut s, 10_000, "Vivid"), Some("Desktop".into()));
    }

    #[test]
    fn switching_the_automatic_off_ends_the_hold() {
        let mut s = holding();
        start_game(&mut s);
        s.auto.reload(&s.cfg, &[display(WATCHED, "a")], false);
        assert!(s.auto.held_windows(&s.cfg).is_empty());
    }

    #[test]
    fn a_rule_that_takes_over_a_pending_return_switches_as_a_rule() {
        const SECOND: isize = 50;
        let mut s = holding();
        s.cfg.auto.rules.push(AutoRule {
            hold: true,
            ..rule("Second", "Vivid", "second.exe")
        });
        start_game(&mut s);
        // The display is back on Desktop while the game still runs.
        s.see(10_000, "Desktop", EDITOR, "editor.exe");
        // Another app with the same profile: the delay of a rule, counted from now.
        assert_eq!(s.see(20_000, "Desktop", SECOND, "second.exe"), None);
        assert_eq!(s.see(22_999, "Desktop", SECOND, "second.exe"), None);
        assert_eq!(
            s.step(23_000, "Desktop", SECOND, Some(window("second.exe")), None),
            Some((
                "Vivid".into(),
                SwitchReason::Rule {
                    rule: "Second".into(),
                    app: "second.exe".into()
                }
            ))
        );
        // It got its profile, so it holds it after the game is gone.
        s.auto.end_hold(GAME);
        assert_eq!(held_by(&s, "Vivid"), Some("second.exe".into()));
    }

    #[test]
    fn the_end_of_a_process_ends_all_its_holds() {
        let mut s = holding();
        start_game(&mut s);
        let mut other = window("player.exe");
        other.4 = 3;
        s.step(10_000, "Vivid", PLAYER, Some(other.clone()), None);
        s.step(13_000, "Vivid", PLAYER, Some(other), None);
        // A second window of the game's process.
        s.see(20_000, "Cinema", GAME + 1, "game.exe");
        s.auto.end_holds_of(2);
        assert_eq!(s.auto.held_windows(&s.cfg), [(PLAYER, 3)]);
    }

    #[test]
    fn switching_the_automatic_on_again_keeps_holds_and_the_pending_switch() {
        let mut s = holding();
        start_game(&mut s);
        s.see(10_000, "Vivid", PLAYER, "player.exe");
        s.auto.set_enabled(true);
        assert_eq!(held_by(&s, "Vivid"), Some("game.exe".into()));
        assert!(s.auto.has_pending_candidate());

        s.auto.set_enabled(false);
        assert!(!s.auto.enabled);
        assert!(s.auto.held_windows(&s.cfg).is_empty());
        assert!(!s.auto.has_pending_candidate());
    }

    fn display(gdi: &str, key: &str) -> Display {
        Display {
            target_id: 0,
            source_id: 0,
            adapter: LUID::default(),
            friendly_name: String::new(),
            device_path: String::new(),
            gdi_name: gdi.into(),
            def: Some(MonitorDef {
                key: key.into(),
                name: String::new(),
                match_str: String::new(),
                primaries: None,
                six_axis: false,
                mode_signatures: Vec::new(),
                ddc_delay_ms: 50,
                brightness_min: 0,
                brightness_max: 100,
                allow_input_switch: false,
            }),
            edid_primaries: None,
        }
    }

    #[test]
    fn reload_takes_over_monitor_and_switch_and_drops_the_pending_switch() {
        let displays = [display(WATCHED, "a"), display(OTHER, "b")];
        let mut s = Sim::new();
        s.see(0, "Desktop", GAME, "game.exe");
        s.cfg.auto.monitor = Some("b".into());
        s.auto.reload(&s.cfg, &displays, false);
        assert_eq!(s.auto.monitor_gdi_name.as_deref(), Some(OTHER));
        assert!(!s.auto.enabled);
        assert!(!s.auto.has_pending_candidate());
    }

    #[test]
    fn watches_the_configured_monitor_or_else_the_first() {
        let displays = [display(WATCHED, "a"), display(OTHER, "b")];
        let mut s = Sim::new();

        for (configured, watched) in [
            (None, Some(WATCHED)),
            (Some("b"), Some(OTHER)),
            (Some("missing"), None),
        ] {
            s.cfg.auto.monitor = configured.map(String::from);
            s.auto.refresh_monitor(&s.cfg, &displays);
            assert_eq!(s.auto.monitor_gdi_name.as_deref(), watched);
        }
        // Without a monitored display nothing switches.
        for ms in [0, 60_000] {
            assert_eq!(s.see(ms, "Desktop", GAME, "game.exe"), None);
        }
    }

    #[test]
    fn jellyfin_log_text_redacts_media_title() {
        let r = SwitchReason::Jellyfin {
            title: "Private Secret Film".into(),
            range: "HDR10".into(),
        };
        let log = r.log_text();
        assert_eq!(log, "Jellyfin playback (HDR10)");
        assert!(!log.contains("Secret"));
    }

    #[test]
    fn pause_timer_uses_system_time_and_clamps_bounds() {
        let mut s = Sim::new();
        let t0 = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        s.auto.pause_for_minutes(30, t0);
        assert!(s.auto.is_paused(t0));
        assert_eq!(s.auto.pause_remaining_secs(t0), 1800);
        assert!(!s.auto.is_paused(t0 + std::time::Duration::from_secs(1801)));
        // Clamp huge values to 480 min (8 h).
        s.auto.pause_for_minutes(9999, t0);
        assert_eq!(s.auto.pause_remaining_secs(t0), 480 * 60);
        // Zero clears pause immediately.
        s.auto.pause_for_minutes(0, t0);
        assert!(!s.auto.is_paused(t0));
        // Backwards clock jump exceeding 480 min must clear the pause instead of freezing auto-switch.
        s.auto.pause_for_minutes(30, t0);
        assert!(s.auto.has_pause());
        let far_past = t0 - std::time::Duration::from_secs(481 * 60);
        assert!(!s.auto.is_paused(far_past));
        assert!(!s.auto.has_pause());
    }
}

//! Everything the window does outside itself. The views only talk to `Backend`, so the demo
//! mode can stand in for the displays, the tray, the registry and the files.

use std::process::Command;
use std::sync::{Arc, Mutex};

use crate::color_math::Primaries;
use crate::config::{log_msg, AppConfig, ColorPreset, ProfileDef};
use crate::display::{nvidia_driver_version, Display};
use crate::engine::{Engine, GpuColor, Report};
use crate::ipc;
use crate::jellyfin::{self, JellyfinWatch};
use crate::modesig::Scan;
use crate::tray;

use super::model::{self, LabStatus};

/// What one display reported at the last read.
#[derive(Debug, Clone)]
pub struct MonitorSnap {
    /// Tells the display apart, also without an entry in the configuration.
    pub id: String,
    /// `None` for a display that is not part of the configuration.
    pub key: Option<String>,
    pub name: String,
    pub gdi_name: String,
    pub target_id: u32,
    pub mode_ok: bool,
    pub mode: &'static str,
    pub bits: u32,
    pub hdr_on: bool,
    pub hdr_supported: bool,
    pub hdr_user_enabled: bool,
    pub acm_on: bool,
    pub wcg_supported: bool,
    pub policy_limited: bool,
    pub gpu: GpuColor,
    pub app_profile: String,
    pub brightness: Option<(u32, u32)>,
    pub brightness_bounds: (i32, i32),
    pub contrast: Option<(u32, u32)>,
    /// The monitor has six-axis saturation over DDC.
    pub six_axis: bool,
    /// Opt-in flag for DDC/CI input switching (`0x60`).
    pub allow_input_switch: bool,
    /// The colour space of the panel, for the matrix of the preview.
    pub primaries: Primaries,
    /// The mode of the monitor's own menu, if it has a detection signature.
    pub detected_mode: Option<String>,
    /// Anonymized EDID 1.4 + CTA-861.3 HDR metadata (no serial numbers).
    pub edid: crate::edid::EdidInfo,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FileKind {
    Config,
    Log,
    ScanNotes,
}

/// A change of the configuration; `Err` leaves the file as it is.
pub type Change<'a> = &'a mut dyn FnMut(&mut AppConfig) -> Result<(), String>;

pub trait Backend: Send + Sync {
    fn config(&self) -> AppConfig;
    /// Why config.json cannot be used.
    fn config_problem(&self) -> Option<String>;
    fn reload_config(&self);
    fn reload_state(&self);
    fn active_profile(&self) -> Option<ProfileDef>;
    fn auto_enabled(&self) -> bool;
    fn save_auto_enabled(&self, on: bool) -> Result<(), String>;
    fn change_config(&self, change: Change) -> Result<(), String>;

    fn read_displays(&self) -> Vec<MonitorSnap>;
    /// How the displays differ from the active profile.
    fn differences(&self) -> Vec<String>;
    fn apply(&self, profile: &ProfileDef, force: bool, reason: &str) -> Report;
    /// Shows a preset on one display, as the Color Lab does while editing.
    fn preview(&self, id: &str, preset: &ColorPreset) -> LabStatus;
    fn set_brightness(&self, id: &str, percent: i32);
    /// Opt-in DDC/CI input source switch (`0x60`). Fails cleanly unless enabled per monitor.
    fn set_input_source(&self, id: &str, code: u8) -> Result<(), String>;
    /// Disables GPU color on all SDR displays and clears active profile without touching config.json.
    fn safe_reset(&self) -> Report;
    /// Reads all DDC codes. `None` if the display is not connected (any more).
    fn scan(&self, id: &str) -> Option<Scan>;
    fn scan_cancelable(
        &self,
        id: &str,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Option<Scan> {
        let _ = cancel;
        self.scan(id)
    }
    /// Appends a learn scan to the scan notes: the text and whether it was written.
    fn write_scan_notes(
        &self,
        display: &str,
        before: &str,
        after: &str,
        a: &Scan,
        b: &Scan,
    ) -> (String, Result<(), String>);

    /// A message to the tray that needs no answer.
    fn notify(&self, command: &str);
    /// A request to the tray; blocks, so not on the thread of the window.
    fn ask_tray(&self, command: &str) -> Result<String, String>;

    fn jellyfin_status(&self) -> jellyfin::Status;
    fn jellyfin_test(&self) -> jellyfin::Status;
    fn protect(&self, secret: &str) -> Result<String, String>;

    fn autostart(&self) -> bool;
    fn set_autostart(&self, on: bool) -> Result<(), String>;
    fn open(&self, file: FileKind);
    fn test_pattern(&self, gdi_name: &str);
    fn log(&self, message: &str);
    fn read_log(&self) -> Option<String>;
    fn driver_version(&self) -> Option<String>;
    fn exe_path(&self) -> String;
    fn copy(&self, ctx: &eframe::egui::Context, text: &str);
}

/// The real program.
pub struct RealBackend {
    engine: Arc<Engine>,
    /// The displays of the last read.
    displays: Mutex<Vec<Display>>,
}

fn id_of(d: &Display) -> String {
    if d.device_path.is_empty() {
        format!("{}:{}", d.gdi_name, d.target_id)
    } else {
        d.device_path.clone()
    }
}

impl RealBackend {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self {
            engine,
            displays: Mutex::new(Vec::new()),
        }
    }

    fn display(&self, id: &str) -> Option<Display> {
        let displays = self.displays.lock().ok()?;
        displays.iter().find(|d| id_of(d) == id).cloned()
    }

    fn connected(&self, id: &str) -> Option<Display> {
        self.engine.displays().into_iter().find(|d| id_of(d) == id)
    }

    fn watch(&self) -> Arc<JellyfinWatch> {
        let engine = Arc::clone(&self.engine);
        JellyfinWatch::new(move || {
            engine
                .config
                .read()
                .map(|c| c.jellyfin.clone())
                .unwrap_or_default()
        })
    }
}

impl Backend for RealBackend {
    fn config(&self) -> AppConfig {
        self.engine
            .config
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    fn config_problem(&self) -> Option<String> {
        self.engine.config_problem()
    }

    fn reload_config(&self) {
        self.engine.reload_config();
    }

    fn reload_state(&self) {
        self.engine.reload_state();
    }

    fn active_profile(&self) -> Option<ProfileDef> {
        self.engine.active_profile()
    }

    fn auto_enabled(&self) -> bool {
        self.engine.auto_enabled()
    }

    fn save_auto_enabled(&self, on: bool) -> Result<(), String> {
        self.engine.save_auto_enabled(on)
    }

    fn change_config(&self, change: Change) -> Result<(), String> {
        self.engine.try_change_config(|cfg| change(cfg))
    }

    fn read_displays(&self) -> Vec<MonitorSnap> {
        let cfg = self.config();
        let displays = self.engine.displays();
        if let Ok(mut cache) = self.displays.lock() {
            cache.clone_from(&displays);
        }
        displays
            .iter()
            .map(|d| {
                let color = d.read_color();
                let (mode_ok, mode, bits, hdr_on, acm_on) = match color {
                    crate::display::DisplayColorMode::Unreadable => {
                        (false, "Unknown", 0, false, false)
                    }
                    crate::display::DisplayColorMode::Sdr { wcg_on, bits, .. } => (
                        true,
                        if wcg_on { "ACM/WCG" } else { "SDR" },
                        bits,
                        false,
                        wcg_on,
                    ),
                    crate::display::DisplayColorMode::Hdr { wcg_on, bits, .. } => {
                        (true, "HDR", bits, true, wcg_on)
                    }
                };
                let (brightness, contrast) = match d.open_ddc() {
                    Some(session) => (session.read_vcp(0x10), session.read_vcp(0x12)),
                    None => (None, None),
                };
                MonitorSnap {
                    id: id_of(d),
                    key: d.def.as_ref().map(|def| def.key.clone()),
                    name: d.label().to_string(),
                    gdi_name: d.gdi_name.clone(),
                    target_id: d.target_id,
                    mode_ok,
                    mode,
                    bits,
                    hdr_on,
                    hdr_supported: color.hdr_supported(),
                    hdr_user_enabled: color.hdr_user_enabled(),
                    acm_on,
                    wcg_supported: color.wcg_supported(),
                    policy_limited: color.policy_limited(),
                    gpu: Engine::describe_gpu_color(d, &cfg),
                    app_profile: d.read_app_profile().unwrap_or_else(|| "-".into()),
                    brightness,
                    brightness_bounds: Engine::brightness_bounds(d),
                    contrast,
                    six_axis: d.def.as_ref().is_some_and(|def| def.six_axis),
                    allow_input_switch: d.def.as_ref().is_some_and(|def| def.allow_input_switch),
                    primaries: d.effective_primaries(),
                    detected_mode: d.detect_osd_mode(),
                    edid: crate::display::read_edid_info(&d.device_path),
                }
            })
            .collect()
    }

    fn differences(&self) -> Vec<String> {
        self.engine
            .active_profile()
            .map(|p| self.engine.verify(&p))
            .unwrap_or_default()
    }

    fn apply(&self, profile: &ProfileDef, force: bool, reason: &str) -> Report {
        self.engine.apply(profile, force, reason)
    }

    fn preview(&self, id: &str, preset: &ColorPreset) -> LabStatus {
        let Some(d) = self.connected(id) else {
            return LabStatus::note("The display was disconnected.");
        };
        if d.read_color().is_hdr_or_unknown() {
            return LabStatus::note(model::hdr_message(d.label()));
        }
        let creator = d
            .detect_osd_mode()
            .is_some_and(|m| m.to_ascii_lowercase().starts_with("creator"));
        if creator {
            return LabStatus::note(model::creator_message(d.label()));
        }
        model::live_result(
            &preset.name,
            self.engine.apply_preset(&d, preset, true, false),
        )
    }

    fn set_brightness(&self, id: &str, percent: i32) {
        let Some(d) = self.connected(id) else { return };
        if d.read_color().is_hdr_or_unknown() {
            return;
        }
        let mkey = d
            .def
            .as_ref()
            .map(|def| def.key.as_str())
            .unwrap_or(&d.gdi_name);
        if !self.engine.ddc_backoff_allow(mkey) {
            return;
        }
        let Some(session) = d.open_ddc() else {
            self.engine.ddc_record_failure(mkey);
            return;
        };
        let (lo, hi) = Engine::brightness_bounds(&d);
        let clamped = percent.clamp(lo, hi);
        if let Some((_, max)) = session.read_vcp(0x10) {
            if max > 0 {
                let want = (f64::from(max) * f64::from(clamped) / 100.0).round();
                if session.write_vcp(0x10, want as u32).is_ok() {
                    self.engine.ddc_record_success(mkey);
                    if let Some(def) = d.def.as_ref() {
                        self.engine.remember_sdr_brightness(&def.key, clamped);
                    }
                    return;
                }
            }
        }
        self.engine.ddc_record_failure(mkey);
    }

    fn set_input_source(&self, id: &str, code: u8) -> Result<(), String> {
        let d = self
            .display(id)
            .ok_or_else(|| "Display not found.".to_string())?;
        let allowed = d.def.as_ref().is_some_and(|def| def.allow_input_switch);
        let sess = d
            .open_ddc()
            .ok_or_else(|| "DDC/CI unavailable.".to_string())?;
        sess.set_input_source(code, allowed)
    }

    fn safe_reset(&self) -> Report {
        let mut rep = Report::default();
        for d in self.engine.displays() {
            let r = self.engine.disable_gpu_color(&d);
            rep.lines.extend(r.lines);
            rep.failed |= r.failed;
            rep.warnings.extend(r.warnings);
        }
        if !rep.failed {
            if let Err(e) = self.engine.update_state(|st| {
                st.active_profile = None;
            }) {
                rep.failed = true;
                rep.lines.push(format!("State reset failed: {e}"));
            } else {
                rep.lines.push(
                    "GPU color disabled and active profile cleared (config.json unchanged).".into(),
                );
            }
        } else {
            rep.lines.push(
                "Active profile and remaining GPU color entries were kept because at least one \
                 display could not be reset."
                    .into(),
            );
        }
        let _ = ipc::send_command("reload");
        rep
    }

    fn scan(&self, id: &str) -> Option<Scan> {
        self.scan_cancelable(id, None)
    }

    fn scan_cancelable(
        &self,
        id: &str,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Option<Scan> {
        let scan = self.connected(id)?.scan_all_vcp_cancelable(cancel);
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return None;
        }
        // A display that was unplugged during the scan answers with a part or nothing.
        self.connected(id)?;
        Some(scan)
    }

    fn write_scan_notes(
        &self,
        display: &str,
        before: &str,
        after: &str,
        a: &Scan,
        b: &Scan,
    ) -> (String, Result<(), String>) {
        self.engine.learn_scan_diff(display, before, after, a, b)
    }

    fn notify(&self, command: &str) {
        let _ = ipc::send_command(command);
    }

    fn ask_tray(&self, command: &str) -> Result<String, String> {
        ipc::request(command)
    }

    fn jellyfin_status(&self) -> jellyfin::Status {
        ipc::send_command("jf-status")
            .ok()
            .and_then(|s| jellyfin::Status::from_wire(s.trim()))
            .unwrap_or_else(|| self.watch().poll_once())
    }

    fn jellyfin_test(&self) -> jellyfin::Status {
        self.watch().poll_once()
    }

    fn protect(&self, secret: &str) -> Result<String, String> {
        crate::dpapi::protect(secret)
    }

    fn autostart(&self) -> bool {
        tray::autostart_enabled()
    }

    fn set_autostart(&self, on: bool) -> Result<(), String> {
        tray::set_autostart(on)
    }

    fn open(&self, file: FileKind) {
        let paths = &self.engine.paths;
        tray::open_file(&match file {
            FileKind::Config => paths.config(),
            FileKind::Log => paths.log(),
            FileKind::ScanNotes => paths.learn_log(),
        });
    }

    fn test_pattern(&self, gdi_name: &str) {
        if let Ok(exe) = std::env::current_exe() {
            let _ = Command::new(exe)
                .arg("--config-dir")
                .arg(&self.engine.paths.dir)
                .args(["--test-pattern", gdi_name])
                .spawn();
        }
    }

    fn log(&self, message: &str) {
        log_msg(message);
    }

    fn read_log(&self) -> Option<String> {
        use std::io::{Read, Seek, SeekFrom};
        const MAX_TAIL: u64 = 128 * 1024;
        let mut f = std::fs::File::open(self.engine.paths.log()).ok()?;
        let len = f.metadata().ok()?.len();
        if len > MAX_TAIL {
            f.seek(SeekFrom::Start(len - MAX_TAIL)).ok()?;
        }
        let mut buf = Vec::with_capacity(len.min(MAX_TAIL) as usize);
        f.take(MAX_TAIL).read_to_end(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    fn driver_version(&self) -> Option<String> {
        nvidia_driver_version()
    }

    fn exe_path(&self) -> String {
        std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "Colorway.exe".into())
    }

    fn copy(&self, ctx: &eframe::egui::Context, text: &str) {
        ctx.copy_text(text.to_string());
    }
}

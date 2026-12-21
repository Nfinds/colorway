//! `--demo`: the window with invented displays and profiles, to look at the interface.
//!
//! Everything lives in memory. Nothing here reads or writes a display, the pipe, the
//! registry, the clipboard or a file of an installation; a test checks the sources.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{Duration, Local};

use crate::actions::{self, Action, LastApp, LastSwitch, Live};
use crate::assign;
use crate::color_math::Primaries;
use crate::config::{
    AppConfig, AutoRule, ColorPreset, ModeSignature, MonitorDef, ProfileDef, PROFILE_DESKTOP,
    PROFILE_VIVID,
};
use crate::engine::{GpuColor, Report};
use crate::ipc::{NOT_RUNNING, SNAPSHOT};
use crate::jellyfin::Status;
use crate::modesig::Scan;

use super::app::App;
use super::backend::{Backend, Change, FileKind, MonitorSnap};
use super::learn::Step;
use super::model::{self, LabStatus};
use super::window::{self, Script};
use super::{DashboardTab, Options};

/// The situations the demo can show.
pub const SCENES: [&str; 10] = [
    "default",
    "details",
    "diff",
    "no-tray",
    "palette",
    "unsaved",
    "learn-wait",
    "learn-found",
    "probe",
    "empty",
];

/// Opens the demo window. A scene that belongs to one view opens that view.
pub fn run(view: DashboardTab, scene: &str, options: Options) -> Result<(), String> {
    if !SCENES.contains(&scene) {
        return Err(format!("Unknown scene. Scenes: {}", SCENES.join(", ")));
    }
    let view = match scene {
        "unsaved" => DashboardTab::Lab,
        "learn-wait" | "learn-found" | "probe" => DashboardTab::Tools,
        _ => view,
    };
    let backend = Arc::new(DemoBackend::new(scene));
    let lab_open = Arc::new(AtomicBool::new(false));
    window::run(backend, view, lab_open, options, Some(script(scene)))
}

/// What a person would have clicked to get to the scene.
fn script(scene: &str) -> Script {
    let scene = scene.to_string();
    Box::new(move |app: &mut App| match scene.as_str() {
        "details" => {
            if let Some(id) = app.monitors.first().map(|m| m.id.clone()) {
                app.expanded_displays.insert(id);
            }
            if let Some(id) = app.monitors.get(1).map(|m| m.id.clone()) {
                app.expanded_displays.insert(id);
            }
            !app.monitors.is_empty()
        }
        "palette" => {
            if !app.palette.open {
                app.toggle_palette();
            }
            true
        }
        "unsaved" => {
            if !app.lab.dirty {
                app.lab.work.adjust.saturation = 1.2;
                app.changed();
            }
            true
        }
        "learn-wait" => {
            if app.system.learn.step == Step::Idle {
                app.system.learn.before = "Standard".into();
                app.start_scan(1);
            }
            app.system.learn.step == Step::WaitChange
        }
        "learn-found" => {
            match app.system.learn.step {
                Step::Idle => {
                    app.system.learn.before = "Standard".into();
                    app.start_scan(1);
                }
                Step::WaitChange => {
                    app.system.learn.after = "Creator".into();
                    app.start_scan(2);
                }
                Step::WaitReturn => app.start_scan(3),
                _ => {}
            }
            app.system.learn.step == Step::Found
        }
        "probe" => {
            if !app.system.probing && app.system.probe_results.is_empty() {
                app.start_display_probe();
            }
            !app.system.probe_results.is_empty()
        }
        _ => true,
    })
}

/// An invented wide gamut panel.
const PANEL: Primaries = Primaries::new(0.680, 0.320, 0.265, 0.690, 0.150, 0.060);

struct State {
    cfg: AppConfig,
    active: String,
    auto: bool,
    autostart: bool,
    tray: bool,
    live: Live,
    differences: Vec<String>,
    scans: u32,
}

pub struct DemoBackend {
    scene: String,
    state: Mutex<State>,
    /// Which display was previewed on or scanned.
    #[cfg(test)]
    pub touched: Mutex<Vec<(&'static str, String)>>,
}

fn monitor(key: &str, name: &str, six_axis: bool) -> MonitorDef {
    MonitorDef {
        key: key.into(),
        name: name.into(),
        match_str: name.into(),
        primaries: None,
        six_axis,
        mode_signatures: Vec::new(),
        ddc_delay_ms: 50,
        brightness_min: 0,
        brightness_max: 100,
        allow_input_switch: false,
    }
}

fn demo_config(scene: &str) -> AppConfig {
    let mut panel = monitor("demo-a", "Demo Panel 27", true);
    let signature = |name: &str, value| ModeSignature {
        name: name.into(),
        codes: [("0xDC".to_string(), value)].into(),
    };
    panel.mode_signatures = vec![signature("Standard", 0), signature("Creator", 3)];
    let tv = monitor("demo-b", "Demo TV 55", false);
    let mut cfg = AppConfig::default_with_monitors(vec![panel, tv]);
    let _ = assign::assign(&mut cfg, "photo-editor.exe", PROFILE_DESKTOP);
    let _ = assign::assign(&mut cfg, "game.exe", PROFILE_VIVID);
    let _ = assign::set_hold(&mut cfg, "game.exe", true);
    if scene == "diff" {
        // An assignment whose profile was renamed away.
        cfg.auto.rules.insert(
            0,
            AutoRule {
                name: "old-tool.exe".into(),
                profile: "Cinema".into(),
                processes: vec!["old-tool.exe".into()],
                assigned: true,
                ..Default::default()
            },
        );
    }
    if scene == "empty" {
        cfg.auto.rules.clear();
    }
    cfg
}

impl DemoBackend {
    pub fn new(scene: &str) -> Self {
        let cfg = demo_config(scene);
        let tray = scene != "no-tray";
        let live = Live {
            last_app: (scene != "empty").then(|| LastApp {
                exe: "game.exe".into(),
                path: r"D:\Games\Demo\game.exe".into(),
                title: "Demo Game".into(),
            }),
            last_switch: (scene != "empty").then(|| LastSwitch {
                profile: PROFILE_VIVID.into(),
                at: Local::now() - Duration::minutes(7),
                reason: "rule “game.exe” matched game.exe".into(),
            }),
            held_by: (scene == "default").then(|| "game.exe".into()),
            paused_remaining_secs: None,
        };
        let differences = if scene == "diff" {
            vec![
                "Demo Panel 27: HDR is on, should be off".to_string(),
                "Demo TV 55: GPU color does not match \"Natural+\"".to_string(),
            ]
        } else {
            Vec::new()
        };
        Self {
            #[cfg(test)]
            touched: Mutex::default(),
            scene: scene.to_string(),
            state: Mutex::new(State {
                cfg,
                active: PROFILE_VIVID.into(),
                auto: scene != "empty",
                autostart: true,
                tray,
                live,
                differences,
                scans: 0,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The preset a display shows under the active profile.
    fn gpu_color(&self, key: &str) -> GpuColor {
        let state = self.state();
        state
            .cfg
            .find_profile(&state.active)
            .and_then(|p| p.settings.get(key))
            .and_then(|s| s.color_preset.clone())
            .map_or(GpuColor::Off, GpuColor::Preset)
    }
}

impl Backend for DemoBackend {
    fn config(&self) -> AppConfig {
        self.state().cfg.clone()
    }

    fn config_problem(&self) -> Option<String> {
        None
    }

    fn reload_config(&self) {}

    fn reload_state(&self) {}

    fn active_profile(&self) -> Option<ProfileDef> {
        let state = self.state();
        state.cfg.find_profile(&state.active).cloned()
    }

    fn auto_enabled(&self) -> bool {
        self.state().auto
    }

    fn save_auto_enabled(&self, on: bool) -> Result<(), String> {
        self.state().auto = on;
        Ok(())
    }

    fn change_config(&self, change: Change) -> Result<(), String> {
        let mut state = self.state();
        let mut next = state.cfg.clone();
        change(&mut next)?;
        state.cfg = next;
        Ok(())
    }

    fn read_displays(&self) -> Vec<MonitorSnap> {
        if self.scene == "empty" {
            return Vec::new();
        }
        let hdr = self.active_profile().is_some_and(|p| p.uses_hdr());
        let panel = MonitorSnap {
            id: "demo-a".into(),
            key: Some("demo-a".into()),
            name: "Demo Panel 27".into(),
            gdi_name: r"\\.\DISPLAY1".into(),
            target_id: 4353,
            mode_ok: true,
            mode: if hdr { "HDR" } else { "SDR" },
            bits: 10,
            hdr_on: hdr,
            hdr_supported: true,
            hdr_user_enabled: hdr,
            acm_on: false,
            wcg_supported: true,
            mhc2_supported: Some(true),
            policy_limited: false,
            gpu: self.gpu_color("demo-a"),
            app_profile: "sRGB IEC61966-2.1".into(),
            brightness: (!hdr).then_some((62, 100)),
            brightness_bounds: (0, 100),
            contrast: Some((70, 100)),
            six_axis: true,
            allow_input_switch: false,
            primaries: PANEL,
            detected_mode: Some("Standard".into()),
            edid: crate::edid::EdidInfo {
                status: "ok",
                blocks: 3,
                checksum_ok: true,
                edid_version: Some("1.4".into()),
                primaries: Some(PANEL),
                srgb_warning: None,
                hdr: Some(crate::edid::HdrMetadata {
                    eotfs: crate::edid::HdrEotfs {
                        sdr: true,
                        traditional_hdr: false,
                        st2084_pq: true,
                        hlg: false,
                    },
                    max_luminance_nits: Some(997.0),
                    max_frame_avg_nits: Some(254.0),
                    min_luminance_nits: Some(0.005),
                }),
            },
        };
        let tv = MonitorSnap {
            id: "demo-b".into(),
            key: Some("demo-b".into()),
            name: "Demo TV 55".into(),
            gdi_name: r"\\.\DISPLAY2".into(),
            target_id: 4357,
            mode_ok: true,
            mode: "SDR",
            bits: 8,
            hdr_on: false,
            hdr_supported: true,
            hdr_user_enabled: false,
            acm_on: true,
            wcg_supported: true,
            mhc2_supported: Some(true),
            policy_limited: false,
            gpu: self.gpu_color("demo-b"),
            app_profile: "sRGB IEC61966-2.1".into(),
            brightness: None,
            brightness_bounds: (0, 100),
            contrast: None,
            six_axis: false,
            allow_input_switch: true,
            primaries: PANEL,
            detected_mode: None,
            edid: crate::edid::EdidInfo {
                status: "ok",
                blocks: 2,
                checksum_ok: true,
                edid_version: Some("1.4".into()),
                primaries: Some(PANEL),
                srgb_warning: Some("EDID reports exact sRGB primaries."),
                hdr: Some(crate::edid::HdrMetadata {
                    eotfs: crate::edid::HdrEotfs {
                        sdr: true,
                        traditional_hdr: false,
                        st2084_pq: true,
                        hlg: true,
                    },
                    max_luminance_nits: Some(600.0),
                    max_frame_avg_nits: Some(400.0),
                    min_luminance_nits: None,
                }),
            },
        };
        let mut displays = vec![panel, tv];
        if self.scene == "diff" {
            displays.push(MonitorSnap {
                id: "demo-c".into(),
                key: None,
                name: "Demo Projector".into(),
                gdi_name: r"\\.\DISPLAY3".into(),
                target_id: 4361,
                mode_ok: false,
                mode: "?",
                bits: 0,
                hdr_on: false,
                hdr_supported: false,
                hdr_user_enabled: false,
                acm_on: false,
                wcg_supported: false,
                mhc2_supported: Some(false),
                policy_limited: false,
                gpu: GpuColor::Unreadable("not an NVIDIA output".into()),
                app_profile: "-".into(),
                brightness: None,
                brightness_bounds: (0, 100),
                contrast: None,
                six_axis: false,
                allow_input_switch: false,
                primaries: Primaries::SRGB,
                detected_mode: None,
                edid: crate::edid::parse_edid(&[]),
            });
        }
        displays
    }

    fn differences(&self) -> Vec<String> {
        self.state().differences.clone()
    }

    fn apply(&self, profile: &ProfileDef, _force: bool, _reason: &str) -> Report {
        let mut state = self.state();
        state.active = profile.name.clone();
        state.differences.clear();
        Report::default()
    }

    fn preview(&self, id: &str, preset: &ColorPreset) -> LabStatus {
        #[cfg(test)]
        self.touched.lock().unwrap().push(("preview", id.into()));
        let name = self.read_displays().into_iter().find(|d| d.id == id);
        match name {
            Some(d) if d.hdr_on => LabStatus::note(model::hdr_message(&d.name)),
            _ => model::live_result(&preset.name, Report::default()),
        }
    }

    fn set_brightness(&self, _id: &str, _percent: i32) {}

    fn set_input_source(&self, id: &str, code: u8) -> Result<(), String> {
        let allowed = self
            .read_displays()
            .into_iter()
            .find(|d| d.id == id)
            .is_some_and(|d| d.allow_input_switch);
        if !allowed {
            return Err(
                "Input switching (0x60) is disabled. Enable AllowInputSwitch first.".into(),
            );
        }
        crate::display::input_source_label(code)
            .map(|_| ())
            .ok_or_else(|| format!("Input source 0x{code:02X} is not allowed."))
    }

    fn safe_reset(&self) -> Report {
        let mut state = self.state();
        state.active.clear();
        state.differences.clear();
        let mut r = Report::default();
        r.lines
            .push("Demo: GPU color disabled and active profile cleared.".into());
        r
    }

    fn scan(&self, _id: &str) -> Option<Scan> {
        #[cfg(test)]
        self.touched.lock().unwrap().push(("scan", _id.into()));
        let mut state = self.state();
        state.scans += 1;
        // The second scan of three sees the other mode.
        let other = state.scans % 3 == 2;
        let mode = u32::from(other);
        Some(
            [
                (0x10, (62, 100)),
                (0x12, (70, 100)),
                (0x14, (5 + 6 * mode, 11)),
                (0x16, (50, 100)),
                (0xDC, (3 * mode, 5)),
            ]
            .into(),
        )
    }

    fn write_scan_notes(
        &self,
        display: &str,
        before: &str,
        after: &str,
        a: &Scan,
        b: &Scan,
    ) -> (String, Result<(), String>) {
        let mut text = format!("{display}: \"{before}\" → \"{after}\"\n");
        for (code, (now, max)) in b {
            if let Some((was, _)) = a.get(code).filter(|v| v.0 != *now) {
                text.push_str(&format!("  0x{code:02X}: {was}/{max} → {now}/{max}\n"));
            }
        }
        (text, Ok(()))
    }

    fn notify(&self, command: &str) {
        let Some(profile) = command.strip_prefix(crate::ipc::MANUAL_CHOICE) else {
            return;
        };
        self.state().live.last_switch = Some(LastSwitch {
            profile: profile.trim().into(),
            at: Local::now(),
            reason: "chosen in the window".into(),
        });
    }

    fn ask_tray(&self, command: &str) -> Result<String, String> {
        if !self.state().tray {
            return Err(NOT_RUNNING.into());
        }
        if command == SNAPSHOT {
            let state = self.state();
            let snapshot = actions::snapshot(
                &state.cfg,
                Some(state.active.clone()),
                state.auto,
                state.live.clone(),
            );
            return Ok(serde_json::json!(snapshot).to_string());
        }
        match Action::from_command(command) {
            Some(Ok(Action::PauseAuto { minutes })) => {
                let mut st = self.state();
                let secs = minutes.min(480).saturating_mul(60);
                st.live.paused_remaining_secs = (secs > 0).then_some(secs);
                Ok("done".into())
            }
            Some(Ok(action)) => {
                let mut change = |cfg: &mut AppConfig| match &action {
                    Action::Assign { app, profile } => {
                        assign::assign(cfg, app, profile).map(|_| ())
                    }
                    Action::Unassign { app } => assign::unassign(cfg, app).map(|_| ()),
                    Action::SetHold { app, on } => assign::set_hold(cfg, app, *on),
                    _ => Ok(()),
                };
                self.change_config(&mut change).map(|()| "done".into())
            }
            _ => Err("not part of the demo".into()),
        }
    }

    fn jellyfin_status(&self) -> Status {
        if self.state().tray && self.scene != "empty" {
            Status {
                connected: true,
                text: "connected, nothing playing on this PC".into(),
            }
        } else {
            Status {
                connected: false,
                text: "not set up".into(),
            }
        }
    }

    fn jellyfin_test(&self) -> Status {
        self.jellyfin_status()
    }

    fn protect(&self, _secret: &str) -> Result<String, String> {
        Ok("demo".into())
    }

    fn autostart(&self) -> bool {
        self.state().autostart
    }

    fn set_autostart(&self, on: bool) -> Result<(), String> {
        self.state().autostart = on;
        Ok(())
    }

    fn open(&self, _file: FileKind) {}

    fn test_pattern(&self, _gdi_name: &str) {}

    fn log(&self, _message: &str) {}

    fn read_log(&self) -> Option<String> {
        if self.scene == "empty" {
            return None;
        }
        Some(
            "2026-01-12 18:01:02  Colorway started\n\
             2026-01-12 18:01:03  Profile \"Desktop\" applied (start): everything already matched\n\
             2026-01-12 18:14:40  Auto switch – game.exe\n\
             2026-01-12 18:14:41  Profile \"Game (SDR)\" applied (auto): Demo Panel 27: color \"Vivid\"\n\
             2026-01-12 18:20:05  Differences from profile: Demo TV 55: ACM is off, should be on\n\
             2026-01-12 18:20:09  Watchdog: GPU color: Demo TV 55: Set: NVAPI_ERROR (-104)\n\
             2026-01-12 18:30:00  Configuration reloaded\n"
                .into(),
        )
    }

    fn probe_displays(
        &self,
    ) -> (
        Vec<crate::display::GpuInfo>,
        Vec<crate::display::DisplayProbe>,
    ) {
        let gpus = vec![crate::display::GpuInfo {
            vendor: "NVIDIA".into(),
            name: "Demo GPU 9000".into(),
            driver_version: Some("999.99".into()),
            active: true,
        }];
        let probes = self
            .read_displays()
            .into_iter()
            .map(|m| crate::display::DisplayProbe {
                id: m.id.clone(),
                key: m.key.clone(),
                name: m.name.clone(),
                gdi_name: m.gdi_name.clone(),
                target_id: m.target_id,
                match_id: m.name.to_ascii_uppercase().replace(' ', ""),
                mode: m.mode.to_string(),
                bits: m.bits,
                hdr_supported: m.hdr_supported,
                hdr_on: m.hdr_on,
                wcg_supported: m.wcg_supported,
                wcg_on: m.acm_on,
                policy_limited: m.policy_limited,
                nvapi_status: if matches!(m.gpu, GpuColor::Unreadable(_)) {
                    "Unavailable".into()
                } else {
                    "Readable (inactive) · Set untested (read-only)".into()
                },
                mhc2: m.mhc2_supported.map(|s| crate::display::Mhc2CapsInfo {
                    supported: s,
                    lut_entries: if s { 4096 } else { 0 },
                    matrix_rows: if s { 3 } else { 0 },
                    matrix_cols: if s { 3 } else { 0 },
                }),
                edid: m.edid.clone(),
                ddc: crate::display::DdcProbe {
                    responded: m.brightness.is_some(),
                    cooling_down_secs: 0,
                    brightness: m.brightness,
                    contrast: m.contrast,
                    six_axis_codes: if m.six_axis {
                        (0x59u8..=0x5Eu8).collect()
                    } else {
                        Vec::new()
                    },
                },
                suggested_key: m.name.to_ascii_lowercase().replace(' ', "-"),
                suggested_primaries: m.primaries,
                suggested_six_axis: m.six_axis,
            })
            .collect();
        (gpus, probes)
    }

    fn driver_version(&self) -> Option<String> {
        Some("999.99".into())
    }

    fn exe_path(&self) -> String {
        r"C:\Program Files\Colorway\Colorway.exe".into()
    }

    fn copy(&self, _ctx: &eframe::egui::Context, _text: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the demo and the views must not reach for: the real program goes through
    /// `RealBackend` only.
    const REAL: [&str; 21] = [
        "Engine::new",
        "RealBackend",
        "Display::",
        "std::fs",
        "File::",
        "OpenOptions",
        "ipc::send_command",
        "ipc::request",
        "tray::",
        "dpapi::",
        "JellyfinWatch",
        "log_msg",
        "Command::new",
        "copy_text",
        "std::net",
        "std::process",
        "windows::",
        "WinHttp",
        "ShellExecute",
        "OpenClipboard",
        "std::env",
    ];

    #[test]
    fn the_demo_and_the_views_cannot_reach_the_real_program() {
        let sources = [
            ("demo.rs", include_str!("demo.rs")),
            ("app.rs", include_str!("app.rs")),
            ("shell.rs", include_str!("shell.rs")),
            ("displays.rs", include_str!("displays.rs")),
            ("color_lab.rs", include_str!("color_lab.rs")),
            ("automation.rs", include_str!("automation.rs")),
            ("system.rs", include_str!("system.rs")),
            ("palette.rs", include_str!("palette.rs")),
            ("learn.rs", include_str!("learn.rs")),
            ("model.rs", include_str!("model.rs")),
            ("widgets.rs", include_str!("widgets.rs")),
            ("window.rs", include_str!("window.rs")),
            ("test_pattern.rs", include_str!("test_pattern.rs")),
        ];
        for (name, source) in sources {
            // The tests name the words they look for.
            let code = source.split("#[cfg(test)]").next().unwrap_or_default();
            for word in REAL {
                assert!(!code.contains(word), "{name} uses {word}");
            }
        }
    }

    #[test]
    fn a_change_in_the_demo_stays_in_memory() {
        let demo = DemoBackend::new("default");
        let action = Action::Assign {
            app: "tool.exe".into(),
            profile: PROFILE_DESKTOP.into(),
        };
        demo.ask_tray(&action.command()).unwrap();
        assert!(assign::assigned_rule(&demo.config(), "tool.exe").is_some());
        assert!(assign::assigned_rule(&DemoBackend::new("default").config(), "tool.exe").is_none());
        assert_eq!(
            DemoBackend::new("no-tray").ask_tray(SNAPSHOT),
            Err(NOT_RUNNING.to_string())
        );
    }

    #[test]
    fn the_demo_data_holds_nothing_of_a_real_machine() {
        for scene in SCENES {
            let demo = DemoBackend::new(scene);
            for d in demo.read_displays() {
                assert!(d.name.starts_with("Demo "), "{}", d.name);
            }
        }
    }
}

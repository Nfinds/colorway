//! What the views show, as plain functions of the data. No drawing and no side effects.

use crate::actions::{LastSwitch, Snapshot};
use crate::assign;
use crate::color_math::{
    build_matrix, linear_to_srgb, mul_vec, regamma, srgb_to_linear, ColorAdjust, Primaries,
};
use crate::config::{AppConfig, AutoRule, ColorPreset, ProfileDef, PRESET_NATURAL};
use crate::engine::{GpuColor, Report};

use super::backend::MonitorSnap;

/// The line under the header of the Color Lab.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LabStatus {
    pub text: String,
    /// The preset is on the screen, so unsaved changes are worth a note.
    pub live: bool,
}

impl LabStatus {
    pub fn note(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            live: false,
        }
    }

    pub fn shown(&self, unsaved: bool) -> String {
        if self.live && unsaved {
            format!("{} · unsaved", self.text)
        } else {
            self.text.clone()
        }
    }
}

pub fn hdr_message(display: &str) -> String {
    format!("{display} is in HDR. Color Lab only affects SDR.")
}

pub fn creator_message(display: &str) -> String {
    format!("{display} is set to Creator in its own menu. Switch it to Standard.")
}

/// The status after a live change, and whether the preset is shown.
pub fn live_result(preset: &str, report: Report) -> LabStatus {
    if report.failed {
        return LabStatus::note(report.lines.join("  "));
    }
    let suffix = if report.used_mhc2 { " · MHC2" } else { "" };
    let text = match (report.dither_problem, report.warnings.first()) {
        (Some(problem), _) => format!("Live: {preset}{suffix} ({problem})"),
        (None, Some(warn)) => format!("Live: {preset}{suffix} ({warn})"),
        (None, None) => format!("Live: {preset}{suffix}"),
    };
    LabStatus { text, live: true }
}

pub fn differences_label(count: usize) -> String {
    match count {
        0 => "In sync".into(),
        1 => "1 difference".into(),
        n => format!("{n} differences"),
    }
}

pub fn difference_title(count: usize, profile: &str) -> String {
    format!("{} from {profile}", differences_label(count))
}

pub fn match_sentence(displays: usize, profile: &str) -> String {
    match displays {
        1 => format!("The display matches {profile}."),
        2 => format!("Both displays match {profile}."),
        n => format!("All {n} displays match {profile}."),
    }
}

pub fn applied_sentence(profile: &str, changes: &[String]) -> String {
    if changes.is_empty() {
        format!("{profile} is active. Everything already matched.")
    } else {
        format!("{profile} is active · {}", changes.join(" · "))
    }
}

/// The one state strip of the Displays view.
#[derive(Debug, Clone, PartialEq)]
pub enum Strip {
    Applying(String),
    Failed(Vec<String>),
    Result(String),
    Checking,
    Differences { title: String, lines: Vec<String> },
    InSync { text: String, note: String },
}

#[derive(Default)]
pub struct StripFacts<'a> {
    pub applying: Option<&'a str>,
    /// Error lines of the last apply.
    pub failed: &'a [String],
    /// The sentence after an apply, while it is shown.
    pub result: Option<&'a str>,
    pub checking: bool,
    pub differences: &'a [String],
    pub displays: usize,
    pub profile: &'a str,
    pub checked_at: &'a str,
    pub held_by: Option<&'a str>,
}

/// The first state that applies.
pub fn strip(f: &StripFacts) -> Strip {
    if let Some(profile) = f.applying {
        Strip::Applying(format!("Applying {profile}…"))
    } else if !f.failed.is_empty() {
        Strip::Failed(f.failed.to_vec())
    } else if let Some(result) = f.result {
        Strip::Result(result.to_string())
    } else if f.checking {
        Strip::Checking
    } else if !f.differences.is_empty() {
        Strip::Differences {
            title: difference_title(f.differences.len(), f.profile),
            lines: f.differences.to_vec(),
        }
    } else {
        Strip::InSync {
            text: match_sentence(f.displays, f.profile),
            note: match f.held_by {
                Some(app) => format!("Held while {app} is open"),
                None => format!("Checked {}", f.checked_at),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LogLevel {
    Error,
    Warning,
    Done,
    Plain,
}

/// The level of a line of the activity log, which is plain text.
pub fn log_level(line: &str) -> LogLevel {
    let has = |words: &[&str]| words.iter().any(|w| line.contains(w));
    if has(&["PANIC", "-104", "Error", "error:", "failed"]) {
        LogLevel::Error
    } else if has(&["Difference"]) {
        LogLevel::Warning
    } else if has(&["Colorway started", "MonitorProfile (Rust)", "\" applied ("]) {
        LogLevel::Done
    } else {
        LogLevel::Plain
    }
}

/// The last 65 lines, newest first.
pub fn log_tail(log: &str) -> Vec<String> {
    log.lines().rev().take(65).map(str::to_string).collect()
}

pub fn mode_tag(ok: bool, mode: &str, bits: u32) -> String {
    if ok {
        format!("{mode} · {bits}-bit")
    } else {
        "Mode not readable".into()
    }
}

/// The value of the fact `GPU color`, and the reason if it cannot be read.
pub fn gpu_fact(gpu: &GpuColor) -> (String, Option<String>) {
    match gpu {
        GpuColor::Preset(name) => (name.clone(), None),
        GpuColor::Mhc2(name) => (format!("{name} · MHC2"), None),
        GpuColor::Off => ("Off".into(), None),
        GpuColor::Custom => ("Custom matrix".into(), None),
        GpuColor::Unreadable(why) => ("Not readable".into(), Some(why.clone())),
    }
}

pub fn percent((current, max): (u32, u32)) -> Option<f64> {
    (max > 0).then(|| (100.0 * f64::from(current) / f64::from(max)).round())
}

/// What a profile does with one display: `HDR`, `SDR · preset` or `SDR`.
fn setting_of(profile: &ProfileDef, key: &str) -> Option<String> {
    let s = profile.settings.get(key)?;
    Some(match (s.hdr, &s.color_preset) {
        (Some(true), _) => "HDR".into(),
        (_, Some(preset)) => format!("SDR · {preset}"),
        _ => "SDR".into(),
    })
}

/// The caption of a display panel.
pub fn profile_sets(profile: &ProfileDef, key: &str) -> Option<String> {
    setting_of(profile, key).map(|s| format!("{} sets {s}", profile.name))
}

/// The tooltip of a profile, one line per display.
pub fn profile_lines(cfg: &AppConfig, profile: &ProfileDef) -> String {
    let name_of = |key: &str| {
        cfg.monitors
            .iter()
            .find(|m| m.key == key)
            .map_or_else(|| key.to_string(), |m| m.name.clone())
    };
    let lines: Vec<String> = profile
        .settings
        .keys()
        .filter_map(|key| setting_of(profile, key).map(|s| format!("{}: {s}", name_of(key))))
        .collect();
    if lines.is_empty() {
        "No displays assigned".into()
    } else {
        lines.join("\n")
    }
}

/// A short summary of what a rule matches; `None` if its fields name nothing.
pub fn rule_summary(rule: &AutoRule) -> Option<String> {
    let list = |items: &[String]| {
        let mut shown: Vec<&str> = items.iter().take(4).map(String::as_str).collect();
        if items.len() > shown.len() {
            shown.push("…");
        }
        shown.join(", ")
    };
    let mut parts = Vec::new();
    if !rule.processes.is_empty() {
        parts.push(list(&rule.processes));
    }
    if !rule.title_contains.is_empty() {
        parts.push(format!("title contains {}", list(&rule.title_contains)));
    }
    if !rule.path_contains.is_empty() {
        parts.push(format!("path contains {}", list(&rule.path_contains)));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The result line of "Test a rule". Nothing is switched.
pub fn rule_test(cfg: &AppConfig, exe: &str, path: &str, title: &str) -> String {
    match cfg.auto.rule_for(exe, path, title) {
        Some(rule) => format!(
            "Match: rule “{}” → profile “{}”",
            rule.name,
            cfg.profile_name(&rule.profile)
        ),
        None => {
            let default = cfg.auto.default_profile.as_deref();
            format!(
                "No rule matches → default profile “{}”",
                default.map_or_else(|| "-".to_string(), |p| cfg.profile_name(p))
            )
        }
    }
}

/// The example programs of "Test a rule": chip, program, window title, path.
pub const RULE_EXAMPLES: [(&str, &str, &str, &str); 4] = [
    (
        "Steam game",
        "game.exe",
        "Demo",
        r"D:\Steam\steamapps\common\Demo\game.exe",
    ),
    (
        "Netflix",
        "brave.exe",
        "Netflix – Brave",
        r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
    ),
    (
        "VLC",
        "vlc.exe",
        "Movie.mkv - VLC",
        r"C:\Program Files\VideoLAN\VLC\vlc.exe",
    ),
    (
        "YouTube",
        "brave.exe",
        "YouTube – Brave",
        r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
    ),
];

pub fn watched_display(cfg: &AppConfig) -> String {
    let key = cfg.auto.monitor.as_deref();
    key.and_then(|k| cfg.monitors.iter().find(|m| m.key == k))
        .map_or_else(|| "primary".to_string(), |m| m.name.clone())
}

pub fn last_switch_line(last: Option<&LastSwitch>) -> String {
    match last {
        Some(s) => format!(
            "Last switch: {} at {} · {}",
            s.profile,
            s.at.format("%H:%M"),
            s.reason
        ),
        None => "No profile switch since Colorway started.".into(),
    }
}

/// The states of the panel "Last app".
#[derive(Debug, Clone, PartialEq)]
pub enum LastAppPanel {
    Reading,
    NoTray,
    NoApp,
    App {
        app: String,
        title: String,
        /// Why the app cannot be assigned; then there are no chips.
        blocked: Option<String>,
        /// The profile of the assignment.
        assigned: Option<String>,
        /// A general rule that matches today: its name and profile.
        general: Option<(String, String)>,
    },
}

/// `read` is the snapshot and whether it came from a running tray.
pub fn last_app_panel(cfg: &AppConfig, read: Option<&(Snapshot, bool)>) -> LastAppPanel {
    let Some((snap, tray)) = read else {
        return LastAppPanel::Reading;
    };
    if !tray {
        return LastAppPanel::NoTray;
    }
    let Some(app) = &snap.live.last_app else {
        return LastAppPanel::NoApp;
    };
    let blocked = assign::not_assignable(&app.exe).map(|why| why.message(&app.exe));
    let assigned = assign::assigned_rule(cfg, &app.exe).map(|r| cfg.profile_name(&r.profile));
    let general = if assigned.is_some() || blocked.is_some() {
        None
    } else {
        assign::general_rule(cfg, &app.exe, &app.path, &app.title)
            .map(|r| (r.name.clone(), cfg.profile_name(&r.profile)))
    };
    LastAppPanel::App {
        app: app.exe.clone(),
        title: app.title.clone(),
        blocked,
        assigned,
        general,
    }
}

/// The preset the Color Lab opens with for a display: the one of the active profile, else
/// the natural one, else the first.
pub fn lab_preset_for(cfg: &AppConfig, profile: Option<&ProfileDef>, key: &str) -> ColorPreset {
    let assigned = profile
        .and_then(|p| p.settings.get(key))
        .and_then(|s| s.color_preset.as_deref());
    assigned
        .and_then(|name| cfg.find_preset(name))
        .or_else(|| cfg.find_preset(PRESET_NATURAL))
        .or_else(|| cfg.color_presets.first())
        .cloned()
        .unwrap_or_else(|| neutral_preset(PRESET_NATURAL))
}

pub fn neutral_preset(name: &str) -> ColorPreset {
    ColorPreset {
        name: name.to_string(),
        adjust: ColorAdjust::default(),
        six_axis: Some(ColorPreset::neutral6()),
        brightness_percent: None,
    }
}

/// A profile that still names the preset keeps it from being deleted.
pub fn preset_in_use(cfg: &AppConfig, name: &str) -> bool {
    cfg.profiles.iter().any(|p| {
        p.settings.values().any(|s| {
            s.color_preset
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(name))
        })
    })
}

/// One slider of the Color Lab, in the units it is shown in.
pub struct Control {
    pub label: &'static str,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub get: fn(&ColorAdjust) -> f64,
    pub set: fn(&mut ColorAdjust, f64),
    pub shown: fn(f64) -> String,
}

fn hundredths(v: f64) -> f64 {
    v.round() / 100.0
}

/// `+0` for zero, also for the zero of a negative rounding.
fn signed(v: f64) -> String {
    format!("{:+.0}", v.round() + 0.0)
}

fn percent_text(v: f64) -> String {
    format!("{v:.0} %")
}

pub const BASIC: [Control; 3] = [
    Control {
        label: "Color space (sRGB ↔ native)",
        min: 0.0,
        max: 100.0,
        step: 1.0,
        get: |a| a.gamut * 100.0,
        set: |a, v| a.gamut = hundredths(v),
        shown: percent_text,
    },
    Control {
        label: "Saturation",
        min: 0.0,
        max: 200.0,
        step: 1.0,
        get: |a| a.saturation * 100.0,
        set: |a, v| a.saturation = hundredths(v),
        shown: percent_text,
    },
    Control {
        label: "Warmth (cool ↔ warm)",
        min: -100.0,
        max: 100.0,
        step: 1.0,
        get: |a| a.warmth * 100.0,
        set: |a, v| a.warmth = hundredths(v),
        shown: signed,
    },
];

pub const ADVANCED: [Control; 6] = [
    Control {
        label: "Hue",
        min: -30.0,
        max: 30.0,
        step: 1.0,
        get: |a| a.hue,
        set: |a, v| a.hue = v.round(),
        shown: |v| format!("{}°", signed(v)),
    },
    Control {
        label: "Tint (green ↔ magenta)",
        min: -100.0,
        max: 100.0,
        step: 1.0,
        get: |a| a.tint * 100.0,
        set: |a, v| a.tint = hundredths(v),
        shown: signed,
    },
    Control {
        label: "Gamma (2.20 = neutral)",
        min: 1.8,
        max: 2.8,
        step: 0.01,
        get: |a| a.gamma,
        set: |a, v| a.gamma = v,
        shown: |v| format!("{v:.2}"),
    },
    Control {
        label: "Contrast",
        min: 70.0,
        max: 130.0,
        step: 1.0,
        get: |a| a.contrast * 100.0,
        set: |a, v| a.contrast = hundredths(v),
        shown: percent_text,
    },
    Control {
        label: "Black lift",
        min: 0.0,
        max: 10.0,
        step: 0.1,
        get: |a| a.black_lift * 100.0,
        set: |a, v| a.black_lift = v / 100.0,
        shown: |v| format!("{v:.1} %"),
    },
    Control {
        label: "Shadows (darker ↔ lighter)",
        min: -100.0,
        max: 100.0,
        step: 1.0,
        get: |a| a.shadows * 100.0,
        set: |a, v| a.shadows = hundredths(v),
        shown: signed,
    },
];

/// What the preset does to one sRGB colour, for the swatches of the preview.
pub fn transformed(adjust: &ColorAdjust, rgb: [u8; 3]) -> [u8; 3] {
    let matrix = build_matrix(adjust, Primaries::SRGB);
    let linear = rgb.map(|c| srgb_to_linear(f64::from(c) / 255.0));
    mul_vec(&matrix, linear).map(|v| {
        let encoded = if adjust.needs_lut() {
            regamma(adjust, v)
        } else {
            linear_to_srgb(v.clamp(0.0, 1.0))
        };
        (encoded.clamp(0.0, 1.0) * 255.0).round() as u8
    })
}

/// The tone curve of the preview: 49 points from black to white.
pub fn tone_curve(adjust: &ColorAdjust) -> Vec<(f32, f32)> {
    (0..=48)
        .map(|i| {
            let x = f64::from(i) / 48.0;
            let y = if adjust.needs_lut() {
                regamma(adjust, srgb_to_linear(x))
            } else {
                x
            };
            (x as f32, y as f32)
        })
        .collect()
}

/// The configuration an MCP client needs to start this program.
pub fn client_config(exe: &str) -> String {
    // A JSON string, so backslashes of the path are escaped.
    let exe = serde_json::json!(exe).to_string();
    format!(
        "{{\n  \"mcpServers\": {{\n    \"colorway\": {{\n      \"command\": {exe},\n      \"args\": [\"--mcp\"]\n    }}\n  }}\n}}"
    )
}

/// The name of a display; with its screen when another display is called the same.
pub fn display_label(monitors: &[MonitorSnap], m: &MonitorSnap) -> String {
    if monitors.iter().any(|o| o.id != m.id && o.name == m.name) {
        let screen = m.gdi_name.trim_start_matches(r"\\.\");
        format!("{} ({screen})", m.name)
    } else {
        m.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{self, LastApp, Live};
    use crate::config::{MonitorSettings, PROFILE_DESKTOP, PROFILE_VIVID};

    fn config() -> AppConfig {
        AppConfig::default_with_monitors(Vec::new())
    }

    fn seen(cfg: &AppConfig, exe: &str, title: &str) -> (Snapshot, bool) {
        let live = Live {
            last_app: Some(LastApp {
                exe: exe.into(),
                path: format!(r"D:\Games\{exe}"),
                title: title.into(),
            }),
            ..Live::default()
        };
        (actions::snapshot(cfg, None, true, live), true)
    }

    #[test]
    fn the_status_words_count_differences() {
        assert_eq!(differences_label(0), "In sync");
        assert_eq!(differences_label(1), "1 difference");
        assert_eq!(differences_label(3), "3 differences");
        assert_eq!(difference_title(1, "Desktop"), "1 difference from Desktop");
        assert_eq!(match_sentence(1, "D"), "The display matches D.");
        assert_eq!(match_sentence(2, "D"), "Both displays match D.");
        assert_eq!(match_sentence(3, "D"), "All 3 displays match D.");
    }

    #[test]
    fn the_state_strip_shows_the_first_state_that_applies() {
        let differences = vec!["A: HDR is on, should be off".to_string()];
        let failed = vec!["A: HDR on failed".to_string()];
        let mut f = StripFacts {
            differences: &differences,
            displays: 2,
            profile: "Desktop",
            checked_at: "14:05",
            applying: Some("Desktop"),
            failed: &failed,
            result: Some("Desktop is active. Everything already matched."),
            checking: true,
            held_by: None,
        };
        assert_eq!(strip(&f), Strip::Applying("Applying Desktop…".into()));
        f.applying = None;
        assert_eq!(strip(&f), Strip::Failed(failed.clone()));
        f.failed = &[];
        assert!(matches!(strip(&f), Strip::Result(_)));
        f.result = None;
        assert_eq!(strip(&f), Strip::Checking);
        f.checking = false;
        assert!(matches!(strip(&f), Strip::Differences { .. }));
        f.differences = &[];
        assert_eq!(
            strip(&f),
            Strip::InSync {
                text: "Both displays match Desktop.".into(),
                note: "Checked 14:05".into()
            }
        );
        f.held_by = Some("game.exe");
        assert!(matches!(
            strip(&f),
            Strip::InSync { note, .. } if note == "Held while game.exe is open"
        ));
    }

    #[test]
    fn log_lines_of_the_engine_get_their_level() {
        for (line, level) in [
            ("Profile \"Desktop\" applied (menu): ok", LogLevel::Done),
            ("Colorway started", LogLevel::Done),
            // Older log files start with the former product name.
            ("MonitorProfile (Rust) started", LogLevel::Done),
            ("Differences from profile: A: HDR is on", LogLevel::Warning),
            (
                "Watchdog: GPU color: A: Set: NVAPI_ERROR (-104)",
                LogLevel::Error,
            ),
            (
                "Profile \"Desktop\" applied (menu): A: DDC 0x10=5 failed",
                LogLevel::Error,
            ),
            ("Error: CreateWindowExW failed", LogLevel::Error),
            ("Color Lab error: no window", LogLevel::Error),
            ("Configuration reloaded", LogLevel::Plain),
        ] {
            assert_eq!(log_level(line), level, "{line}");
        }
    }

    #[test]
    fn the_activity_shows_the_newest_65_lines_first() {
        let log: String = (1..=70).map(|i| format!("line {i}\n")).collect();
        let tail = log_tail(&log);
        assert_eq!(tail.len(), 65);
        assert_eq!(tail[0], "line 70");
        assert_eq!(tail[64], "line 6");
    }

    #[test]
    fn a_live_preview_is_marked_only_when_it_is_on_the_screen() {
        let ok = live_result("Vivid", Report::default());
        assert_eq!(ok.shown(false), "Live: Vivid");
        assert_eq!(ok.shown(true), "Live: Vivid · unsaved");
        let failed = Report {
            lines: vec!["A: color failed".into()],
            failed: true,
            ..Report::default()
        };
        let failed = live_result("Vivid", failed);
        assert_eq!(failed.shown(true), "A: color failed");
        let dither = Report {
            dither_problem: Some("dithering not set".into()),
            ..Report::default()
        };
        assert_eq!(
            live_result("Vivid", dither).shown(false),
            "Live: Vivid (dithering not set)"
        );
    }

    #[test]
    fn the_panel_facts_have_their_words() {
        assert_eq!(mode_tag(true, "HDR", 10), "HDR · 10-bit");
        assert_eq!(mode_tag(false, "?", 0), "Mode not readable");
        assert_eq!(gpu_fact(&GpuColor::Off).0, "Off");
        assert_eq!(gpu_fact(&GpuColor::Preset("Vivid".into())).0, "Vivid");
        assert_eq!(gpu_fact(&GpuColor::Mhc2("Vivid".into())).0, "Vivid · MHC2");
        assert_eq!(gpu_fact(&GpuColor::Custom).0, "Custom matrix");
        let mhc2_rep = Report {
            lines: vec!["Demo: color \"Vivid\" via MHC2".into()],
            used_mhc2: true,
            ..Default::default()
        };
        assert_eq!(live_result("Vivid", mhc2_rep).text, "Live: Vivid · MHC2");
        let spoof_rep = Report {
            lines: vec!["Demo: color \"via MHC2\"".into()],
            used_mhc2: false,
            ..Default::default()
        };
        assert_eq!(live_result("via MHC2", spoof_rep).text, "Live: via MHC2");
        let (value, why) = gpu_fact(&GpuColor::Unreadable("no NVIDIA GPU".into()));
        assert_eq!(value, "Not readable");
        assert_eq!(why.as_deref(), Some("no NVIDIA GPU"));
        assert_eq!(percent((31, 50)), Some(62.0));
        assert_eq!(percent((3, 0)), None);
    }

    #[test]
    fn a_profile_says_what_it_does_with_each_display() {
        let mut cfg = config();
        let mut profile = cfg.profiles[0].clone();
        profile.settings.clear();
        assert_eq!(profile_lines(&cfg, &profile), "No displays assigned");
        assert_eq!(profile_sets(&profile, "a"), None);
        let setting = |hdr, preset: Option<&str>| MonitorSettings {
            hdr,
            color_preset: preset.map(str::to_string),
            ..Default::default()
        };
        profile
            .settings
            .insert("a".into(), setting(Some(false), Some("Vivid")));
        profile
            .settings
            .insert("b".into(), setting(Some(true), None));
        profile.settings.insert("c".into(), setting(None, None));
        cfg.monitors.clear();
        assert_eq!(
            profile_lines(&cfg, &profile),
            "a: SDR · Vivid\nb: HDR\nc: SDR"
        );
        assert_eq!(
            profile_sets(&profile, "a"),
            Some("Desktop sets SDR · Vivid".into())
        );
    }

    #[test]
    fn the_rule_test_names_rule_and_profile_and_knows_assigned_apps() {
        let mut cfg = config();
        let (_, exe, title, path) = RULE_EXAMPLES[2];
        let found = rule_test(&cfg, exe, path, title);
        assert!(found.starts_with("Match: rule “Video players”"), "{found}");
        assert_eq!(
            rule_test(&cfg, "notepad.exe", "", ""),
            format!("No rule matches → default profile “{PROFILE_DESKTOP}”")
        );
        assign::assign(&mut cfg, exe, PROFILE_VIVID).unwrap();
        assert_eq!(
            rule_test(&cfg, exe, path, title),
            format!("Match: rule “{exe}” → profile “{PROFILE_VIVID}”")
        );
    }

    #[test]
    fn every_state_of_the_last_app_panel_can_be_reached() {
        let mut cfg = config();
        assert_eq!(last_app_panel(&cfg, None), LastAppPanel::Reading);
        let offline = (Snapshot::default(), false);
        assert_eq!(last_app_panel(&cfg, Some(&offline)), LastAppPanel::NoTray);
        let quiet = (Snapshot::default(), true);
        assert_eq!(last_app_panel(&cfg, Some(&quiet)), LastAppPanel::NoApp);

        let blocked = |exe: &str| {
            let cfg = config();
            match last_app_panel(&cfg, Some(&seen(&cfg, exe, ""))) {
                LastAppPanel::App { blocked, .. } => blocked,
                other => panic!("{other:?}"),
            }
        };
        assert!(blocked("firefox.exe").unwrap().contains("is a browser"));
        assert!(blocked("explorer.exe").unwrap().contains("File Explorer"));
        assert!(blocked("ApplicationFrameHost.exe")
            .unwrap()
            .contains("Store app"));

        let read = seen(&cfg, "vlc.exe", "Movie");
        match last_app_panel(&cfg, Some(&read)) {
            LastAppPanel::App {
                assigned, general, ..
            } => {
                assert_eq!(assigned, None);
                assert_eq!(general.unwrap().0, "Video players");
            }
            other => panic!("{other:?}"),
        }
        assign::assign(&mut cfg, "vlc.exe", PROFILE_VIVID).unwrap();
        match last_app_panel(&cfg, Some(&read)) {
            LastAppPanel::App {
                assigned, general, ..
            } => {
                assert_eq!(assigned.as_deref(), Some(PROFILE_VIVID));
                assert_eq!(general, None);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn without_a_switch_the_second_line_says_so() {
        assert_eq!(
            last_switch_line(None),
            "No profile switch since Colorway started."
        );
    }

    #[test]
    fn the_lab_opens_with_the_preset_of_the_profile_else_natural_else_the_first() {
        let mut cfg = config();
        let mut profile = cfg.profiles[0].clone();
        profile.settings.insert(
            "a".into(),
            MonitorSettings {
                color_preset: Some("Vivid".into()),
                ..Default::default()
            },
        );
        assert_eq!(lab_preset_for(&cfg, Some(&profile), "a").name, "Vivid");
        assert_eq!(
            lab_preset_for(&cfg, Some(&profile), "b").name,
            PRESET_NATURAL
        );
        cfg.color_presets.retain(|p| p.name != PRESET_NATURAL);
        let first = cfg.color_presets[0].name.clone();
        assert_eq!(lab_preset_for(&cfg, None, "a").name, first);
        cfg.color_presets.clear();
        assert_eq!(lab_preset_for(&cfg, None, "a").name, PRESET_NATURAL);
    }

    #[test]
    fn the_sliders_keep_the_units_of_the_configuration() {
        let mut a = ColorAdjust::default();
        let all: Vec<&Control> = BASIC.iter().chain(&ADVANCED).collect();
        let neutral: Vec<String> = all.iter().map(|c| (c.shown)((c.get)(&a))).collect();
        assert_eq!(
            neutral,
            ["0 %", "100 %", "+0", "+0°", "+0", "2.20", "100 %", "0.0 %", "+0"]
        );
        (BASIC[0].set)(&mut a, 40.0);
        (BASIC[2].set)(&mut a, -25.0);
        (ADVANCED[4].set)(&mut a, 2.5);
        assert_eq!(a.gamut, 0.4);
        assert_eq!(a.warmth, -0.25);
        assert_eq!(a.black_lift, 0.025);
        assert_eq!(signed(-0.2), "+0");
    }

    #[test]
    fn the_client_configuration_escapes_the_path() {
        let text = client_config(r"apps\Colorway.exe");
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let server = &value["mcpServers"]["colorway"];
        assert_eq!(server["command"], r"apps\Colorway.exe");
        assert_eq!(server["args"][0], "--mcp");
        assert!(text.contains(r"apps\\Colorway"));
    }
}

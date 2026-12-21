use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use chrono::Local;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::color_math::{ColorAdjust, Primaries};

pub const CURRENT_VERSION: u32 = 5;
pub const PROFILE_DESKTOP: &str = "Desktop";
pub const PROFILE_VIVID: &str = "Game (SDR)";
pub const PROFILE_HDR: &str = "Movies & HDR games (HDR)";

pub const PRESET_NATURAL: &str = "Natural+";
pub const PRESET_VIVID: &str = "Vivid";
pub const PRESET_ACCURATE: &str = "Accurate";
pub const PRESET_NATIVE: &str = "Native";

const RULE_PLAYERS: &str = "Video players";
const RULE_STREAMING: &str = "Streaming (browser and Store apps)";
const RULE_HDR_GAMES: &str = "HDR games";
const RULE_GAMES: &str = "Games";

// Default names of the German releases and what replaced them. Profile and preset names are
// keys in config.json and state.json, so stored ones are renamed on load, once.
const OLD_PROFILE_VIVID: &str = "Spiel (SDR)";
const OLD_PROFILES: [(&str, &str); 2] = [
    (OLD_PROFILE_VIVID, PROFILE_VIVID),
    ("Film/Serie und HDR-Spiel (HDR)", PROFILE_HDR),
];
const OLD_PRESETS: [(&str, &str); 4] = [
    ("Natürlich+", PRESET_NATURAL),
    ("Kräftig", PRESET_VIVID),
    ("Genau", PRESET_ACCURATE),
    ("Nativ", PRESET_NATIVE),
];
const OLD_RULES: [(&str, &str); 4] = [
    ("Videoplayer", RULE_PLAYERS),
    ("Streaming (Browser und Store-Apps)", RULE_STREAMING),
    ("Spiele mit HDR", RULE_HDR_GAMES),
    ("Spiele", RULE_GAMES),
];

/// The English successor of an old default name.
fn successor(table: &[(&str, &'static str)], name: &str) -> Option<&'static str> {
    table
        .iter()
        .find(|(old, _)| *old == name)
        .map(|(_, new)| *new)
}

const MAX_LOG_BYTES: u64 = 1024 * 1024; // 1 MiB log rotation

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum ColorBackend {
    /// Try NVAPI CSC first; automatically fall back to Windows MHC2 ICC profiles on `-104`.
    #[default]
    Auto,
    /// Use undocumented NVAPI CSC only.
    Nvapi,
    /// Use Windows WCS/DWM hardware color profiles (`MHC2` ICC tag) exclusively.
    Mhc2,
}

impl ColorBackend {
    pub fn is_auto(&self) -> bool {
        matches!(self, Self::Auto)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (NVAPI → MHC2)",
            Self::Nvapi => "NVAPI CSC",
            Self::Mhc2 => "Windows MHC2",
        }
    }
}

/// Active Colorway-managed MHC2 ICC profile state recorded per monitor key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Mhc2State {
    pub profile_file: String,
    pub adjust: ColorAdjust,
    pub preset_name: String,
    pub primaries: Primaries,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AppConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_true")]
    pub dither: bool,
    #[serde(default, skip_serializing_if = "ColorBackend::is_auto")]
    pub color_backend: ColorBackend,
    #[serde(default = "default_check_interval")]
    pub check_interval_seconds: u32,
    #[serde(default)]
    pub monitors: Vec<MonitorDef>,
    #[serde(default)]
    pub profiles: Vec<ProfileDef>,
    #[serde(default)]
    pub color_presets: Vec<ColorPreset>,
    #[serde(default)]
    pub auto: AutoConfig,
    #[serde(default)]
    pub jellyfin: JellyfinConfig,
    /// The German default names have been renamed, or there never were any. Whatever a
    /// name is from then on, the user chose it.
    #[serde(default)]
    pub english_names: bool,
}

fn default_version() -> u32 {
    CURRENT_VERSION
}
fn default_true() -> bool {
    true
}
fn default_check_interval() -> u32 {
    120
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MonitorDef {
    pub key: String,
    pub name: String,
    #[serde(rename = "Match")]
    pub match_str: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primaries: Option<Primaries>,
    #[serde(default)]
    pub six_axis: bool,
    #[serde(default)]
    pub mode_signatures: Vec<ModeSignature>,
    /// Delay between consecutive DDC/CI commands (ms). Default 50 ms protects sensitive scalers.
    #[serde(default = "default_ddc_delay_ms")]
    pub ddc_delay_ms: u32,
    /// Optional brightness range limits (0..=100).
    #[serde(default)]
    pub brightness_min: i32,
    #[serde(default = "default_brightness_max")]
    pub brightness_max: i32,
    /// Opt-in gate for DDC/CI Input Source switching (VCP 0x60). Default false.
    #[serde(default)]
    pub allow_input_switch: bool,
}

fn default_ddc_delay_ms() -> u32 {
    50
}
fn default_brightness_max() -> i32 {
    100
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ModeSignature {
    pub name: String,
    #[serde(default)]
    pub codes: BTreeMap<String, u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ColorPreset {
    pub name: String,
    #[serde(default)]
    pub adjust: ColorAdjust,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub six_axis: Option<[i32; 6]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brightness_percent: Option<i32>,
}

impl ColorPreset {
    pub const fn neutral6() -> [i32; 6] {
        [127, 127, 127, 127, 127, 127]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ProfileDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    #[serde(default)]
    pub settings: BTreeMap<String, MonitorSettings>,
}

impl ProfileDef {
    pub fn uses_hdr(&self) -> bool {
        self.settings.values().any(|s| s.hdr == Some(true))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MonitorSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wcg: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdr_icc_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ddc: Option<BTreeMap<String, u32>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AutoConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_profile: Option<String>,
    #[serde(default = "default_switch_delay")]
    pub switch_delay_seconds: u32,
    #[serde(default = "default_return_delay")]
    pub return_delay_seconds: u32,
    #[serde(default)]
    pub rules: Vec<AutoRule>,
}

fn default_switch_delay() -> u32 {
    3
}
fn default_return_delay() -> u32 {
    20
}

impl Default for AutoConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            monitor: None,
            default_profile: Some(PROFILE_DESKTOP.to_string()),
            switch_delay_seconds: 3,
            return_delay_seconds: 20,
            rules: default_rules(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AutoRule {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub processes: Vec<String>,
    #[serde(default)]
    pub title_contains: Vec<String>,
    #[serde(default)]
    pub path_contains: Vec<String>,
    #[serde(default)]
    pub exclude_processes: Vec<String>,
    /// Created by assigning an app: `Processes` holds just that file name.
    #[serde(default)]
    pub assigned: bool,
    /// "Keep while running": no return to the default profile while the matched window is
    /// open and not minimized.
    #[serde(default)]
    pub hold: bool,
}

impl AutoConfig {
    /// The rule that counts for a window. Assigned apps go before the general rules,
    /// wherever they stand in the file.
    pub fn rule_for(&self, exe: &str, path: &str, title: &str) -> Option<&AutoRule> {
        let find = |assigned: bool| {
            self.rules
                .iter()
                .find(|r| r.assigned == assigned && r.matches(exe, path, title))
        };
        find(true).or_else(|| find(false))
    }
}

impl AutoRule {
    pub fn matches(&self, exe: &str, path: &str, title: &str) -> bool {
        let procs: Vec<&str> = self
            .processes
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        let titles: Vec<String> = self
            .title_contains
            .iter()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let paths: Vec<String> = self
            .path_contains
            .iter()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if procs.is_empty() && titles.is_empty() && paths.is_empty() {
            return false;
        }
        if !exe.is_empty()
            && self
                .exclude_processes
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .any(|x| x.eq_ignore_ascii_case(exe))
        {
            return false;
        }
        if !procs.is_empty() && !procs.iter().any(|x| x.eq_ignore_ascii_case(exe)) {
            return false;
        }
        if !titles.is_empty() {
            let t_low = title.to_lowercase();
            if !titles.iter().any(|x| t_low.contains(x.as_str())) {
                return false;
            }
        }
        if !paths.is_empty() {
            let p_low = path.to_lowercase();
            if !paths.iter().any(|x| p_low.contains(x.as_str())) {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct JellyfinConfig {
    #[serde(default = "default_jellyfin_url")]
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_protected: Option<String>,
    #[serde(default = "default_jellyfin_clients")]
    pub clients: Vec<String>,
    #[serde(default = "default_hdr_profile")]
    pub hdr_profile: String,
    #[serde(default = "default_sdr_profile")]
    pub sdr_profile: String,
}

fn default_jellyfin_url() -> String {
    "http://127.0.0.1:8096".to_string()
}
fn default_jellyfin_clients() -> Vec<String> {
    vec![
        "brave.exe".into(),
        "chrome.exe".into(),
        "msedge.exe".into(),
        "firefox.exe".into(),
        "JellyfinMediaPlayer.exe".into(),
    ]
}
fn default_hdr_profile() -> String {
    PROFILE_HDR.to_string()
}
fn default_sdr_profile() -> String {
    PROFILE_DESKTOP.to_string()
}

impl Default for JellyfinConfig {
    fn default() -> Self {
        Self {
            url: default_jellyfin_url(),
            api_key_protected: None,
            clients: default_jellyfin_clients(),
            hdr_profile: default_hdr_profile(),
            sdr_profile: default_sdr_profile(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AppState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_driver_version: Option<String>,
    #[serde(default)]
    pub auto_disabled: bool,
    /// Set once the user switched the automatic on; it then wins over `Auto.Enabled`.
    #[serde(default)]
    pub auto_forced_on: bool,
    /// GPU colour this program loaded last, by monitor key. Daemon, dashboard and command
    /// line all load colours, and the matrix read from the driver says nothing of a ramp.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gpu_color: BTreeMap<String, ColorAdjust>,
    /// Active Colorway-managed MHC2 ICC profile state per monitor key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mhc2_color: BTreeMap<String, Mhc2State>,
    /// Remembered DDC brightness (%) for SDR profiles per monitor key (restored on HDR exit).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub last_brightness_sdr: BTreeMap<String, i32>,
}

impl AppState {
    /// Whether the automatic runs. `Auto.Enabled` only counts until the switch was used.
    pub fn auto_enabled(&self, cfg: &AppConfig) -> bool {
        !self.auto_disabled && (self.auto_forced_on || cfg.auto.enabled)
    }

    /// The switch in dashboard, tray menu and hotkey.
    pub fn set_auto_enabled(&mut self, on: bool) {
        self.auto_disabled = !on;
        self.auto_forced_on = on;
    }
}

pub fn default_presets() -> Vec<ColorPreset> {
    vec![
        ColorPreset {
            name: PRESET_NATURAL.into(),
            adjust: ColorAdjust {
                gamut: 0.4,
                saturation: 1.1,
                ..Default::default()
            },
            six_axis: Some(ColorPreset::neutral6()),
            brightness_percent: None,
        },
        ColorPreset {
            name: PRESET_VIVID.into(),
            adjust: ColorAdjust {
                gamut: 0.7,
                saturation: 1.05,
                ..Default::default()
            },
            six_axis: Some(ColorPreset::neutral6()),
            brightness_percent: None,
        },
        ColorPreset {
            name: PRESET_ACCURATE.into(),
            adjust: ColorAdjust {
                gamut: 0.0,
                ..Default::default()
            },
            six_axis: Some(ColorPreset::neutral6()),
            brightness_percent: None,
        },
        ColorPreset {
            name: PRESET_NATIVE.into(),
            adjust: ColorAdjust {
                gamut: 1.0,
                ..Default::default()
            },
            six_axis: Some(ColorPreset::neutral6()),
            brightness_percent: None,
        },
    ]
}

pub fn default_rules() -> Vec<AutoRule> {
    vec![
        AutoRule {
            name: RULE_PLAYERS.into(),
            profile: PROFILE_HDR.into(),
            processes: vec![
                "vlc.exe",
                "mpc-hc64.exe",
                "mpc-hc.exe",
                "mpc-be64.exe",
                "PotPlayerMini64.exe",
                "mpv.exe",
                "Plex.exe",
                "Kodi.exe",
                "Video.UI.exe",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            ..Default::default()
        },
        AutoRule {
            name: RULE_STREAMING.into(),
            profile: PROFILE_HDR.into(),
            processes: vec![
                "brave.exe",
                "chrome.exe",
                "msedge.exe",
                "firefox.exe",
                "ApplicationFrameHost.exe",
                "DisneyPlus.exe",
                "Netflix.exe",
                "PrimeVideo.exe",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            title_contains: vec![
                "Disney+",
                "Netflix",
                "Prime Video",
                "Apple TV",
                "Crunchyroll",
                "Paramount+",
                "WOW TV",
                "Joyn",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            ..Default::default()
        },
        AutoRule {
            name: RULE_HDR_GAMES.into(),
            profile: PROFILE_HDR.into(),
            ..Default::default()
        },
        AutoRule {
            name: RULE_GAMES.into(),
            profile: PROFILE_VIVID.into(),
            path_contains: vec![
                r"\steamapps\common\",
                r"\Riot Games\",
                r"\Epic Games\",
                r"\World of Warcraft\",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            exclude_processes: vec![
                "wallpaper32.exe",
                "wallpaper64.exe",
                "steamwebhelper.exe",
                "steam.exe",
                "RiotClientServices.exe",
                "RiotClientUx.exe",
                "RiotClientUxRender.exe",
                "EpicGamesLauncher.exe",
                "EpicWebHelper.exe",
                "Battle.net.exe",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            ..Default::default()
        },
    ]
}

impl AppConfig {
    /// Creates a generic default configuration using discovered monitors (no hardcoded private paths).
    pub fn default_with_monitors(discovered: Vec<MonitorDef>) -> Self {
        let hdr_supported: Vec<bool> = (0..discovered.len()).map(|idx| idx == 0).collect();
        Self::default_with_monitors_caps(discovered, &hdr_supported)
    }

    /// Creates a default configuration enabling `Hdr: true` in the HDR profile only for
    /// the first monitor that actually reports `hdr_supported == true`.
    pub fn default_with_monitors_caps(discovered: Vec<MonitorDef>, hdr_supported: &[bool]) -> Self {
        let primary_key = discovered.first().map(|m| m.key.clone());
        let hdr_primary = discovered
            .iter()
            .enumerate()
            .position(|(idx, _)| hdr_supported.get(idx).copied().unwrap_or(false));

        let mut desktop_settings = BTreeMap::new();
        let mut vivid_settings = BTreeMap::new();
        let mut hdr_settings = BTreeMap::new();

        for (idx, m) in discovered.iter().enumerate() {
            desktop_settings.insert(
                m.key.clone(),
                MonitorSettings {
                    hdr: Some(false),
                    wcg: Some(false),
                    sdr_icc_profile: Some("sRGB Color Space Profile.icm".into()),
                    color_preset: Some(PRESET_NATURAL.into()),
                    ddc: None,
                },
            );
            vivid_settings.insert(
                m.key.clone(),
                MonitorSettings {
                    hdr: Some(false),
                    wcg: Some(false),
                    sdr_icc_profile: Some("sRGB Color Space Profile.icm".into()),
                    color_preset: Some(if idx == 0 {
                        PRESET_VIVID.into()
                    } else {
                        PRESET_NATURAL.into()
                    }),
                    ddc: None,
                },
            );
            hdr_settings.insert(
                m.key.clone(),
                if Some(idx) == hdr_primary {
                    MonitorSettings {
                        hdr: Some(true),
                        ..Default::default()
                    }
                } else {
                    MonitorSettings {
                        hdr: Some(false),
                        wcg: Some(false),
                        color_preset: Some(PRESET_NATURAL.into()),
                        ..Default::default()
                    }
                },
            );
        }

        Self {
            version: CURRENT_VERSION,
            dither: true,
            color_backend: ColorBackend::Auto,
            check_interval_seconds: 120,
            monitors: discovered,
            profiles: vec![
                ProfileDef {
                    name: PROFILE_DESKTOP.into(),
                    hotkey: Some("Ctrl+Alt+F1".into()),
                    settings: desktop_settings,
                },
                ProfileDef {
                    name: PROFILE_VIVID.into(),
                    hotkey: Some("Ctrl+Alt+F3".into()),
                    settings: vivid_settings,
                },
                ProfileDef {
                    name: PROFILE_HDR.into(),
                    hotkey: Some("Ctrl+Alt+F2".into()),
                    settings: hdr_settings,
                },
            ],
            color_presets: default_presets(),
            auto: AutoConfig {
                enabled: true,
                monitor: primary_key,
                default_profile: Some(PROFILE_DESKTOP.into()),
                switch_delay_seconds: 3,
                return_delay_seconds: 20,
                rules: default_rules(),
            },
            jellyfin: JellyfinConfig::default(),
            english_names: true,
        }
    }

    /// Old default names still work, for shortcuts and scripts that pass them.
    pub fn find_preset(&self, name: &str) -> Option<&ColorPreset> {
        let find = |name: &str| {
            self.color_presets
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(name))
        };
        find(name).or_else(|| find(successor(&OLD_PRESETS, name)?))
    }

    /// Old default names still work, for shortcuts and scripts that pass them.
    pub fn find_profile(&self, name: &str) -> Option<&ProfileDef> {
        let find = |name: &str| self.profiles.iter().find(|p| p.name == name);
        find(name).or_else(|| find(successor(&OLD_PROFILES, name)?))
    }

    /// The name of the profile a reference means, or the reference itself if there is no
    /// such profile. For showing it; to act on it, use `find_profile`.
    pub fn profile_name(&self, reference: &str) -> String {
        self.find_profile(reference)
            .map_or_else(|| reference.to_string(), |p| p.name.clone())
    }

    /// Renames the German default names and everything that refers to them. A name that was
    /// changed by the user, or whose English successor is already taken, stays. Returns
    /// whether anything changed.
    fn rename_german_defaults(&mut self) -> bool {
        let mut changed = false;
        for (old, new) in OLD_PROFILES {
            if self.profiles.iter().any(|p| p.name == new) {
                continue;
            }
            let Some(profile) = self.profiles.iter_mut().find(|p| p.name == old) else {
                continue;
            };
            profile.name = new.into();
            let references = [
                self.auto.default_profile.as_mut(),
                Some(&mut self.jellyfin.hdr_profile),
                Some(&mut self.jellyfin.sdr_profile),
            ];
            let rules = self.auto.rules.iter_mut().map(|r| &mut r.profile);
            for name in references.into_iter().flatten().chain(rules) {
                if name == old {
                    *name = new.into();
                }
            }
            changed = true;
        }
        for (old, new) in OLD_PRESETS {
            if self
                .color_presets
                .iter()
                .any(|p| p.name.eq_ignore_ascii_case(new))
            {
                continue;
            }
            match self.color_presets.iter().position(|p| p.name == old) {
                Some(i) => {
                    self.color_presets[i].name = new.into();
                    changed = true;
                }
                // An empty list is filled with the defaults, which carry the new names.
                None if self.color_presets.is_empty() => {}
                None => continue,
            }
            let settings = self
                .profiles
                .iter_mut()
                .flat_map(|p| p.settings.values_mut());
            for name in settings.filter_map(|s| s.color_preset.as_mut()) {
                if name.eq_ignore_ascii_case(old) {
                    *name = new.into();
                    changed = true;
                }
            }
        }
        for (old, new) in OLD_RULES {
            if self.auto.rules.iter().any(|r| r.name == new) {
                continue;
            }
            if let Some(rule) = self.auto.rules.iter_mut().find(|r| r.name == old) {
                rule.name = new.into();
                changed = true;
            }
        }
        changed
    }
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub dir: PathBuf,
}

impl AppPaths {
    pub fn from_override(override_dir: Option<&Path>) -> Self {
        let dir = if let Some(d) = override_dir {
            d.to_path_buf()
        } else {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|x| x.to_path_buf()))
                .unwrap_or_else(|| PathBuf::from("."))
        };
        Self { dir }
    }

    pub fn config(&self) -> PathBuf {
        self.dir.join("config.json")
    }
    pub fn state(&self) -> PathBuf {
        self.dir.join("state.json")
    }
    pub fn log(&self) -> PathBuf {
        self.dir.join("log.txt")
    }
    pub fn learn_log(&self) -> PathBuf {
        let new = self.dir.join("learn-scans.txt");
        let old = self.dir.join("lern-scans.txt");
        if !new.exists() && old.exists() {
            old
        } else {
            new
        }
    }

    /// Reads config.json, creating or migrating it if needed. `Err` means that an existing
    /// file could not be used: it stays as it is, and the message says why.
    #[cfg(test)]
    pub fn load_config(&self, discovered_monitors: Vec<MonitorDef>) -> Result<AppConfig, String> {
        let hdr: Vec<bool> = (0..discovered_monitors.len()).map(|i| i == 0).collect();
        self.load_config_with_caps(discovered_monitors, &hdr)
    }

    /// Strictly read-only config load for `--probe`: never creates files, backups, locks,
    /// migrations, or state updates on disk.
    pub fn read_config_for_probe(
        &self,
        discovered_monitors: Vec<MonitorDef>,
        hdr_supported: &[bool],
    ) -> Result<AppConfig, String> {
        let bytes = match read_bounded(&self.config(), MAX_CONFIG_BYTES) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(AppConfig::default_with_monitors_caps(
                    discovered_monitors,
                    hdr_supported,
                ));
            }
            Err(e) => {
                return Err(format!(
                    "config.json cannot be read and stays unchanged: {e}"
                ));
            }
        };
        let mut cfg: AppConfig = parse_json(&bytes).map_err(|e| {
            format!("config.json is invalid and was left untouched by --probe. {e}")
        })?;
        if cfg.version < CURRENT_VERSION {
            if cfg.version == 4 {
                migrate_v4(&mut cfg);
            } else {
                return Err(format!(
                    "config.json uses legacy version {} and was left untouched by --probe.",
                    cfg.version
                ));
            }
        }
        if !cfg.english_names {
            cfg.rename_german_defaults();
            cfg.english_names = true;
        }
        if cfg.color_presets.is_empty() {
            cfg.color_presets = default_presets();
        }
        Ok(cfg)
    }

    pub fn load_config_with_caps(
        &self,
        discovered_monitors: Vec<MonitorDef>,
        hdr_supported: &[bool],
    ) -> Result<AppConfig, String> {
        let bytes = match read_bounded(&self.config(), MAX_CONFIG_BYTES) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let def = AppConfig::default_with_monitors_caps(discovered_monitors, hdr_supported);
                return with_file_lock(&self.config(), || {
                    match read_bounded(&self.config(), MAX_CONFIG_BYTES) {
                        Ok(existing) => parse_json::<AppConfig>(&existing),
                        Err(err) if err.kind() == ErrorKind::NotFound => {
                            self.save_config(&def)?;
                            Ok(def.clone())
                        }
                        Err(err) => Err(format!(
                            "config.json cannot be read and stays unchanged: {err}"
                        )),
                    }
                });
            }
            Err(e) => {
                return Err(format!(
                    "config.json cannot be read and stays unchanged: {e}"
                ))
            }
        };
        let cfg: AppConfig = match parse_json(&bytes) {
            Ok(cfg) => cfg,
            Err(e) => {
                let copy = match self.backup("config.broken", &bytes) {
                    Ok(name) => format!("copy: {name}"),
                    Err(why) => why,
                };
                return Err(format!(
                    "config.json is invalid and stays unchanged ({copy}). \
                     Repair or delete it. {e}"
                ));
            }
        };
        let mut cfg = if cfg.version >= CURRENT_VERSION {
            self.in_english(cfg)
        } else {
            // Backup older config version before migrating
            self.backup(&format!("config.v{}", cfg.version), &bytes)
                .map_err(|why| format!("config.json stays unchanged. {why}"))?;
            let mut migrated = if cfg.version == 4 {
                let mut cfg = cfg;
                migrate_v4(&mut cfg);
                cfg
            } else {
                AppConfig::default_with_monitors_caps(discovered_monitors, hdr_supported)
            };
            match with_file_lock(&self.config(), || {
                // Re-read inside lock so a concurrent migration or save is never clobbered.
                if let Ok(now_bytes) = read_bounded(&self.config(), MAX_CONFIG_BYTES) {
                    if let Ok(now_cfg) = parse_json::<AppConfig>(&now_bytes) {
                        if now_cfg.version >= CURRENT_VERSION {
                            return Ok(now_cfg);
                        }
                    }
                }
                self.save_config(&migrated)?;
                Ok(migrated.clone())
            }) {
                Ok(actual) => migrated = actual,
                Err(e) => log_msg(&format!("config.json migration was not saved: {e}")),
            }
            migrated
        };
        if cfg.color_presets.is_empty() {
            cfg.color_presets = default_presets();
        }
        self.rename_active_profile(&cfg);
        Ok(cfg)
    }

    /// Renames the German default names of a config that was never renamed, and marks it.
    /// If the file cannot be replaced, the new names still hold in this process, so that
    /// they match state.json.
    fn in_english(&self, mut cfg: AppConfig) -> AppConfig {
        if cfg.english_names {
            return cfg;
        }
        cfg.rename_german_defaults();
        cfg.english_names = true;
        match with_file_lock(&self.config(), || {
            if let Ok(now_bytes) = read_bounded(&self.config(), MAX_CONFIG_BYTES) {
                if let Ok(mut now_cfg) = parse_json::<AppConfig>(&now_bytes) {
                    if now_cfg.english_names {
                        return Ok(now_cfg);
                    }
                    now_cfg.rename_german_defaults();
                    now_cfg.english_names = true;
                    self.save_config(&now_cfg)?;
                    return Ok(now_cfg);
                }
            }
            self.save_config(&cfg)?;
            Ok(cfg.clone())
        }) {
            Ok(saved) => saved,
            Err(e) => {
                log_msg(&format!("config.json was not updated: {e}"));
                cfg
            }
        }
    }

    /// Lets state.json follow a renamed profile. Only a readable state file is touched, so
    /// a locked one is renamed on a later load.
    fn rename_active_profile(&self, cfg: &AppConfig) {
        let renamed = |st: &AppState| {
            let current = st.active_profile.as_deref()?;
            let profile = cfg
                .find_profile(current)
                .or_else(|| cfg.find_profile(&rename_v4_profile(current)))?;
            (profile.name != current).then(|| profile.name.clone())
        };
        let Some(mut st) = self.read_state().filter(|st| renamed(st).is_some()) else {
            return;
        };
        if let Err(e) = self.update_state(&mut st, |s| {
            if let Some(new) = renamed(s) {
                s.active_profile = Some(new);
            }
        }) {
            log_msg(&format!("state.json keeps the old profile name: {e}"));
        }
    }

    /// config.json as it is now, as the base of a change. `Ok(None)` if there is no file.
    /// `Err` means that there is one that cannot be used as it is, so nothing may be
    /// written over it; `load_config` is the one that migrates and copies.
    pub fn current_config(&self) -> Result<Option<AppConfig>, String> {
        let bytes = match retry(|| read_bounded(&self.config(), MAX_CONFIG_BYTES)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(format!(
                    "config.json cannot be read and stays unchanged: {e}"
                ))
            }
        };
        let mut cfg: AppConfig = parse_json(&bytes).map_err(|e| {
            format!("config.json is invalid and stays unchanged. Repair or delete it. {e}")
        })?;
        if cfg.version < CURRENT_VERSION {
            return Err(
                "config.json has an older format and stays unchanged. Restart Colorway.".into(),
            );
        }
        // The file may still be German, if it could not be replaced on load.
        if !cfg.english_names {
            cfg.rename_german_defaults();
            cfg.english_names = true;
        }
        if cfg.color_presets.is_empty() {
            cfg.color_presets = default_presets();
        }
        Ok(Some(cfg))
    }

    pub fn save_config(&self, cfg: &AppConfig) -> Result<(), String> {
        let json =
            serde_json::to_string_pretty(cfg).map_err(|e| format!("JSON serialize error: {e}"))?;
        if let Some((mut old, bytes)) =
            self.keep_unusable::<AppConfig>(&self.config(), "config.broken")?
        {
            // Whoever first writes over the German names keeps a copy of them.
            let german = old.version >= CURRENT_VERSION && !old.english_names;
            if german && old.rename_german_defaults() {
                let copy = self.backup("config.german-names", &bytes)?;
                log_msg(&format!("config.json with the German names kept as {copy}"));
            }
        }
        atomic_write(&self.config(), json.as_bytes())
    }

    /// Call before overwriting `path`: a file that cannot be read stays, and one that
    /// cannot be parsed is copied first. Returns what a usable file holds.
    fn keep_unusable<T: DeserializeOwned>(
        &self,
        path: &Path,
        stem: &str,
    ) -> Result<Option<(T, Vec<u8>)>, String> {
        match read_bounded(path, MAX_CONFIG_BYTES) {
            Ok(old) => match parse_json::<T>(&old) {
                Ok(parsed) => Ok(Some((parsed, old))),
                Err(e) => {
                    let name = self.backup(stem, &old)?;
                    log_msg(&format!("Invalid file backed up as {name}: {e}"));
                    Ok(None)
                }
            },
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{path:?} cannot be read, not overwritten: {e}")),
        }
    }

    /// Saves `bytes` as `<stem>.json`, else `<stem>-2.json` and so on, and returns the name.
    /// Never overwrites; a file that already holds exactly these bytes counts as the copy.
    fn backup(&self, stem: &str, bytes: &[u8]) -> Result<String, String> {
        for n in 1..1000 {
            let name = match n {
                1 => format!("{stem}.json"),
                _ => format!("{stem}-{n}.json"),
            };
            let path = self.dir.join(&name);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    if let Err(e) = f.write_all(bytes) {
                        drop(f);
                        let _ = fs::remove_file(&path);
                        return Err(format!("Backup {name} failed: {e}"));
                    }
                    return Ok(name);
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    if fs::metadata(&path).is_ok_and(|m| m.len() == bytes.len() as u64)
                        && read_bounded(&path, MAX_CONFIG_BYTES).is_ok_and(|old| old == bytes)
                    {
                        return Ok(name);
                    }
                }
                Err(e) => return Err(format!("Backup {name} failed: {e}")),
            }
        }
        Err(format!("Backup {stem} failed: no free name"))
    }

    pub fn load_state(&self) -> AppState {
        self.read_state().unwrap_or_default()
    }

    pub fn read_state(&self) -> Option<AppState> {
        parse_json(&read_bounded(&self.state(), MAX_CONFIG_BYTES).ok()?).ok()
    }

    /// Daemon and dashboard share state.json: apply `change` to the file's current content,
    /// so that neither writes back a stale copy of what the other one changed.
    pub fn update_state(
        &self,
        st: &mut AppState,
        change: impl FnOnce(&mut AppState),
    ) -> Result<(), String> {
        let state_path = self.state();
        with_file_lock(&state_path, || {
            let read = retry(|| read_bounded(&state_path, MAX_CONFIG_BYTES));
            if let Some(current) = read.as_ref().ok().and_then(|b| parse_json(b).ok()) {
                *st = current;
            }
            change(st);
            match read {
                // What this process remembers may be older than the file: leave the file alone.
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    Err(format!("read {:?}: {e}", self.state()))
                }
                _ => self.save_state(st),
            }
        })
    }

    pub fn save_state(&self, st: &AppState) -> Result<(), String> {
        let json =
            serde_json::to_string_pretty(st).map_err(|e| format!("JSON serialize error: {e}"))?;
        self.keep_unusable::<AppState>(&self.state(), "state.broken")?;
        atomic_write(&self.state(), json.as_bytes())
    }
}

fn parse_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())
}

/// Version 4 names, mapped to the German names of version 5.
fn rename_v4_profile(name: &str) -> String {
    match name {
        "Desktop (genau, sRGB)" => PROFILE_DESKTOP.to_string(),
        "Spiel (lebendig, SDR)" => OLD_PROFILE_VIVID.to_string(),
        other => other.to_string(),
    }
}

fn migrate_v4(cfg: &mut AppConfig) {
    if cfg.color_presets.is_empty() {
        cfg.color_presets = default_presets();
    }
    for p in &mut cfg.profiles {
        p.name = rename_v4_profile(&p.name);
        for s in p.settings.values_mut() {
            if s.hdr != Some(true) && s.color_preset.is_none() {
                s.color_preset = Some(if p.name == OLD_PROFILE_VIVID {
                    PRESET_VIVID.into()
                } else {
                    PRESET_NATURAL.into()
                });
            }
        }
    }
    if let Some(ref mut dp) = cfg.auto.default_profile {
        *dp = rename_v4_profile(dp);
    }
    for r in &mut cfg.auto.rules {
        r.profile = rename_v4_profile(&r.profile);
    }
    cfg.jellyfin.hdr_profile = rename_v4_profile(&cfg.jellyfin.hdr_profile);
    cfg.jellyfin.sdr_profile = rename_v4_profile(&cfg.jellyfin.sdr_profile);
    cfg.rename_german_defaults();
    cfg.english_names = true;
    cfg.version = CURRENT_VERSION;
}

/// Another process that replaces or scans a file blocks it for a moment: try for 200 ms.
fn retry<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for _ in 0..10 {
        match op() {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                std::thread::sleep(Duration::from_millis(20));
            }
            done => return done,
        }
    }
    op()
}

/// Acquires an exclusive advisory lock file for cross-process read-modify-write safety.
/// Uses bounded retries with `LOCKFILE_FAIL_IMMEDIATELY` and fails closed if the lock cannot
/// be obtained so callers never run read-modify-write unlocked.
pub fn with_file_lock<T>(path: &Path, op: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        LockFileEx, UnlockFileEx, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows::Win32::System::IO::OVERLAPPED;

    let lock_path = path.with_extension("lock");
    if let Some(parent) = lock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(&lock_path)
        .map_err(|e| format!("open lock {lock_path:?}: {e}"))?;
    {
        use std::os::windows::fs::MetadataExt;
        let meta = file
            .metadata()
            .map_err(|e| format!("stat lock {lock_path:?}: {e}"))?;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return Err(format!("refusing symlink lock file {lock_path:?}"));
        }
    }
    let handle = HANDLE(file.as_raw_handle());
    let mut acquired = false;
    let mut last_err = String::new();
    for _ in 0..50 {
        let mut ov = OVERLAPPED::default();
        match unsafe {
            LockFileEx(
                handle,
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut ov,
            )
        } {
            Ok(()) => {
                acquired = true;
                break;
            }
            Err(e) => {
                last_err = e.to_string();
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    if !acquired {
        return Err(format!("lock busy {lock_path:?}: {last_err}"));
    }
    let res = op();
    let mut ov2 = OVERLAPPED::default();
    let _ = unsafe { UnlockFileEx(handle, 0, 1, 0, &mut ov2) };
    res
}

const MAX_CONFIG_BYTES: usize = 4 * 1024 * 1024;

pub fn read_bounded(path: &Path, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let f = fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len > max_bytes as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("file exceeds {max_bytes} byte limit"),
        ));
    }
    let mut buf = Vec::with_capacity(len as usize);
    f.take(max_bytes as u64 + 1).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("file exceeds {max_bytes} byte limit"),
        ));
    }
    Ok(buf)
}

/// Replaces `path` as a whole using an unpredictable `create_new` temp file (anti-symlink/race).
/// On failure the old file stays.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static SEQUENCE: AtomicU32 = AtomicU32::new(0);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let (mut tmp, mut file) = (PathBuf::new(), None);
    let mut last_err = String::new();
    for _ in 0..8 {
        let n = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let salt = (ts as u64)
            ^ ((std::process::id() as u64) << 32)
            ^ (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let candidate = path.with_extension(format!("{salt:016x}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => {
                tmp = candidate;
                file = Some(f);
                break;
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                last_err = e.to_string();
            }
            Err(e) => return Err(format!("create {candidate:?}: {e}")),
        }
    }
    let Some(mut f) = file else {
        return Err(format!("could not create temp file: {last_err}"));
    };
    let write_res = (|| -> std::io::Result<()> {
        f.write_all(bytes)?;
        f.sync_all()
    })();
    drop(f);
    let result = write_res
        .map_err(|e| format!("write {tmp:?}: {e}"))
        .and_then(|()| {
            retry(|| fs::rename(&tmp, path)).map_err(|e| format!("replace {path:?}: {e}"))
        });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

static LOG_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

pub fn init_log(paths: &AppPaths) {
    let _ = LOG_PATH.set(paths.log());
}

pub fn log_msg(msg: &str) {
    let lock = LOG_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().ok();
    let Some(path) = LOG_PATH.get() else { return };
    if let Ok(meta) = fs::metadata(path) {
        if meta.len() >= MAX_LOG_BYTES {
            let old = path.with_file_name("log.old.txt");
            let _ = fs::remove_file(&old);
            let _ = fs::rename(path, old);
        }
    }
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
    let safe = crate::winutil::escape_control_chars(msg);
    let line = format!("{ts}  {safe}\r\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

fn is_control_or_bidi(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}'
        )
}

/// Adds an unconfigured display from a capability probe into `cfg` with a unique key
/// and safe defaults (`AllowInputSwitch: false`, `Hdr: true` only when supported and no
/// other monitor in that HDR profile already enables HDR).
pub fn adopt_monitor_from_probe(
    cfg: &mut AppConfig,
    probe: &crate::display::DisplayProbe,
) -> Result<String, String> {
    let match_id = probe.match_id.trim();
    if match_id.is_empty() {
        return Err("Display has no stable EDID match identifier to store in config.json.".into());
    }
    if match_id.chars().count() < 3
        || match_id.starts_with(r"\\")
        || match_id
            .chars()
            .any(|c| is_control_or_bidi(c) || c.is_whitespace())
    {
        return Err(
            "Display match identifier is not a stable EDID ID and cannot be saved to config.json."
                .into(),
        );
    }
    let cand_low = match_id.to_ascii_lowercase();
    if cfg.monitors.iter().any(|m| {
        let existing_low = m.match_str.trim().to_ascii_lowercase();
        !existing_low.is_empty()
            && (existing_low.contains(&cand_low) || cand_low.contains(&existing_low))
    }) {
        return Err("Display is already configured (or overlaps an existing match ID).".into());
    }
    let key = crate::display::unique_monitor_key(&probe.suggested_key, &cfg.monitors);
    let clean_name: String = probe
        .name
        .chars()
        .filter(|&c| !is_control_or_bidi(c))
        .collect::<String>()
        .trim()
        .to_string();
    let name = if clean_name.is_empty() {
        key.clone()
    } else {
        clean_name
    };
    cfg.monitors.push(MonitorDef {
        key: key.clone(),
        name,
        match_str: match_id.to_string(),
        primaries: Some(probe.suggested_primaries),
        six_axis: probe.suggested_six_axis,
        mode_signatures: Vec::new(),
        ddc_delay_ms: 50,
        brightness_min: 0,
        brightness_max: 100,
        allow_input_switch: false,
    });
    for p in &mut cfg.profiles {
        let entry = if p.uses_hdr() {
            let any_hdr_enabled = p.settings.values().any(|s| s.hdr == Some(true));
            if probe.hdr_supported && !any_hdr_enabled {
                MonitorSettings {
                    hdr: Some(true),
                    ..Default::default()
                }
            } else {
                MonitorSettings {
                    hdr: Some(false),
                    wcg: Some(false),
                    color_preset: Some(PRESET_NATURAL.into()),
                    ..Default::default()
                }
            }
        } else {
            MonitorSettings {
                hdr: Some(false),
                wcg: Some(false),
                sdr_icc_profile: Some("sRGB Color Space Profile.icm".into()),
                color_preset: Some(PRESET_NATURAL.into()),
                ddc: None,
            }
        };
        p.settings.entry(key.clone()).or_insert(entry);
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_rule_elements_do_not_match_everything() {
        let r = AutoRule {
            name: "empty".into(),
            profile: PROFILE_DESKTOP.into(),
            processes: vec!["".into()],
            title_contains: vec!["   ".into()],
            path_contains: vec!["".into()],
            ..Default::default()
        };
        assert!(!r.matches("", "C:\\Windows\\System32\\foo.exe", "Anything"));
        assert!(!r.matches("app.exe", "C:\\app.exe", "Window"));
    }

    #[test]
    fn parses_legacy_v5_json_ignoring_deprecated_fields() {
        let sample = r#"{
            "Version": 5,
            "NovideoPath": "C:\\example\\novideo_srgb.exe",
            "UseNovideo": false,
            "Dither": true,
            "CheckIntervalSeconds": 120,
            "Monitors": [
                { "Key": "m1", "Name": "TestMon", "Match": "TST1234", "SixAxis": true }
            ],
            "Profiles": [
                {
                    "Name": "Desktop",
                    "Hotkey": "Ctrl+Alt+F1",
                    "Settings": {
                        "m1": { "Hdr": false, "Wcg": false, "NovideoClamp": true, "ColorPreset": "Genau", "Ddc": { "0x10": 140 } }
                    }
                }
            ],
            "ColorPresets": [
                {
                    "Name": "Genau",
                    "Adjust": { "Gamut": 0, "Saturation": 1, "NeedsLut": false },
                    "SixAxis": [127, 127, 127, 127, 127, 127]
                }
            ],
            "Auto": { "Enabled": true, "Monitor": "m1", "DefaultProfile": "Desktop", "Rules": [] },
            "Jellyfin": { "Url": "http://127.0.0.1:8096" }
        }"#;
        let cfg: AppConfig = serde_json::from_str(sample).unwrap();
        assert_eq!(cfg.version, 5);
        assert_eq!(cfg.monitors.len(), 1);
        assert_eq!(cfg.monitors[0].match_str, "TST1234");
        let reserialized = serde_json::to_string(&cfg).unwrap();
        assert!(!reserialized.contains("NeedsLut"));
        assert!(!reserialized.contains("NovideoPath"));
    }

    fn temp_paths(name: &str) -> AppPaths {
        let dir = std::env::temp_dir().join(format!("mp-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        AppPaths { dir }
    }

    #[test]
    fn switch_wins_over_auto_enabled_and_survives_a_restart() {
        let paths = temp_paths("switch");
        let mut cfg: AppConfig = serde_json::from_str("{}").unwrap();
        cfg.auto.enabled = false;
        let mut st = AppState::default();
        assert!(!st.auto_enabled(&cfg));

        for on in [true, false, true] {
            paths
                .update_state(&mut st, |s| s.set_auto_enabled(on))
                .unwrap();
            assert_eq!(paths.load_state().auto_enabled(&cfg), on);
        }
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn existing_state_files_keep_their_meaning() {
        let mut cfg: AppConfig = serde_json::from_str("{}").unwrap();
        let off: AppState = serde_json::from_str(r#"{ "AutoDisabled": true }"#).unwrap();
        let untouched: AppState = serde_json::from_str(r#"{ "AutoDisabled": false }"#).unwrap();
        assert!(!off.auto_enabled(&cfg));
        assert!(untouched.auto_enabled(&cfg));
        cfg.auto.enabled = false;
        assert!(!off.auto_enabled(&cfg));
        assert!(!untouched.auto_enabled(&cfg));
    }

    #[test]
    fn a_stale_copy_does_not_undo_the_switch() {
        let paths = temp_paths("stale");
        let mut dashboard = AppState::default();
        let mut daemon = AppState::default();
        paths
            .update_state(&mut daemon, |s| s.set_auto_enabled(false))
            .unwrap();
        paths
            .update_state(&mut dashboard, |s| {
                s.active_profile = Some("Desktop".into())
            })
            .unwrap();
        let saved = paths.load_state();
        assert!(saved.auto_disabled);
        assert_eq!(saved.active_profile.as_deref(), Some("Desktop"));
        let _ = fs::remove_dir_all(&paths.dir);
    }

    fn write_file(paths: &AppPaths, name: &str, bytes: &[u8]) {
        fs::create_dir_all(&paths.dir).unwrap();
        fs::write(paths.dir.join(name), bytes).unwrap();
    }

    fn read_file(paths: &AppPaths, name: &str) -> Vec<u8> {
        fs::read(paths.dir.join(name)).unwrap_or_default()
    }

    /// Opens a file so that nobody else can read or write it, like a locking program would.
    fn lock_file(path: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap()
    }

    #[test]
    fn a_broken_config_stays_and_is_copied_once() {
        // The second one is Latin-1, as an old editor would save it.
        let latin1: Vec<u8> = [&b"{\"a\":\""[..], &[0xFC], b"\"}"].concat();
        for (name, broken) in [("syntax", &b"{ \"Version\": 5,"[..]), ("latin1", &latin1)] {
            let paths = temp_paths(name);
            write_file(&paths, "config.json", broken);
            for _ in 0..2 {
                let _ = paths.load_config(Vec::new());
            }
            assert_eq!(read_file(&paths, "config.json"), broken);
            assert_eq!(read_file(&paths, "config.broken.json"), broken);
            assert!(!paths.dir.join("config.broken-2.json").exists());
            let _ = fs::remove_dir_all(&paths.dir);
        }
    }

    #[test]
    fn saving_over_a_broken_config_copies_it_and_keeps_older_copies() {
        let paths = temp_paths("save-broken");
        write_file(&paths, "config.broken.json", b"older copy");
        write_file(&paths, "config.json", b"{ typo");
        paths
            .save_config(&AppConfig::default_with_monitors(Vec::new()))
            .unwrap();
        assert_eq!(read_file(&paths, "config.broken.json"), b"older copy");
        assert_eq!(read_file(&paths, "config.broken-2.json"), b"{ typo");
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_locked_config_is_not_written() {
        let paths = temp_paths("locked");
        write_file(&paths, "config.json", b"{ \"Dither\": false }");
        let lock = lock_file(&paths.config());
        let _ = paths.load_config(Vec::new());
        assert!(paths
            .save_config(&AppConfig::default_with_monitors(Vec::new()))
            .is_err());
        drop(lock);
        assert_eq!(read_file(&paths, "config.json"), b"{ \"Dither\": false }");
        assert!(!paths.dir.join("config.broken.json").exists());
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_missing_config_is_created_and_an_old_backup_is_kept() {
        let paths = temp_paths("versions");
        let _ = paths.load_config(Vec::new());
        assert!(paths.config().exists());

        write_file(&paths, "config.v4.json", b"first migration");
        write_file(&paths, "config.json", b"{ \"Version\": 4 }");
        let _ = paths.load_config(Vec::new());
        assert_eq!(read_file(&paths, "config.v4.json"), b"first migration");
        assert_eq!(read_file(&paths, "config.v4-2.json"), b"{ \"Version\": 4 }");
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_broken_state_is_copied_before_it_is_written() {
        let paths = temp_paths("state-broken");
        write_file(&paths, "state.json", b"{ \"AutoDisabled\": tru");
        let mut st = paths.load_state();
        paths
            .update_state(&mut st, |s| s.set_auto_enabled(true))
            .unwrap();
        assert_eq!(
            read_file(&paths, "state.broken.json"),
            b"{ \"AutoDisabled\": tru"
        );
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_state_that_could_not_be_read_is_not_overwritten() {
        let paths = temp_paths("state-unread");
        write_file(&paths, "state.json", b"{ \"AutoDisabled\": true }");
        let mut lock = Some(lock_file(&paths.state()));
        let mut st = AppState::default();
        // The block ends right after the read: writing would work again.
        let result = paths.update_state(&mut st, |_| drop(lock.take()));
        assert!(result.is_err());
        assert_eq!(
            read_file(&paths, "state.json"),
            b"{ \"AutoDisabled\": true }"
        );
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_locked_state_is_not_written() {
        let paths = temp_paths("state-locked");
        write_file(&paths, "state.json", b"{ \"AutoDisabled\": true }");
        let lock = lock_file(&paths.state());
        let mut st = paths.load_state();
        assert!(paths
            .update_state(&mut st, |s| s.active_profile = Some("Desktop".into()))
            .is_err());
        // The change still counts for this process.
        assert_eq!(st.active_profile.as_deref(), Some("Desktop"));
        drop(lock);
        assert_eq!(
            read_file(&paths, "state.json"),
            b"{ \"AutoDisabled\": true }"
        );
        let _ = fs::remove_dir_all(&paths.dir);
    }

    /// Others may read and write, but nobody can rename over the file.
    fn pin_file(path: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ_WRITE: u32 = 0x1 | 0x2;
        OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_WRITE)
            .open(path)
            .unwrap()
    }

    fn file_names(paths: &AppPaths) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&paths.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn writing_uses_its_own_temp_file() {
        let paths = temp_paths("tmp-name");
        write_file(&paths, "state.tmp", b"half written by another process");
        atomic_write(&paths.state(), b"{}").unwrap();
        assert_eq!(
            read_file(&paths, "state.tmp"),
            b"half written by another process"
        );
        assert_eq!(file_names(&paths), ["state.json", "state.tmp"]);
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_file_that_cannot_be_replaced_keeps_its_content() {
        let paths = temp_paths("pinned");
        write_file(&paths, "state.json", b"old");
        let pin = pin_file(&paths.state());
        assert!(atomic_write(&paths.state(), b"new").is_err());
        drop(pin);
        assert_eq!(read_file(&paths, "state.json"), b"old");
        assert_eq!(file_names(&paths), ["state.json"]);
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_short_block_is_waited_out() {
        let paths = temp_paths("short-block");
        write_file(&paths, "state.json", b"old");
        let pin = pin_file(&paths.state());
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            drop(pin);
        });
        atomic_write(&paths.state(), b"new").unwrap();
        release.join().unwrap();
        assert_eq!(read_file(&paths, "state.json"), b"new");
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn parallel_writers_never_leave_a_half_file() {
        let paths = temp_paths("parallel");
        let variants: Vec<Vec<u8>> = (1..=4).map(|n| vec![b'0' + n; n as usize * 5000]).collect();
        write_file(&paths, "state.json", &variants[0]);
        std::thread::scope(|scope| {
            for content in &variants {
                let paths = &paths;
                let variants = &variants;
                scope.spawn(move || {
                    for _ in 0..50 {
                        atomic_write(&paths.state(), content).unwrap();
                        if let Ok(seen) = fs::read(paths.state()) {
                            assert!(variants.contains(&seen), "{} bytes", seen.len());
                        }
                    }
                });
            }
        });
        assert_eq!(file_names(&paths), ["state.json"]);
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn rule_matching_respects_excludes_and_case() {
        let r = AutoRule {
            name: "Games".into(),
            profile: PROFILE_VIVID.into(),
            path_contains: vec![r"\steamapps\common\".into()],
            exclude_processes: vec!["wallpaper64.exe".into()],
            ..Default::default()
        };
        assert!(r.matches("ck3.exe", r"D:\Steam\steamapps\common\CK3\ck3.exe", "CK3"));
        assert!(!r.matches(
            "Wallpaper64.exe",
            r"D:\Steam\steamapps\common\wallpaper_engine\wallpaper64.exe",
            ""
        ));
    }

    /// An invented version 5 config as the German release wrote it, plus entries of its own.
    const GERMAN_V5: &str = r#"{
        "Version": 5,
        "Monitors": [{ "Key": "a", "Name": "Monitor A", "Match": "AAA0001" }],
        "Profiles": [
            { "Name": "Desktop", "Hotkey": "Strg+Alt+F1",
              "Settings": { "a": { "Hdr": false, "ColorPreset": "Natürlich+" } } },
            { "Name": "Spiel (SDR)", "Hotkey": "Strg+Alt+F3",
              "Settings": { "a": { "ColorPreset": "Kräftig" }, "b": { "ColorPreset": "Genau" } } },
            { "Name": "Film/Serie und HDR-Spiel (HDR)", "Hotkey": "Strg+Alt+F2",
              "Settings": { "a": { "Hdr": true }, "b": { "ColorPreset": "Nativ" } } },
            { "Name": "Mein Kino", "Settings": { "a": { "ColorPreset": "Mein Look" } } }
        ],
        "ColorPresets": [
            { "Name": "Natürlich+" }, { "Name": "Kräftig" }, { "Name": "Genau" },
            { "Name": "Nativ" }, { "Name": "Mein Look" }
        ],
        "Auto": { "DefaultProfile": "Spiel (SDR)", "Rules": [
            { "Name": "Videoplayer", "Profile": "Film/Serie und HDR-Spiel (HDR)" },
            { "Name": "Streaming (Browser und Store-Apps)", "Profile": "Film/Serie und HDR-Spiel (HDR)" },
            { "Name": "Spiele mit HDR", "Profile": "Film/Serie und HDR-Spiel (HDR)" },
            { "Name": "Spiele", "Profile": "Spiel (SDR)" },
            { "Name": "Meine Regel", "Profile": "Mein Kino" }
        ] },
        "Jellyfin": { "HdrProfile": "Film/Serie und HDR-Spiel (HDR)", "SdrProfile": "Spiel (SDR)" }
    }"#;

    const GERMAN_STATE: &str = r#"{ "ActiveProfile": "Film/Serie und HDR-Spiel (HDR)" }"#;

    fn german_install(name: &str) -> AppPaths {
        let paths = temp_paths(name);
        write_file(&paths, "config.json", GERMAN_V5.as_bytes());
        write_file(&paths, "state.json", GERMAN_STATE.as_bytes());
        paths
    }

    fn profile_names(cfg: &AppConfig) -> Vec<&str> {
        cfg.profiles.iter().map(|p| p.name.as_str()).collect()
    }

    fn preset_names(cfg: &AppConfig) -> Vec<&str> {
        cfg.color_presets.iter().map(|p| p.name.as_str()).collect()
    }

    fn assigned<'a>(cfg: &'a AppConfig, profile: usize, monitor: &str) -> Option<&'a str> {
        cfg.profiles[profile].settings[monitor]
            .color_preset
            .as_deref()
    }

    #[test]
    fn german_default_names_become_english_everywhere() {
        let paths = german_install("lang");
        let cfg = paths.load_config(Vec::new()).unwrap();
        let hdr = "Movies & HDR games (HDR)";

        assert_eq!(
            profile_names(&cfg),
            ["Desktop", "Game (SDR)", hdr, "Mein Kino"]
        );
        assert_eq!(
            preset_names(&cfg),
            ["Natural+", "Vivid", "Accurate", "Native", "Mein Look"]
        );
        assert_eq!(assigned(&cfg, 0, "a"), Some("Natural+"));
        assert_eq!(assigned(&cfg, 1, "a"), Some("Vivid"));
        assert_eq!(assigned(&cfg, 1, "b"), Some("Accurate"));
        assert_eq!(assigned(&cfg, 2, "b"), Some("Native"));
        assert_eq!(assigned(&cfg, 3, "a"), Some("Mein Look"));
        assert_eq!(cfg.profiles[1].hotkey.as_deref(), Some("Strg+Alt+F3"));
        assert_eq!(cfg.auto.default_profile.as_deref(), Some("Game (SDR)"));
        let rules: Vec<(&str, &str)> = cfg
            .auto
            .rules
            .iter()
            .map(|r| (r.name.as_str(), r.profile.as_str()))
            .collect();
        assert_eq!(
            rules,
            [
                ("Video players", hdr),
                ("Streaming (browser and Store apps)", hdr),
                ("HDR games", hdr),
                ("Games", "Game (SDR)"),
                ("Meine Regel", "Mein Kino"),
            ]
        );
        assert_eq!(cfg.jellyfin.hdr_profile, hdr);
        assert_eq!(cfg.jellyfin.sdr_profile, "Game (SDR)");
        assert_eq!(paths.load_state().active_profile.as_deref(), Some(hdr));

        // The file holds the same, and the original was copied first.
        let saved: AppConfig = parse_json(&read_file(&paths, "config.json")).unwrap();
        assert_eq!(profile_names(&saved), profile_names(&cfg));
        assert_eq!(
            read_file(&paths, "config.german-names.json"),
            GERMAN_V5.as_bytes()
        );
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn german_names_are_renamed_only_once() {
        let paths = german_install("lang-once");
        paths.load_config(Vec::new()).unwrap();
        let config = read_file(&paths, "config.json");
        let state = read_file(&paths, "state.json");
        let files = file_names(&paths);

        paths.load_config(Vec::new()).unwrap();
        assert_eq!(read_file(&paths, "config.json"), config);
        assert_eq!(read_file(&paths, "state.json"), state);
        assert_eq!(file_names(&paths), files);
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn an_english_name_that_is_taken_is_not_merged() {
        let paths = temp_paths("lang-taken");
        let both = r#"{
            "Profiles": [
                { "Name": "Spiel (SDR)", "Settings": { "a": { "ColorPreset": "Genau" } } },
                { "Name": "Game (SDR)" }
            ],
            "ColorPresets": [{ "Name": "Genau" }, { "Name": "accurate" }],
            "Auto": { "DefaultProfile": "Spiel (SDR)" }
        }"#;
        let state = r#"{ "ActiveProfile": "Spiel (SDR)" }"#;
        write_file(&paths, "config.json", both.as_bytes());
        write_file(&paths, "state.json", state.as_bytes());
        let cfg = paths.load_config(Vec::new()).unwrap();

        assert_eq!(profile_names(&cfg), ["Spiel (SDR)", "Game (SDR)"]);
        assert_eq!(preset_names(&cfg), ["Genau", "accurate"]);
        assert_eq!(assigned(&cfg, 0, "a"), Some("Genau"));
        assert_eq!(cfg.auto.default_profile.as_deref(), Some("Spiel (SDR)"));
        assert_eq!(read_file(&paths, "state.json"), state.as_bytes());
        // Only the marker (plus the advisory lock file) was added, so there is no backup copy.
        assert_eq!(
            file_names(&paths),
            ["config.json", "config.lock", "state.json"]
        );
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn names_that_are_not_exactly_the_old_defaults_stay() {
        let paths = temp_paths("lang-own");
        let own = r#"{
            "Profiles": [{ "Name": "Spiel (SDR) 2" }, { "Name": "spiel (sdr)" }],
            "ColorPresets": [{ "Name": "genau" }, { "Name": "Nativ " }]
        }"#;
        write_file(&paths, "config.json", own.as_bytes());
        let cfg = paths.load_config(Vec::new()).unwrap();
        assert_eq!(profile_names(&cfg), ["Spiel (SDR) 2", "spiel (sdr)"]);
        assert_eq!(preset_names(&cfg), ["genau", "Nativ "]);
        assert_eq!(file_names(&paths), ["config.json", "config.lock"]);
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn without_a_preset_list_the_references_follow_the_defaults() {
        let paths = temp_paths("lang-no-presets");
        write_file(
            &paths,
            "config.json",
            r#"{ "Profiles": [{ "Name": "Desktop",
                 "Settings": { "a": { "ColorPreset": "Natürlich+" } } }] }"#
                .as_bytes(),
        );
        let cfg = paths.load_config(Vec::new()).unwrap();
        assert_eq!(assigned(&cfg, 0, "a"), Some("Natural+"));
        assert!(cfg.find_preset("Natural+").is_some());
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_config_that_cannot_be_replaced_still_uses_the_english_names() {
        let hdr = "Movies & HDR games (HDR)";
        // state.json still German, or already renamed by another process.
        let english_state = format!("{{ \"ActiveProfile\": \"{hdr}\" }}");
        for (name, state) in [
            ("lang-pinned", GERMAN_STATE),
            ("lang-pinned-state", english_state.as_str()),
        ] {
            let paths = german_install(name);
            write_file(&paths, "state.json", state.as_bytes());
            let pin = pin_file(&paths.config());
            let cfg = paths.load_config(Vec::new()).unwrap();
            drop(pin);

            assert_eq!(cfg.profiles[1].name, "Game (SDR)");
            assert_eq!(assigned(&cfg, 1, "a"), Some("Vivid"));
            let active = paths.load_state().active_profile.unwrap();
            assert_eq!(
                cfg.find_profile(&active).map(|p| p.name.as_str()),
                Some(hdr)
            );
            assert_eq!(read_file(&paths, "config.json"), GERMAN_V5.as_bytes());
            let _ = fs::remove_dir_all(&paths.dir);
        }
    }

    #[test]
    fn whoever_first_writes_over_the_german_file_copies_it() {
        let paths = german_install("lang-first-write");
        paths
            .save_config(&AppConfig::default_with_monitors(Vec::new()))
            .unwrap();
        assert_eq!(
            read_file(&paths, "config.german-names.json"),
            GERMAN_V5.as_bytes()
        );
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_change_on_a_german_file_is_based_on_the_english_names() {
        let paths = german_install("lang-current");
        let cfg = paths.current_config().unwrap().unwrap();
        assert!(cfg.english_names);
        assert_eq!(cfg.profiles[1].name, "Game (SDR)");
        // Reading alone writes nothing.
        assert_eq!(read_file(&paths, "config.json"), GERMAN_V5.as_bytes());
        let _ = fs::remove_dir_all(&paths.dir);
    }

    fn named_preset(name: &str) -> ColorPreset {
        ColorPreset {
            name: name.into(),
            adjust: ColorAdjust::default(),
            six_axis: None,
            brightness_percent: None,
        }
    }

    #[test]
    fn a_german_name_chosen_after_the_renaming_stays() {
        let paths = german_install("lang-chosen");
        let mut cfg = paths.load_config(Vec::new()).unwrap();
        // The user renames "Accurate" back, as the Color Lab does.
        cfg.color_presets[2].name = "Genau".into();
        cfg.profiles[1].settings.get_mut("b").unwrap().color_preset = Some("Genau".into());
        paths.save_config(&cfg).unwrap();

        let again = paths.load_config(Vec::new()).unwrap();
        assert_eq!(preset_names(&again)[2], "Genau");
        assert_eq!(assigned(&again, 1, "b"), Some("Genau"));
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn an_own_german_name_stays_once_the_english_one_is_deleted() {
        // A renamed German install, a new install, and a config that had nothing to rename.
        let migrated = german_install("lang-own-migrated");
        let new = temp_paths("lang-own-new");
        let unrenamed = temp_paths("lang-own-unrenamed");
        write_file(
            &unrenamed,
            "config.json",
            br#"{ "ColorPresets": [{ "Name": "Accurate" }] }"#,
        );
        for paths in [migrated, new, unrenamed] {
            let mut cfg = paths.load_config(Vec::new()).unwrap();
            cfg.color_presets.retain(|p| p.name != "Accurate");
            cfg.color_presets.push(named_preset("Genau"));
            paths.save_config(&cfg).unwrap();

            let again = paths.load_config(Vec::new()).unwrap();
            assert!(preset_names(&again).contains(&"Genau"), "{:?}", paths.dir);
            let _ = fs::remove_dir_all(&paths.dir);
        }
    }

    #[test]
    fn a_state_that_was_locked_is_renamed_on_a_later_load() {
        let paths = german_install("lang-state-locked");
        let lock = lock_file(&paths.state());
        paths.load_config(Vec::new()).unwrap();
        drop(lock);
        assert_eq!(read_file(&paths, "state.json"), GERMAN_STATE.as_bytes());

        paths.load_config(Vec::new()).unwrap();
        assert_eq!(
            paths.load_state().active_profile.as_deref(),
            Some("Movies & HDR games (HDR)")
        );
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_broken_state_is_left_alone_by_the_renaming() {
        let paths = german_install("lang-state-broken");
        write_file(&paths, "state.json", b"{ \"ActiveProfile\": \"Spiel");
        paths.load_config(Vec::new()).unwrap();
        assert_eq!(
            read_file(&paths, "state.json"),
            b"{ \"ActiveProfile\": \"Spiel"
        );
        assert!(!paths.dir.join("state.broken.json").exists());
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn old_names_in_shortcuts_still_find_the_renamed_entry() {
        let cfg = AppConfig::default_with_monitors(Vec::new());
        assert_eq!(
            cfg.find_profile("Spiel (SDR)").map(|p| p.name.as_str()),
            Some("Game (SDR)")
        );
        assert_eq!(
            cfg.find_preset("Genau").map(|p| p.name.as_str()),
            Some("Accurate")
        );
        assert!(cfg.find_profile("Spiel").is_none());
    }

    #[test]
    fn a_version_4_config_gets_the_english_names() {
        let paths = temp_paths("lang-v4");
        write_file(
            &paths,
            "config.json",
            br#"{ "Version": 4,
                 "Profiles": [
                    { "Name": "Desktop (genau, sRGB)", "Settings": { "a": {} } },
                    { "Name": "Spiel (lebendig, SDR)", "Settings": { "a": {} } }
                 ],
                 "Auto": { "DefaultProfile": "Desktop (genau, sRGB)" } }"#,
        );
        write_file(
            &paths,
            "state.json",
            br#"{ "ActiveProfile": "Spiel (lebendig, SDR)" }"#,
        );
        let cfg = paths.load_config(Vec::new()).unwrap();
        assert_eq!(profile_names(&cfg), ["Desktop", "Game (SDR)"]);
        assert_eq!(assigned(&cfg, 0, "a"), Some("Natural+"));
        assert_eq!(assigned(&cfg, 1, "a"), Some("Vivid"));
        assert_eq!(cfg.auto.default_profile.as_deref(), Some("Desktop"));
        assert_eq!(
            paths.load_state().active_profile.as_deref(),
            Some("Game (SDR)")
        );
        assert!(!paths.dir.join("config.german-names.json").exists());
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_version_5_config_without_assigned_and_hold_loads() {
        let paths = temp_paths("no-assigned");
        write_file(
            &paths,
            "config.json",
            br#"{ "Version": 5, "Auto": { "Rules": [
                 { "Name": "Games", "Profile": "Desktop", "Processes": ["game.exe"] } ] } }"#,
        );
        let cfg = paths.load_config(Vec::new()).unwrap();
        assert!(!cfg.auto.rules[0].assigned);
        assert!(!cfg.auto.rules[0].hold);
        let json = serde_json::to_string(&cfg.auto.rules[0]).unwrap();
        assert!(json.contains("\"Assigned\":false"), "{json}");
        assert!(json.contains("\"Hold\":false"), "{json}");
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn an_assigned_app_goes_before_a_general_rule_wherever_it_stands() {
        let rule = |name: &str, assigned| AutoRule {
            name: name.into(),
            processes: vec!["game.exe".into()],
            assigned,
            ..Default::default()
        };
        let auto = AutoConfig {
            rules: vec![rule("General", false), rule("game.exe", true)],
            ..Default::default()
        };
        let name = |exe| auto.rule_for(exe, "", "").map(|r| r.name.as_str());
        assert_eq!(name("GAME.EXE"), Some("game.exe"));
        assert_eq!(name("other.exe"), None);
    }

    #[test]
    fn hdr_profiles_are_recognised_by_their_settings_not_their_name() {
        let profile = |name: &str, hdr| ProfileDef {
            name: name.into(),
            hotkey: None,
            settings: [(
                "a".to_string(),
                MonitorSettings {
                    hdr,
                    ..Default::default()
                },
            )]
            .into(),
        };
        assert!(profile("Cinema", Some(true)).uses_hdr());
        assert!(!profile("HDR look in SDR", Some(false)).uses_hdr());
        assert!(!profile("HDR", None).uses_hdr());
    }

    #[test]
    fn with_file_lock_fails_closed_when_locked_and_defaults_input_switch_off() {
        let paths = temp_paths("lock-contention");
        fs::create_dir_all(&paths.dir).unwrap();
        let target = paths.dir.join("sample.json");
        let lock_path = target.with_extension("lock");
        let holder = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{
            LockFileEx, UnlockFileEx, LOCKFILE_EXCLUSIVE_LOCK,
        };
        use windows::Win32::System::IO::OVERLAPPED;
        let mut ov = OVERLAPPED::default();
        unsafe {
            LockFileEx(
                HANDLE(holder.as_raw_handle()),
                LOCKFILE_EXCLUSIVE_LOCK,
                0,
                1,
                0,
                &mut ov,
            )
            .unwrap();
        }
        let mut ran = false;
        let err = with_file_lock(&target, || {
            ran = true;
            Ok(())
        });
        assert!(err.is_err());
        assert!(!ran);
        let mut ov2 = OVERLAPPED::default();
        unsafe {
            let _ = UnlockFileEx(HANDLE(holder.as_raw_handle()), 0, 1, 0, &mut ov2);
        }
        drop(holder);
        with_file_lock(&target, || {
            ran = true;
            Ok(())
        })
        .unwrap();
        assert!(ran);

        let m: MonitorDef = serde_json::from_str(
            r#"{"Key":"m1","Name":"Test","Match":"TST","allow_input_switch":true}"#,
        )
        .unwrap();
        assert!(!m.allow_input_switch);
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn default_with_monitors_caps_enables_hdr_only_when_supported() {
        let mk = |key: &str, m: &str| MonitorDef {
            key: key.into(),
            name: key.into(),
            match_str: m.into(),
            primaries: None,
            six_axis: false,
            mode_signatures: Vec::new(),
            ddc_delay_ms: 50,
            brightness_min: 0,
            brightness_max: 100,
            allow_input_switch: false,
        };
        let sdr_only = AppConfig::default_with_monitors_caps(
            vec![mk("m1", "AAA"), mk("m2", "BBB")],
            &[false, false],
        );
        let hdr_prof = sdr_only.find_profile(PROFILE_HDR).unwrap();
        assert_eq!(hdr_prof.settings["m1"].hdr, Some(false));
        assert_eq!(hdr_prof.settings["m2"].hdr, Some(false));

        let second_hdr = AppConfig::default_with_monitors_caps(
            vec![mk("m1", "AAA"), mk("m2", "BBB")],
            &[false, true],
        );
        let hdr_prof2 = second_hdr.find_profile(PROFILE_HDR).unwrap();
        assert_eq!(hdr_prof2.settings["m1"].hdr, Some(false));
        assert_eq!(hdr_prof2.settings["m2"].hdr, Some(true));
    }

    #[test]
    fn adopt_monitor_from_probe_assigns_unique_key_and_rejects_duplicates() {
        let mut cfg = AppConfig::default_with_monitors_caps(
            vec![MonitorDef {
                key: "demo".into(),
                name: "Demo".into(),
                match_str: "OLD1234".into(),
                primaries: None,
                six_axis: false,
                mode_signatures: Vec::new(),
                ddc_delay_ms: 50,
                brightness_min: 0,
                brightness_max: 100,
                allow_input_switch: false,
            }],
            &[true],
        );
        let probe = crate::display::DisplayProbe {
            id: "id-new".into(),
            key: None,
            name: "Demo Projector".into(),
            gdi_name: r"\\.\DISPLAY3".into(),
            target_id: 99,
            match_id: "NEW5678".into(),
            mode: "SDR".into(),
            bits: 8,
            hdr_supported: false,
            hdr_on: false,
            wcg_supported: false,
            wcg_on: false,
            policy_limited: false,
            nvapi_status: "Unavailable".into(),
            mhc2: None,
            edid: crate::edid::parse_edid(&[]),
            ddc: crate::display::DdcProbe {
                responded: true,
                cooling_down_secs: 0,
                brightness: Some((50, 100)),
                contrast: Some((50, 100)),
                six_axis_codes: vec![0x59, 0x5A, 0x5B, 0x5C, 0x5D, 0x5E],
            },
            suggested_key: "demo".into(),
            suggested_primaries: Primaries::SRGB,
            suggested_six_axis: true,
        };
        let key = adopt_monitor_from_probe(&mut cfg, &probe).unwrap();
        assert_eq!(key, "demo-2");
        let added = cfg.monitors.iter().find(|m| m.key == "demo-2").unwrap();
        assert!(!added.allow_input_switch);
        assert!(added.six_axis);
        let hdr_prof = cfg.find_profile(PROFILE_HDR).unwrap();
        assert_eq!(hdr_prof.settings["demo-2"].hdr, Some(false));
        assert!(adopt_monitor_from_probe(&mut cfg, &probe).is_err());

        // Reject GDI fallback paths, short IDs, whitespace/control chars, and substring overlap.
        let mut bad = probe.clone();
        bad.match_id = r"\\.\DISPLAY3".into();
        assert!(adopt_monitor_from_probe(&mut cfg, &bad).is_err());
        bad.match_id = "AB".into();
        assert!(adopt_monitor_from_probe(&mut cfg, &bad).is_err());
        bad.match_id = "éa".into(); // 3 UTF-8 bytes, only 2 chars
        assert!(adopt_monitor_from_probe(&mut cfg, &bad).is_err());
        bad.match_id = "OLD1".into();
        assert!(adopt_monitor_from_probe(&mut cfg, &bad).is_err());
        bad.match_id = "OLD1234EXT".into();
        assert!(adopt_monitor_from_probe(&mut cfg, &bad).is_err());
        bad.match_id = "NEW 9999".into();
        assert!(adopt_monitor_from_probe(&mut cfg, &bad).is_err());

        // Control/BiDi chars are stripped from display name, and second HDR-capable monitor stays SDR
        // when the HDR profile already has an HDR-enabled display.
        let mut second_hdr = probe.clone();
        second_hdr.match_id = "HDR9999".into();
        second_hdr.name = "OLED\u{202E}\nDisplay".into();
        second_hdr.hdr_supported = true;
        let k2 = adopt_monitor_from_probe(&mut cfg, &second_hdr).unwrap();
        let added2 = cfg.monitors.iter().find(|m| m.key == k2).unwrap();
        assert_eq!(added2.name, "OLEDDisplay");
        assert_eq!(
            cfg.find_profile(PROFILE_HDR).unwrap().settings[&k2].hdr,
            Some(false)
        );
    }

    #[test]
    fn read_config_for_probe_never_creates_or_backs_up_files() {
        let dir = std::env::temp_dir().join(format!(
            "colorway-probe-ro-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        let paths = AppPaths { dir: dir.clone() };
        let cfg = paths.read_config_for_probe(Vec::new(), &[]).unwrap();
        assert!(cfg.monitors.is_empty());
        assert!(!dir.exists());

        fs::create_dir_all(&dir).unwrap();
        fs::write(paths.config(), b"{not valid json").unwrap();
        assert!(paths.read_config_for_probe(Vec::new(), &[]).is_err());
        assert!(!dir.join("config.broken.json").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}

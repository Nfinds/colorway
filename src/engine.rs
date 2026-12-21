use std::collections::{BTreeMap, HashMap};
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Local;

use crate::color_math::{build_matrix, ColorAdjust, Mat3};
use crate::config::{
    log_msg, AppConfig, AppPaths, AppState, ColorBackend, ColorPreset, Mhc2State, MonitorDef,
    MonitorSettings, ProfileDef,
};
use crate::display::{
    extract_edid_id, gpu_adapters, nvidia_driver_version, parse_hex_u8, read_edid_info,
    unique_monitor_key, DdcBackoff, DdcProbe, Display, DisplayProbe, GpuInfo,
    ALLOWED_INPUT_SOURCES,
};
use crate::mhc2;
use crate::nvapi;

struct BackoffState {
    consecutive_errors: u32,
    next_retry: Instant,
    last_error_msg: String,
    last_error_is_nvapi: bool,
}

#[derive(Default)]
struct ColorTracker {
    last_applied: HashMap<u32, ColorAdjust>,
    watch_backoff: HashMap<u32, BackoffState>,
    mhc2_backoff: HashMap<String, BackoffState>,
    ddc_backoff: HashMap<String, DdcBackoff>,
}

fn should_restore_sdr_brightness(
    was_hdr: bool,
    target_hdr: Option<bool>,
    preset_sets_brightness: bool,
    ddc_sets_brightness: bool,
) -> bool {
    was_hdr && target_hdr == Some(false) && !preset_sets_brightness && !ddc_sets_brightness
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum GpuAction {
    Keep,
    Write,
    /// Switch the GPU colour off first, so that a loaded gamma ramp cannot stay.
    ResetThenWrite,
    Disable,
}

/// What a profile does to a monitor's GPU colour; `wanted` is None for "Off". `loaded` is
/// what any process of this program loaded last, `written` what this process wrote.
fn gpu_action(
    wanted: Option<&ColorAdjust>,
    matrix_matches: bool,
    loaded: Option<&ColorAdjust>,
    written: Option<&ColorAdjust>,
    force: bool,
) -> GpuAction {
    let Some(wanted) = wanted else {
        // Only take back our own colour, not one that another tool has set.
        return match loaded {
            Some(_) => GpuAction::Disable,
            None => GpuAction::Keep,
        };
    };
    if !wanted.needs_lut() {
        if loaded.is_some_and(ColorAdjust::needs_lut) {
            GpuAction::ResetThenWrite
        } else if matrix_matches {
            GpuAction::Keep
        } else {
            GpuAction::Write
        }
    } else if !matrix_matches || force || written != Some(wanted) || loaded != Some(wanted) {
        GpuAction::Write
    } else {
        GpuAction::Keep
    }
}

fn write_gpu_color(
    id: u32,
    matrix: &Mat3,
    adjust: &ColorAdjust,
    action: GpuAction,
) -> Result<(), (i32, String)> {
    if action == GpuAction::ResetThenWrite {
        nvapi::disable(id)?;
    }
    nvapi::apply(id, matrix, Some(adjust))
}

#[derive(Default)]
struct PresetOutcome {
    report: Report,
    csc_not_supported_line: Option<String>,
    dither_failed_line: Option<String>,
    csc_attempted: bool,
    dither_checked: bool,
    other_failed: bool,
}

fn merge_post_hdr_retry(mut first: PresetOutcome, retry: PresetOutcome) -> Report {
    // Only clear the first pass's -104 error if the retry actually attempted NVAPI CSC;
    // otherwise keep the hard failure so active_profile cannot advance silently.
    if retry.csc_attempted {
        if let Some(stale) = first.csc_not_supported_line.take() {
            first.report.lines.retain(|l| l != &stale);
        }
        first.report.failed = first.other_failed;
    } else if first.csc_not_supported_line.is_some() {
        first.report.failed = true;
    }
    if retry.dither_checked || retry.report.dither_problem.is_some() {
        if retry.report.dither_problem.is_none() {
            if let Some(stale) = first.dither_failed_line.take() {
                first.report.lines.retain(|l| l != &stale);
            }
        }
        first.report.dither_problem = retry.report.dither_problem;
    }
    first.report.lines.extend(retry.report.lines);
    first.report.warnings.extend(retry.report.warnings);
    first.report.failed |= retry.report.failed;
    first.report.used_mhc2 |= retry.report.used_mhc2;
    first.report
}

/// What applying did and whether a step failed. The lines are for people only.
#[derive(Debug, Default)]
pub struct Report {
    pub lines: Vec<String>,
    /// A hard failure (e.g. HDR/ACM/ICC/DDC switch failed or readback disagreed).
    pub failed: bool,
    /// Set apart from `failed`: without dithering the colour is on the screen all the same.
    pub dither_problem: Option<String>,
    /// Non-fatal driver warnings (e.g. NVIDIA R590+/R620 returning `-104` on CSC during HDR switch).
    pub warnings: Vec<String>,
    /// True when Windows MHC2 applied the preset in this report.
    pub used_mhc2: bool,
}

impl Report {
    #[allow(dead_code)]
    pub fn ok(&self) -> bool {
        !self.failed && self.dither_problem.is_none() && self.warnings.is_empty()
    }

    fn dithering_failed(&mut self, line: String) {
        self.lines.push(line.clone());
        self.dither_problem = Some(line);
    }

    fn warn(&mut self, line: String) {
        self.lines.push(line.clone());
        self.warnings.push(line);
    }

    fn done(&mut self, line: String) {
        self.lines.push(line);
    }

    fn fail(&mut self, line: String) {
        self.lines.push(line);
        self.failed = true;
    }

    /// A Windows display switch: `rc` 0 means it worked.
    fn switched(&mut self, rc: i32, line: String) {
        self.lines.push(line);
        self.failed |= rc != 0;
    }

    /// A write whose error is appended to its line.
    fn written(&mut self, line: String, result: Result<(), String>) {
        match result {
            Ok(()) => self.done(line),
            Err(e) => self.fail(format!("{line} ({e})")),
        }
    }

    fn add(&mut self, other: Report) {
        self.lines.extend(other.lines);
        self.failed |= other.failed;
        self.dither_problem = self.dither_problem.take().or(other.dither_problem);
        self.warnings.extend(other.warnings);
        self.used_mhc2 |= other.used_mhc2;
    }
}

/// What the driver or Windows MHC2 says about a display's color transform.
#[derive(Debug, Clone, PartialEq)]
pub enum GpuColor {
    Unreadable(String),
    Off,
    Preset(String),
    Mhc2(String),
    Custom,
}

impl std::fmt::Display for GpuColor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(e) => write!(f, "not readable: {e}"),
            Self::Off => write!(f, "off"),
            Self::Preset(name) => write!(f, "on, preset \"{name}\""),
            Self::Mhc2(name) => write!(f, "on, preset \"{name}\" (MHC2)"),
            Self::Custom => write!(f, "on (custom matrix)"),
        }
    }
}

fn is_nvapi_not_supported(err: &str) -> bool {
    err.contains("NVAPI_NOT_SUPPORTED")
        || err
            .split(|c: char| !c.is_ascii_digit() && c != '-')
            .any(|tok| tok == "-104")
}

fn monitor_key(d: &Display) -> &str {
    d.def.as_ref().map_or(&d.gdi_name, |def| &def.key)
}

pub struct Engine {
    pub paths: AppPaths,
    pub config: RwLock<AppConfig>,
    pub state: RwLock<AppState>,
    pub lab_active: AtomicBool,
    color_lock: Mutex<ColorTracker>,
    /// Set while `config` did not come from config.json: why the file could not be used.
    config_problem: Mutex<Option<String>>,
}

impl Engine {
    pub fn new(paths: AppPaths) -> Self {
        let (discovered, hdr_caps) = Display::discover_monitors_with_hdr();
        let loaded = paths.load_config_with_caps(discovered.clone(), &hdr_caps);
        Self::from_loaded(paths, loaded, discovered, &hdr_caps)
    }

    /// Strictly read-only engine constructor for `--probe`: never writes config, backups,
    /// locks, state, or log files.
    pub fn for_read_only_probe(paths: AppPaths) -> Self {
        let (discovered, hdr_caps) = Display::discover_monitors_with_hdr();
        let loaded = paths.read_config_for_probe(discovered.clone(), &hdr_caps);
        let (cfg, problem) = match loaded {
            Ok(cfg) => (cfg, None),
            Err(e) => (
                AppConfig::default_with_monitors_caps(discovered, &hdr_caps),
                Some(e),
            ),
        };
        let st = paths.read_state().unwrap_or_default();
        Self {
            paths,
            config: RwLock::new(cfg),
            state: RwLock::new(st),
            lab_active: AtomicBool::new(false),
            color_lock: Mutex::new(ColorTracker::default()),
            config_problem: Mutex::new(problem),
        }
    }

    /// Defaults stand in for a config.json that cannot be used; they are never saved.
    fn from_loaded(
        paths: AppPaths,
        loaded: Result<AppConfig, String>,
        discovered: Vec<MonitorDef>,
        hdr_caps: &[bool],
    ) -> Self {
        let (cfg, problem) = match loaded {
            Ok(cfg) => (cfg, None),
            Err(e) => {
                log_msg(&e);
                (
                    AppConfig::default_with_monitors_caps(discovered, hdr_caps),
                    Some(e),
                )
            }
        };
        let st = paths.load_state();
        Self {
            paths,
            config: RwLock::new(cfg),
            state: RwLock::new(st),
            lab_active: AtomicBool::new(false),
            color_lock: Mutex::new(ColorTracker::default()),
            config_problem: Mutex::new(problem),
        }
    }

    /// An engine on a given configuration, without looking at monitors.
    #[cfg(test)]
    pub(crate) fn for_test(paths: AppPaths, cfg: AppConfig) -> Self {
        Self::from_loaded(paths, Ok(cfg), Vec::new(), &[])
    }

    pub fn config_problem(&self) -> Option<String> {
        self.config_problem.lock().ok().and_then(|p| p.clone())
    }

    /// An unusable config.json leaves the last configuration that worked in place.
    pub fn reload_config(&self) {
        let (discovered, hdr_caps) = Display::discover_monitors_with_hdr();
        let problem = match self.paths.load_config_with_caps(discovered, &hdr_caps) {
            Ok(cfg) => {
                if let Ok(mut w) = self.config.write() {
                    *w = cfg;
                }
                None
            }
            Err(e) => {
                log_msg(&e);
                Some(e)
            }
        };
        if let Ok(mut p) = self.config_problem.lock() {
            *p = problem;
        }
        if let Ok(mut t) = self.color_lock.lock() {
            t.watch_backoff.clear();
        }
        nvapi::reset_circuit();
    }

    pub fn reload_state(&self) {
        let st = self.paths.load_state();
        if let Ok(mut w) = self.state.write() {
            *w = st;
        }
    }

    /// Changes the configuration and saves it. If it cannot be saved, nothing changes.
    #[cfg(test)]
    pub fn change_config(&self, change: impl FnOnce(&mut AppConfig)) -> Result<(), String> {
        self.try_change_config(|cfg| {
            change(cfg);
            Ok(())
        })
    }

    /// `change_config` for a change that can refuse; then nothing is saved. Daemon and
    /// window both save, so the change goes on top of what is in the file now.
    pub fn try_change_config<T>(
        &self,
        change: impl FnOnce(&mut AppConfig) -> Result<T, String>,
    ) -> Result<T, String> {
        let saved = (|| {
            if self.config_problem().is_some() {
                return Err("config.json could not be loaded.".to_string());
            }
            let mut cfg = self.config.write().map_err(|_| "config lock poisoned")?;
            crate::config::with_file_lock(&self.paths.config(), || {
                let mut next = match self.paths.current_config()? {
                    Some(file) => file,
                    None => cfg.clone(),
                };
                let result = change(&mut next)?;
                self.paths.save_config(&next)?;
                *cfg = next;
                Ok(result)
            })
        })();
        if let Err(e) = &saved {
            log_msg(&format!("Not saved: {e}"));
        }
        saved
    }

    pub fn auto_enabled(&self) -> bool {
        let Ok(cfg) = self.config.read() else {
            return false;
        };
        self.state
            .read()
            .map(|s| s.auto_enabled(&cfg))
            .unwrap_or(false)
    }

    /// `Err` means state.json was not written: the switch then holds in this process only.
    pub fn set_auto_enabled(&self, on: bool) -> Result<(), String> {
        self.update_state(|s| s.set_auto_enabled(on))
    }

    /// For the dashboard, which does not run the automatic itself: an unsaved switch would
    /// show something the tray does not do, so it is taken back.
    pub fn save_auto_enabled(&self, on: bool) -> Result<(), String> {
        let before = self.state.read().map(|s| s.clone());
        let saved = self.set_auto_enabled(on);
        if let (true, Ok(before), Ok(mut st)) = (saved.is_err(), before, self.state.write()) {
            *st = before;
        }
        saved
    }

    /// The only way to write state.json, see `AppPaths::update_state`. A failure is logged
    /// here; callers that announce success must check the result.
    pub fn update_state(&self, change: impl FnOnce(&mut AppState)) -> Result<(), String> {
        let mut st = self.state.write().map_err(|_| "state lock poisoned")?;
        self.paths
            .update_state(&mut st, change)
            .inspect_err(|e| log_msg(e))
    }

    /// Read from the file each time, another process may have loaded a colour since.
    fn loaded_color(&self, key: &str) -> Option<ColorAdjust> {
        let state = self
            .paths
            .read_state()
            .or_else(|| self.state.read().ok().map(|s| s.clone()))?;
        state.gpu_color.get(key).cloned()
    }

    fn note_loaded_color(&self, key: &str, color: Option<&ColorAdjust>) {
        if self.loaded_color(key).as_ref() == color {
            return;
        }
        // Logged by `update_state`, and the colour counts for this process either way.
        let _ = self.update_state(|s| {
            match color {
                Some(c) => s.gpu_color.insert(key.to_string(), c.clone()),
                None => s.gpu_color.remove(key),
            };
        });
    }

    fn loaded_mhc2(&self, key: &str) -> Option<Mhc2State> {
        let state = self
            .paths
            .read_state()
            .or_else(|| self.state.read().ok().map(|s| s.clone()))?;
        state.mhc2_color.get(key).cloned()
    }

    fn note_mhc2(&self, key: &str, mhc2_state: Option<Mhc2State>) -> Result<(), String> {
        if self.loaded_mhc2(key) == mhc2_state {
            return Ok(());
        }
        self.update_state(|s| {
            match mhc2_state {
                Some(st) => s.mhc2_color.insert(key.to_string(), st),
                None => s.mhc2_color.remove(key),
            };
        })
    }

    fn mhc2_matches_live(d: &Display, st: &Mhc2State) -> bool {
        d.read_sdr_profile()
            .is_some_and(|cur| cur.eq_ignore_ascii_case(&st.profile_file))
    }

    fn mhc2_matches_preset(d: &Display, p: &ColorPreset, st: &Mhc2State) -> bool {
        st.adjust == p.adjust
            && st.primaries == d.effective_primaries()
            && Self::mhc2_matches_live(d, st)
    }

    fn clear_mhc2(&self, d: &Display, restore_profile: Option<&str>) -> Result<bool, String> {
        let key = monitor_key(d);
        let prev = self.loaded_mhc2(key);
        let live_managed = d
            .read_sdr_profile()
            .is_some_and(|cur| mhc2::is_slot_for(key, &cur));
        if prev.is_none() && !live_managed {
            return Ok(false);
        }
        d.clear_mhc2_slots(key, restore_profile)?;
        self.note_mhc2(key, None)?;
        Ok(true)
    }

    pub fn ddc_backoff_remaining_secs(&self, key: &str) -> u64 {
        let now = Instant::now();
        self.color_lock
            .lock()
            .ok()
            .and_then(|t| t.ddc_backoff.get(key).map(|b| b.remaining_secs(now)))
            .unwrap_or(0)
    }

    pub fn ddc_backoff_allow(&self, key: &str) -> bool {
        self.ddc_backoff_check(key).is_ok()
    }

    /// Checks DDC/CI backoff in a single lock acquisition, returning remaining cooldown seconds.
    pub fn ddc_backoff_check(&self, key: &str) -> Result<(), u64> {
        let now = Instant::now();
        match self.color_lock.lock() {
            Ok(t) => match t.ddc_backoff.get(key) {
                Some(b) if !b.allow(now) => Err(b.remaining_secs(now)),
                _ => Ok(()),
            },
            Err(_) => Ok(()),
        }
    }

    pub fn ddc_record_failure(&self, key: &str) -> u64 {
        let now = Instant::now();
        self.color_lock
            .lock()
            .ok()
            .map(|mut t| {
                t.ddc_backoff
                    .entry(key.to_string())
                    .or_default()
                    .record_failure(now)
            })
            .unwrap_or(5)
    }

    pub fn ddc_record_success(&self, key: &str) {
        if let Ok(mut t) = self.color_lock.lock() {
            if let Some(b) = t.ddc_backoff.get_mut(key) {
                b.record_success();
            }
        }
    }

    fn detect_osd_mode_checked(&self, d: &Display) -> Option<String> {
        let sigs = &d.def.as_ref()?.mode_signatures;
        if sigs.is_empty() {
            return None;
        }
        let mkey = monitor_key(d);
        if !self.ddc_backoff_allow(mkey) {
            return None;
        }
        let Some(sess) = d.open_ddc() else {
            self.ddc_record_failure(mkey);
            return None;
        };
        let mut any_ok = false;
        let mut read_any = false;
        let mode = crate::modesig::match_signature(sigs, |code| {
            read_any = true;
            let v = sess.read_vcp(code).map(|(current, _)| current);
            if v.is_some() {
                any_ok = true;
            }
            v
        });
        if any_ok {
            self.ddc_record_success(mkey);
            Some(mode)
        } else if read_any {
            self.ddc_record_failure(mkey);
            None
        } else {
            None
        }
    }

    pub fn brightness_bounds(d: &Display) -> (i32, i32) {
        let Some(def) = d.def.as_ref() else {
            return (0, 100);
        };
        let a = def.brightness_min.clamp(0, 100);
        let b = def.brightness_max.clamp(0, 100);
        if a <= b {
            (a, b)
        } else {
            (b, a)
        }
    }

    pub fn remember_sdr_brightness(&self, key: &str, pct: i32) {
        let clamped = pct.clamp(0, 100);
        let _ = self.update_state(|st| {
            st.last_brightness_sdr.insert(key.to_string(), clamped);
        });
    }

    pub fn remembered_sdr_brightness(&self, key: &str) -> Option<i32> {
        self.state
            .read()
            .ok()
            .and_then(|st| st.last_brightness_sdr.get(key).copied())
    }

    fn clamp_raw_brightness(d: &Display, raw: u32, max: u32) -> (u32, i32) {
        let (lo, hi) = Self::brightness_bounds(d);
        if max == 0 {
            return (raw, 0);
        }
        let min_raw = ((f64::from(max) * f64::from(lo)) / 100.0).round() as u32;
        let max_raw = ((f64::from(max) * f64::from(hi)) / 100.0).round() as u32;
        let clamped = raw.clamp(min_raw, max_raw);
        let pct = ((f64::from(clamped) / f64::from(max)) * 100.0).round() as i32;
        (clamped, pct)
    }

    pub fn active_profile(&self) -> Option<ProfileDef> {
        let cfg = self.config.read().ok()?;
        let st = self.state.read().ok()?;
        if let Some(ref name) = st.active_profile {
            if let Some(p) = cfg.find_profile(name) {
                return Some(p.clone());
            }
        }
        cfg.profiles.first().cloned()
    }

    pub fn displays(&self) -> Vec<Display> {
        let cfg = self.config.read().ok();
        Display::enumerate(cfg.as_deref())
    }

    pub fn matrix_for(d: &Display, a: &ColorAdjust) -> Mat3 {
        build_matrix(a, d.effective_primaries())
    }

    pub fn gpu_matches(d: &Display, p: &ColorPreset) -> bool {
        let Ok(id) = nvapi::display_id(&d.gdi_name) else {
            return false;
        };
        let cur = nvapi::read_matrix(id);
        nvapi::matrix_equals(cur.as_ref(), &Self::matrix_for(d, &p.adjust))
    }

    pub fn describe_gpu_color(&self, d: &Display, cfg: &AppConfig) -> GpuColor {
        let key = monitor_key(d);
        let nvapi_res = nvapi::display_id(&d.gdi_name);
        let nvapi_state = nvapi_res.as_ref().ok().map(|&id| nvapi::query_active(id));
        if let Some(st) = self.loaded_mhc2(key) {
            if Self::mhc2_matches_live(d, &st) {
                match nvapi_state {
                    Some(Ok((true, _))) => return GpuColor::Custom,
                    Some(Err(e)) => return GpuColor::Unreadable(e),
                    Some(Ok((false, _))) | None => {
                        let matched = cfg.color_presets.iter().find(|p| {
                            p.adjust == st.adjust && st.primaries == d.effective_primaries()
                        });
                        return matched
                            .map_or(GpuColor::Custom, |p| GpuColor::Mhc2(p.name.clone()));
                    }
                }
            }
        }
        match nvapi_res {
            Err(e) => GpuColor::Unreadable(e),
            Ok(id) => {
                let Some(cur) = nvapi::read_matrix(id) else {
                    return GpuColor::Off;
                };
                cfg.color_presets
                    .iter()
                    .find(|p| nvapi::matrix_equals(Some(&cur), &Self::matrix_for(d, &p.adjust)))
                    .map_or(GpuColor::Custom, |p| GpuColor::Preset(p.name.clone()))
            }
        }
    }

    fn apply_mhc2_locked(
        &self,
        d: &Display,
        p: &ColorPreset,
        force: bool,
        nvapi_id: Option<u32>,
        tracker: &mut ColorTracker,
    ) -> Result<Option<String>, String> {
        let key = monitor_key(d);
        if d.mhc2_supported() != Some(true) {
            return Err(format!(
                "{}: Windows MHC2 hardware color pipeline is not supported on this display",
                d.label()
            ));
        }

        // Prevent silent double transforms: require confirmed inactive NVAPI CSC (or clear it).
        if let Some(id) = nvapi_id {
            match nvapi::query_active(id) {
                Ok((false, _)) => {
                    tracker.last_applied.remove(&id);
                    self.note_loaded_color(key, None);
                }
                Ok((true, _)) => match nvapi::disable(id) {
                    Ok(()) => {
                        tracker.last_applied.remove(&id);
                        self.note_loaded_color(key, None);
                    }
                    Err((_, off_err)) => {
                        return Err(format!(
                            "{}: NVAPI still holds an active color transform and refused clear \
                             ({off_err}); restart Windows once or roll back below R590 so MHC2 \
                             can take over without double color transforms",
                            d.label()
                        ));
                    }
                },
                Err(read_err) => {
                    return Err(format!(
                        "{}: could not confirm NVAPI CSC is inactive before applying MHC2 ({read_err})",
                        d.label()
                    ));
                }
            }
        }

        let prev = self.loaded_mhc2(key);
        if !force
            && prev
                .as_ref()
                .is_some_and(|st| Self::mhc2_matches_preset(d, p, st))
        {
            return Ok(None);
        }

        let primaries = d.effective_primaries();
        let m_rgb = build_matrix(&p.adjust, primaries);
        let edid = read_edid_info(&d.device_path);
        let min_nits = edid
            .hdr
            .as_ref()
            .and_then(|h| h.min_luminance_nits)
            .unwrap_or(0.0);
        let peak_nits = edid
            .hdr
            .as_ref()
            .and_then(|h| h.max_luminance_nits)
            .unwrap_or(100.0);
        let max_avg_nits = edid
            .hdr
            .as_ref()
            .and_then(|h| h.max_frame_avg_nits)
            .unwrap_or(peak_nits);
        let bytes = mhc2::build_profile(
            &format!("{} {}", d.label(), p.name),
            &m_rgb,
            &p.adjust,
            min_nits,
            peak_nits,
            max_avg_nits,
        );
        let live_cur = d.read_sdr_profile();
        let slot_ref = live_cur
            .as_deref()
            .filter(|cur| mhc2::is_slot_for(key, cur))
            .or_else(|| prev.as_ref().map(|st| st.profile_file.as_str()));
        let next_file = mhc2::next_slot(key, slot_ref);
        d.install_and_set_mhc2(&next_file, &bytes)
            .map_err(|e| format!("{}: color \"{}\" via MHC2 failed ({e})", d.label(), p.name))?;

        if let Some(old) = slot_ref {
            if !old.eq_ignore_ascii_case(&next_file) {
                d.uninstall_mhc2_slot(old);
            }
        }
        self.note_mhc2(
            key,
            Some(Mhc2State {
                profile_file: next_file,
                adjust: p.adjust.clone(),
                preset_name: p.name.clone(),
                primaries,
            }),
        )
        .map_err(|e| format!("{}: MHC2 applied but state save failed ({e})", d.label()))?;
        if let Some(id) = nvapi_id {
            tracker.last_applied.remove(&id);
            tracker.watch_backoff.remove(&id);
        }
        tracker.mhc2_backoff.remove(key);
        self.note_loaded_color(key, None);
        Ok(Some(format!(
            "{}: color \"{}\" via MHC2",
            d.label(),
            p.name
        )))
    }

    /// Applies a single color preset to a display (GPU CSC or MHC2 + Dithering + batched DDC).
    pub fn apply_preset(
        &self,
        d: &Display,
        p: &ColorPreset,
        force: bool,
        gpu_only: bool,
    ) -> Report {
        let configured_icc = d.def.as_ref().and_then(|def| {
            self.active_profile()
                .and_then(|prof| prof.settings.get(&def.key).cloned())
                .and_then(|s| s.sdr_icc_profile)
                .filter(|x| !x.is_empty())
        });
        let restore = configured_icc
            .as_deref()
            .or(Some("sRGB Color Space Profile.icm"));
        self.apply_preset_inner(d, p, force, gpu_only, false, restore)
            .report
    }

    fn apply_preset_inner(
        &self,
        d: &Display,
        p: &ColorPreset,
        force: bool,
        gpu_only: bool,
        soft_not_supported: bool,
        restore_icc: Option<&str>,
    ) -> PresetOutcome {
        let mut out = PresetOutcome::default();
        let (dither, backend) = self
            .config
            .read()
            .map(|c| (c.dither, c.color_backend))
            .unwrap_or((true, ColorBackend::Auto));

        let nvapi_id_opt = {
            let Ok(mut tracker) = self.color_lock.lock() else {
                out.other_failed = true;
                out.report
                    .fail(format!("{}: internal color lock unavailable", d.label()));
                return out;
            };
            let mode = d.read_color();
            if !mode.is_readable() {
                out.other_failed = true;
                out.report.fail(format!(
                    "{}: color mode unreadable, cannot apply color preset",
                    d.label()
                ));
                return out;
            }
            if mode.is_hdr() {
                return out;
            }

            let key = monitor_key(d);
            let nvapi_id = nvapi::display_id(&d.gdi_name);
            let nvapi_id_ok = nvapi_id.as_ref().ok().copied();
            let tracked_mhc2 = self.loaded_mhc2(key).is_some();
            let active_mhc2 = self
                .loaded_mhc2(key)
                .is_some_and(|st| Self::mhc2_matches_live(d, &st))
                || d.read_sdr_profile()
                    .is_some_and(|cur| mhc2::is_slot_for(key, &cur));
            let nvapi_active =
                nvapi_id_ok.is_some_and(|id| matches!(nvapi::query_active(id), Ok((true, _))));
            let use_mhc2_directly = match backend {
                ColorBackend::Mhc2 => true,
                ColorBackend::Nvapi => false,
                ColorBackend::Auto => nvapi_id_ok.is_none() || (active_mhc2 && !nvapi_active),
            };

            if use_mhc2_directly {
                out.csc_attempted = true;
                match self.apply_mhc2_locked(d, p, force, nvapi_id_ok, &mut tracker) {
                    Ok(Some(msg)) => {
                        out.report.used_mhc2 = true;
                        out.report.done(msg);
                    }
                    Ok(None) => {
                        out.report.used_mhc2 = true;
                    }
                    Err(msg) => {
                        out.other_failed = true;
                        out.report.fail(msg);
                    }
                }
            } else {
                let id = match nvapi_id {
                    Ok(id) => id,
                    Err(e) => {
                        out.other_failed = true;
                        out.report.fail(format!("{}: {e}", d.label()));
                        return out;
                    }
                };
                let mut need_clear_mhc2 = active_mhc2 || tracked_mhc2;
                if backend == ColorBackend::Nvapi && need_clear_mhc2 {
                    if let Err(e) = self.clear_mhc2(d, restore_icc) {
                        out.other_failed = true;
                        out.report.fail(format!("{}: {e}", d.label()));
                        return out;
                    }
                    need_clear_mhc2 = false;
                }

                let m = Self::matrix_for(d, &p.adjust);
                // Never blindly rewrite an already-matching non-LUT matrix on startup/reconnect.
                let action = gpu_action(
                    Some(&p.adjust),
                    nvapi::matrix_equals(nvapi::read_matrix(id).as_ref(), &m),
                    self.loaded_color(key).as_ref(),
                    tracker.last_applied.get(&id),
                    force,
                );
                out.csc_attempted = true;
                let result = match action {
                    GpuAction::Keep => Ok(false),
                    _ => write_gpu_color(id, &m, &p.adjust, action).map(|()| true),
                };
                match result {
                    Ok(written) => {
                        // Record live NVAPI state immediately so state.json reflects truth even
                        // if removing an old MHC2 profile fails right after.
                        tracker.last_applied.insert(id, p.adjust.clone());
                        tracker.watch_backoff.remove(&id);
                        tracker.mhc2_backoff.remove(key);
                        self.note_loaded_color(key, Some(&p.adjust));
                        if need_clear_mhc2 {
                            if let Err(e) = self.clear_mhc2(d, restore_icc) {
                                out.other_failed = true;
                                out.report.fail(format!("{}: {e}", d.label()));
                                return out;
                            }
                        }
                        if written {
                            out.report
                                .done(format!("{}: color \"{}\"", d.label(), p.name));
                        }
                    }
                    Err((rc, err)) => {
                        // If a ResetThenWrite / -104 retry cleared CSC before set_csc failed,
                        // keep state.gpu_color and last_applied honest.
                        if matches!(nvapi::query_active(id), Ok((false, _))) {
                            tracker.last_applied.remove(&id);
                            self.note_loaded_color(key, None);
                        }
                        let try_mhc2 = backend == ColorBackend::Auto
                            && rc == nvapi::NVAPI_NOT_SUPPORTED
                            && d.mhc2_supported() == Some(true);
                        if try_mhc2 {
                            match self.apply_mhc2_locked(d, p, force, Some(id), &mut tracker) {
                                Ok(Some(msg)) => {
                                    out.report.used_mhc2 = true;
                                    out.report.done(msg);
                                }
                                Ok(None) => {
                                    out.report.used_mhc2 = true;
                                }
                                Err(mhc2_err) => {
                                    // MHC2 failure is a real error, never a soft post-HDR -104 note.
                                    out.other_failed = true;
                                    out.report.fail(mhc2_err);
                                }
                            }
                        } else {
                            let line = format!("{}: color \"{}\" ({err})", d.label(), p.name);
                            if rc == nvapi::NVAPI_NOT_SUPPORTED {
                                if soft_not_supported {
                                    out.report
                                        .warn(format!("{line} (post-HDR driver limitation)"));
                                } else {
                                    out.csc_not_supported_line = Some(line.clone());
                                    out.report.fail(line);
                                }
                            } else {
                                out.other_failed = true;
                                out.report.fail(line);
                            }
                        }
                    }
                }
            }
            nvapi_id_ok
            // `tracker` (`self.color_lock`) is dropped here BEFORE DDC backoff helpers acquire it.
        };

        if dither {
            if let Some(id) = nvapi_id_opt {
                out.dither_checked = true;
                match nvapi::ensure_dither_8bit_temporal(id) {
                    Ok(Some(dm)) => out.report.done(format!("{}: {dm}", d.label())),
                    Ok(None) => {}
                    Err(e) => {
                        let line = format!("{}: {e}", d.label());
                        out.dither_failed_line = Some(line.clone());
                        out.report.dithering_failed(line);
                    }
                }
            }
        }

        if gpu_only {
            return out;
        }

        // Batched DDC session: open physical monitor handle ONCE for all 6-axis + brightness writes!
        let want_six = d.def.as_ref().map(|x| x.six_axis).unwrap_or(false) && p.six_axis.is_some();
        let want_bright = p.brightness_percent.is_some();
        if want_six || want_bright {
            let mkey = monitor_key(d);
            if !self.ddc_backoff_allow(mkey) {
                let wait = self.ddc_backoff_remaining_secs(mkey);
                out.report
                    .done(format!("{}: DDC/CI cooling down ({wait}s)", d.label()));
                return out;
            }
            match d.open_ddc() {
                None => {
                    self.ddc_record_failure(mkey);
                    out.other_failed = true;
                    out.report
                        .fail(format!("{}: DDC/CI unavailable", d.label()));
                }
                Some(sess) => {
                    let mut ddc_failed = false;
                    if let (true, Some(six)) = (
                        d.def.as_ref().map(|x| x.six_axis).unwrap_or(false),
                        p.six_axis,
                    ) {
                        for (i, &raw) in six.iter().enumerate() {
                            let code = 0x59 + i as u8;
                            let v = raw.clamp(0, 255) as u32;
                            if sess.read_vcp(code).map(|(c, _)| c) == Some(v) {
                                continue;
                            }
                            if let Err(err) = sess.write_vcp(code, v) {
                                ddc_failed = true;
                                out.other_failed = true;
                                out.report.fail(format!("{}: {err}", d.label()));
                            }
                        }
                    }
                    if let Some(pct) = p.brightness_percent {
                        let (lo, hi) = Self::brightness_bounds(d);
                        let clamped_pct = pct.clamp(lo, hi);
                        if let Some((cur, max)) = sess.read_vcp(0x10) {
                            if max > 0 {
                                let want =
                                    ((max as f64) * (clamped_pct as f64) / 100.0).round() as u32;
                                if cur != want {
                                    match sess.write_vcp(0x10, want) {
                                        Ok(()) => {
                                            self.remember_sdr_brightness(mkey, clamped_pct);
                                            out.report.done(format!(
                                                "{}: brightness {clamped_pct}%",
                                                d.label()
                                            ));
                                        }
                                        Err(err) => {
                                            ddc_failed = true;
                                            out.other_failed = true;
                                            out.report.fail(format!("{}: {err}", d.label()));
                                        }
                                    }
                                } else {
                                    self.remember_sdr_brightness(mkey, clamped_pct);
                                }
                            } else {
                                ddc_failed = true;
                                out.other_failed = true;
                                out.report
                                    .fail(format!("{}: DDC brightness max is 0", d.label()));
                            }
                        } else {
                            ddc_failed = true;
                            out.other_failed = true;
                            out.report
                                .fail(format!("{}: DDC brightness read failed", d.label()));
                        }
                    }
                    if ddc_failed {
                        self.ddc_record_failure(mkey);
                    } else {
                        self.ddc_record_success(mkey);
                    }
                }
            }
        }

        out
    }

    /// Switches off what the driver reports as active and forgets the remembered colour.
    /// If the driver cannot be read or switched off, the colour stays remembered.
    /// `Ok(true)`: something was switched off.
    fn switch_off(
        &self,
        key: &str,
        active: Result<bool, String>,
        disable: impl FnOnce() -> Result<(), String>,
    ) -> Result<bool, String> {
        let active = active?;
        if active {
            disable()?;
        }
        self.note_loaded_color(key, None);
        Ok(active)
    }

    /// Disables GPU color (NVAPI + managed MHC2 profiles) across readable SDR displays
    /// and clears active profile without touching config.json.
    pub fn safe_reset(&self) -> Report {
        let mut rep = Report::default();
        let mut cleared_keys = Vec::new();
        for d in self.displays() {
            let (r, was_sdr_checked) =
                self.disable_gpu_color_tracked(&d, false, Some("sRGB Color Space Profile.icm"));
            if was_sdr_checked && !r.failed {
                cleared_keys.push(monitor_key(&d).to_string());
            }
            rep.lines.extend(r.lines);
            rep.failed |= r.failed;
            rep.warnings.extend(r.warnings);
        }
        if !rep.failed {
            if let Err(e) = self.update_state(|st| {
                st.active_profile = None;
                for k in &cleared_keys {
                    st.mhc2_color.remove(k);
                }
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
        rep
    }

    fn disable_gpu_color_inner(
        &self,
        d: &Display,
        soft_not_supported: bool,
        restore_icc: Option<&str>,
    ) -> Report {
        self.disable_gpu_color_tracked(d, soft_not_supported, restore_icc)
            .0
    }

    fn disable_gpu_color_tracked(
        &self,
        d: &Display,
        soft_not_supported: bool,
        restore_icc: Option<&str>,
    ) -> (Report, bool) {
        let mut report = Report::default();
        let Ok(mut tracker) = self.color_lock.lock() else {
            report.fail(format!("{}: internal color lock unavailable", d.label()));
            return (report, false);
        };
        if d.read_color().is_hdr_or_unknown() {
            return (report, false);
        }
        match self.clear_mhc2(d, restore_icc) {
            Ok(true) => report.done(format!("{}: MHC2 profile removed", d.label())),
            Ok(false) => {}
            Err(e) => report.fail(format!("{}: {e}", d.label())),
        }
        let Ok(id) = nvapi::display_id(&d.gdi_name) else {
            return (report, true);
        };
        let active = nvapi::query_active(id).map(|(on, _)| on);
        let mut raw_rc = 0i32;
        let disable = || {
            nvapi::disable(id).map_err(|(rc, e)| {
                raw_rc = rc;
                e
            })
        };
        match self.switch_off(monitor_key(d), active, disable) {
            Ok(true) => {
                tracker.last_applied.remove(&id);
                tracker.watch_backoff.remove(&id);
                report.done(format!("{}: GPU color off", d.label()));
            }
            Ok(false) => {
                tracker.last_applied.remove(&id);
                tracker.watch_backoff.remove(&id);
            }
            Err(e) if soft_not_supported && raw_rc == nvapi::NVAPI_NOT_SUPPORTED => {
                report.warn(format!(
                    "{}: driver refused CSC clear ({e}); continuing HDR switch",
                    d.label()
                ));
            }
            Err(e) => report.fail(format!("{}: {e}", d.label())),
        }
        (report, true)
    }

    /// Applies a profile, changing only settings that deviate from desired state.
    pub fn apply(&self, profile: &ProfileDef, force_lut: bool, reason: &str) -> Report {
        let mut changes = Report::default();
        let cfg = match self.config.read() {
            Ok(c) => c.clone(),
            Err(_) => return changes,
        };
        let displays: Vec<Display> = Display::enumerate(Some(&cfg))
            .into_iter()
            .filter(|d| {
                d.def
                    .as_ref()
                    .map(|def| profile.settings.contains_key(&def.key))
                    .unwrap_or(false)
            })
            .collect();

        let mut exited_hdr = std::collections::HashSet::<String>::new();

        // 1. SDR-phase: wait if unreadable, HDR off + readback verify, ACM/WCG + readback verify, ICC, DDC.
        for d in &displays {
            let Some(key) = d.def.as_ref().map(|x| x.key.as_str()) else {
                continue;
            };
            let Some(s) = profile.settings.get(key) else {
                continue;
            };
            let mut c = d.read_color();
            if !c.is_readable() && (s.hdr.is_some() || s.wcg.is_some()) {
                c = wait_for_color_state(
                    d,
                    |st| st.is_readable(),
                    Duration::from_millis(2500),
                    Duration::from_millis(100),
                );
            }
            let was_hdr = c.is_hdr();

            if s.hdr == Some(false) {
                if !c.is_readable() {
                    changes.fail(format!(
                        "{}: color mode unreadable, cannot turn HDR off",
                        d.label()
                    ));
                } else if was_hdr {
                    let rc = d.set_hdr(false);
                    changes.switched(rc, format!("{}: HDR off (rc={rc})", d.label()));
                    if rc == 0 {
                        // Give OLED / DisplayPort handshakes up to 5 s + settle pause before NVAPI/DDC.
                        c = wait_for_color_state(
                            d,
                            |st| st.is_readable() && !st.is_hdr(),
                            Duration::from_millis(5000),
                            Duration::from_millis(750),
                        );
                        if !c.is_readable() || c.is_hdr() {
                            changes.fail(format!(
                                "{}: HDR did not turn off (mode is now {c})",
                                d.label()
                            ));
                        } else {
                            exited_hdr.insert(key.to_string());
                        }
                    }
                }
            }

            if let Some(want_wcg) = s.wcg {
                if !c.is_readable() && s.hdr != Some(false) {
                    changes.fail(format!(
                        "{}: color mode unreadable, cannot set ACM {}",
                        d.label(),
                        if want_wcg { "on" } else { "off" }
                    ));
                } else if c.is_readable() && !c.is_hdr() && c.is_wcg_on() != want_wcg {
                    let rc = d.set_wcg(want_wcg);
                    changes.switched(
                        rc,
                        format!(
                            "{}: ACM {} (rc={rc})",
                            d.label(),
                            if want_wcg { "on" } else { "off" }
                        ),
                    );
                    if rc == 0 {
                        c = wait_for_color_state(
                            d,
                            |st| st.is_readable() && st.is_wcg_on() == want_wcg,
                            Duration::from_millis(2000),
                            Duration::from_millis(250),
                        );
                        if !c.is_readable() || c.is_wcg_on() != want_wcg {
                            changes.fail(format!(
                                "{}: ACM did not switch {} (mode is now {c})",
                                d.label(),
                                if want_wcg { "on" } else { "off" }
                            ));
                        }
                    }
                }
            }

            let managed_mhc2_expected = s.hdr != Some(true)
                && s.color_preset.as_deref().is_some_and(|n| !n.is_empty())
                && (cfg.color_backend == ColorBackend::Mhc2
                    || (cfg.color_backend == ColorBackend::Auto
                        && self.loaded_mhc2(key).is_some()));
            if !managed_mhc2_expected {
                if let Some(ref icc) = s.sdr_icc_profile {
                    if !icc.is_empty() {
                        let cur = d.read_sdr_profile();
                        if cur
                            .as_deref()
                            .map(|x| !x.eq_ignore_ascii_case(icc))
                            .unwrap_or(true)
                        {
                            let res = d.set_sdr_profile(icc);
                            let line = format!(
                                "{}: color profile {} → {icc}",
                                d.label(),
                                cur.as_deref().unwrap_or("-")
                            );
                            changes.written(line, res);
                        }
                    }
                }
            }

            // Fix Bug 1 (Brightness ping-pong): If the ColorPreset sets BrightnessPercent,
            // do NOT write Ddc["0x10"] first only to overwrite it milliseconds later!
            let preset_sets_brightness = s
                .color_preset
                .as_deref()
                .and_then(|name| cfg.find_preset(name))
                .and_then(|p| p.brightness_percent)
                .is_some();

            let ddc_sets_brightness = s
                .ddc
                .as_ref()
                .is_some_and(|m| m.keys().any(|k| parse_hex_u8(k) == Ok(0x10)));
            let restore_sdr = should_restore_sdr_brightness(
                was_hdr,
                s.hdr,
                preset_sets_brightness,
                ddc_sets_brightness,
            )
            .then(|| self.remembered_sdr_brightness(key))
            .flatten();

            let has_ddc_work =
                s.ddc.as_ref().is_some_and(|m| !m.is_empty()) || restore_sdr.is_some();
            if has_ddc_work && !c.is_hdr_or_unknown() && s.hdr != Some(true) {
                if !self.ddc_backoff_allow(key) {
                    let wait = self.ddc_backoff_remaining_secs(key);
                    changes.done(format!("{}: DDC/CI cooling down ({wait}s)", d.label()));
                } else {
                    match d.open_ddc() {
                        None => {
                            self.ddc_record_failure(key);
                            changes.fail(format!("{}: DDC/CI unavailable", d.label()));
                        }
                        Some(sess) => {
                            let mut ddc_failed = false;
                            if let Some(ref ddc_map) = s.ddc {
                                for (k, &v) in ddc_map {
                                    let Ok(code) = parse_hex_u8(k) else { continue };
                                    if code == 0x10 && preset_sets_brightness {
                                        continue;
                                    }
                                    if let Some((cur, max)) = sess.read_vcp(code) {
                                        let (target, pct_opt) = if code == 0x10 {
                                            if max == 0 {
                                                ddc_failed = true;
                                                changes.fail(format!(
                                                    "{}: DDC brightness max is 0",
                                                    d.label()
                                                ));
                                                continue;
                                            }
                                            let (c, pct) = Self::clamp_raw_brightness(d, v, max);
                                            (c, Some(pct))
                                        } else {
                                            (v, None)
                                        };
                                        if cur == target {
                                            if let Some(pct) = pct_opt {
                                                self.remember_sdr_brightness(key, pct);
                                            }
                                            continue;
                                        }
                                        let line = format!("{}: DDC {k}={target}", d.label());
                                        let res = sess.write_vcp(code, target);
                                        if res.is_ok() {
                                            if let Some(pct) = pct_opt {
                                                self.remember_sdr_brightness(key, pct);
                                            }
                                        } else {
                                            ddc_failed = true;
                                        }
                                        changes.written(line, res);
                                    } else if code == 0x10 {
                                        // Refuse un-clamped blind brightness writes when max is unreadable.
                                        ddc_failed = true;
                                        changes.fail(format!(
                                            "{}: DDC brightness read failed",
                                            d.label()
                                        ));
                                    } else {
                                        // Refuse unclamped blind DDC writes when current max is unreadable.
                                        ddc_failed = true;
                                        changes.fail(format!("{}: DDC {k} read failed", d.label()));
                                    }
                                }
                            }
                            if let Some(saved_pct) = restore_sdr {
                                let (lo, hi) = Self::brightness_bounds(d);
                                let clamped_pct = saved_pct.clamp(lo, hi);
                                if let Some((cur, max)) = sess.read_vcp(0x10) {
                                    if max > 0 {
                                        let want = ((max as f64) * (clamped_pct as f64) / 100.0)
                                            .round()
                                            as u32;
                                        if cur != want {
                                            let line = format!(
                                                "{}: brightness restored {clamped_pct}%",
                                                d.label()
                                            );
                                            let res = sess.write_vcp(0x10, want);
                                            if res.is_err() {
                                                ddc_failed = true;
                                            }
                                            changes.written(line, res);
                                        }
                                    } else {
                                        ddc_failed = true;
                                        changes.fail(format!(
                                            "{}: DDC brightness max is 0",
                                            d.label()
                                        ));
                                    }
                                } else {
                                    ddc_failed = true;
                                    changes
                                        .fail(format!("{}: DDC brightness read failed", d.label()));
                                }
                            }
                            if ddc_failed {
                                self.ddc_record_failure(key);
                            } else {
                                self.ddc_record_success(key);
                            }
                        }
                    }
                }
            }
        }

        // 2. GPU Color (disable before enabling HDR; apply preset in SDR)
        for d in &displays {
            let Some(key) = d.def.as_ref().map(|x| x.key.as_str()) else {
                continue;
            };
            let Some(s) = profile.settings.get(key) else {
                continue;
            };
            let just_left_hdr = exited_hdr.contains(key);
            changes.add(self.apply_color_for_setting(d, s, &cfg, force_lut, just_left_hdr));
        }

        // 3. Enable HDR (after GPU CSC has been cleared or warned) with readback verification.
        for d in &displays {
            let Some(key) = d.def.as_ref().map(|x| x.key.as_str()) else {
                continue;
            };
            if profile.settings.get(key).and_then(|s| s.hdr) != Some(true) {
                continue;
            }
            let mut c = d.read_color();
            if !c.is_readable() {
                c = wait_for_color_state(
                    d,
                    |st| st.is_readable(),
                    Duration::from_millis(2000),
                    Duration::from_millis(100),
                );
            }
            if !c.is_readable() {
                changes.fail(format!(
                    "{}: color mode unreadable, cannot enable HDR",
                    d.label()
                ));
            } else if !c.is_hdr() {
                if c.policy_limited() {
                    changes.fail(format!("{}: HDR is blocked by Windows policy", d.label()));
                } else if !c.hdr_supported() {
                    changes.fail(format!(
                        "{}: display does not report HDR support",
                        d.label()
                    ));
                } else {
                    let rc = d.set_hdr(true);
                    changes.switched(rc, format!("{}: HDR on (rc={rc})", d.label()));
                    if rc == 0 {
                        let after = wait_for_color_state(
                            d,
                            |st| st.is_hdr(),
                            Duration::from_millis(5000),
                            Duration::from_millis(500),
                        );
                        if !after.is_hdr() {
                            changes.fail(format!(
                                "{}: HDR did not activate (mode is now {after})",
                                d.label()
                            ));
                        }
                    }
                }
            }
        }

        // Only advance active_profile when the apply completed without hard failures.
        if !changes.failed {
            let _ = self.update_state(|st| st.active_profile = Some(profile.name.clone()));
        }

        let summary = if changes.lines.is_empty() {
            "everything already matched".to_string()
        } else {
            changes.lines.join("; ")
        };
        log_msg(&format!(
            "Profile \"{}\" applied ({reason}): {summary}",
            profile.name
        ));
        changes
    }

    fn apply_color_for_setting(
        &self,
        d: &Display,
        s: &MonitorSettings,
        cfg: &AppConfig,
        force_lut: bool,
        just_left_hdr: bool,
    ) -> Report {
        let mut report = Report::default();
        let mut mode = d.read_color();
        if !mode.is_readable()
            && (s.hdr == Some(true) || s.color_preset.as_deref().is_some_and(|n| !n.is_empty()))
        {
            mode = wait_for_color_state(
                d,
                |st| st.is_readable(),
                Duration::from_millis(2000),
                Duration::from_millis(100),
            );
        }
        if !mode.is_readable() {
            if s.hdr == Some(true) || s.color_preset.as_deref().is_some_and(|n| !n.is_empty()) {
                report.fail(format!(
                    "{}: color mode unreadable, cannot update GPU color",
                    d.label()
                ));
            }
            return report;
        }
        if mode.is_hdr() {
            return report;
        }
        let restore = s
            .sdr_icc_profile
            .as_deref()
            .filter(|x| !x.is_empty())
            .or(Some("sRGB Color Space Profile.icm"));
        if s.hdr == Some(true) {
            return self.disable_gpu_color_inner(d, true, restore);
        }
        let Some(preset_name) = s.color_preset.as_deref().filter(|n| !n.is_empty()) else {
            let key = monitor_key(d);
            match self.clear_mhc2(d, restore) {
                Ok(true) => report.done(format!("{}: MHC2 profile removed", d.label())),
                Ok(false) => {}
                Err(e) => report.fail(format!("{}: {e}", d.label())),
            }
            let loaded = self.loaded_color(key);
            if gpu_action(None, false, loaded.as_ref(), None, force_lut) == GpuAction::Disable {
                report.add(self.disable_gpu_color_inner(d, false, restore));
            }
            return report;
        };
        let Some(preset) = cfg.find_preset(preset_name) else {
            report.fail(format!(
                "{}: color preset \"{preset_name}\" is missing",
                d.label()
            ));
            return report;
        };
        if self
            .detect_osd_mode_checked(d)
            .as_deref()
            .map(|m| m.to_ascii_lowercase().starts_with("creator"))
            .unwrap_or(false)
        {
            let off = self.disable_gpu_color_inner(d, false, restore);
            report.done(format!(
                "{} is set to Creator/sRGB in its own menu: GPU color off (it would apply twice).",
                d.label()
            ));
            report.add(off);
            return report;
        }
        let first = self.apply_preset_inner(d, preset, force_lut, false, false, restore);
        let merged = if just_left_hdr && first.csc_not_supported_line.is_some() {
            // Give NVIDIA R590+/R620 pipeline extra time to settle after HDR exit and retry CSC once
            // without re-running DDC writes or turning successful DDC lines into failures.
            thread::sleep(Duration::from_millis(1500));
            let retry = self.apply_preset_inner(d, preset, true, true, true, restore);
            merge_post_hdr_retry(first, retry)
        } else {
            first.report
        };
        report.add(merged);
        report
    }

    /// Periodic GPU CSC watchdog with exponential backoff & log deduplication (fixes -104 spam!).
    pub fn color_watch(&self) -> Vec<String> {
        let mut msgs = Vec::new();
        if self.lab_active.load(Ordering::Relaxed) {
            return msgs;
        }
        let Some(profile) = self.active_profile() else {
            return msgs;
        };
        let cfg = match self.config.read() {
            Ok(c) => c.clone(),
            Err(_) => return msgs,
        };

        for d in Display::enumerate(Some(&cfg)) {
            let Some(ref def) = d.def else { continue };
            let Some(s) = profile.settings.get(&def.key) else {
                continue;
            };
            if s.hdr == Some(true) {
                continue;
            }
            let Some(ref preset_name) = s.color_preset else {
                continue;
            };
            if preset_name.is_empty() || d.read_color().is_hdr_or_unknown() {
                continue;
            }
            let Some(preset) = cfg.find_preset(preset_name) else {
                continue;
            };
            let restore = s
                .sdr_icc_profile
                .as_deref()
                .filter(|x| !x.is_empty())
                .or(Some("sRGB Color Space Profile.icm"));
            let mhc2_mode = cfg.color_backend == ColorBackend::Mhc2
                || (cfg.color_backend == ColorBackend::Auto
                    && self.loaded_mhc2(&def.key).is_some());
            let now = Instant::now();
            if mhc2_mode {
                let live_ok = self
                    .loaded_mhc2(&def.key)
                    .is_some_and(|st| Self::mhc2_matches_preset(&d, preset, &st));
                let nvapi_clear = nvapi::display_id(&d.gdi_name)
                    .ok()
                    .is_none_or(|id| matches!(nvapi::query_active(id), Ok((false, _))));
                if live_ok && nvapi_clear {
                    if let Ok(mut t) = self.color_lock.lock() {
                        t.mhc2_backoff.remove(&def.key);
                    }
                    continue;
                }
                if let Ok(t) = self.color_lock.lock() {
                    if t.mhc2_backoff
                        .get(&def.key)
                        .is_some_and(|b| now < b.next_retry)
                    {
                        continue;
                    }
                }
                if self
                    .detect_osd_mode_checked(&d)
                    .as_deref()
                    .map(|mode| mode.to_ascii_lowercase().starts_with("creator"))
                    .unwrap_or(false)
                {
                    continue;
                }
                if self.lab_active.load(Ordering::Acquire) || d.read_color().is_hdr_or_unknown() {
                    continue;
                }
                let rep = self
                    .apply_preset_inner(&d, preset, false, true, false, restore)
                    .report;
                if rep.failed {
                    let msg = rep.lines.join("; ");
                    if let Ok(mut t) = self.color_lock.lock() {
                        let entry =
                            t.mhc2_backoff
                                .entry(def.key.clone())
                                .or_insert_with(|| BackoffState {
                                    consecutive_errors: 0,
                                    next_retry: now,
                                    last_error_msg: String::new(),
                                    last_error_is_nvapi: false,
                                });
                        entry.consecutive_errors = entry.consecutive_errors.saturating_add(1);
                        let secs = match entry.consecutive_errors {
                            1 => 15,
                            2 => 45,
                            3 => 120,
                            _ => 300,
                        };
                        entry.next_retry = now + Duration::from_secs(secs);
                        if entry.last_error_msg != msg || entry.consecutive_errors == 1 {
                            entry.last_error_msg = msg.clone();
                            msgs.push(format!("{msg} (backing off)"));
                        }
                    }
                } else {
                    if let Ok(mut t) = self.color_lock.lock() {
                        t.mhc2_backoff.remove(&def.key);
                    }
                    if !rep.lines.is_empty() {
                        msgs.push(rep.lines.join("; "));
                    }
                }
                continue;
            }
            let Ok(id) = nvapi::display_id(&d.gdi_name) else {
                continue;
            };

            let m = Self::matrix_for(&d, &preset.adjust);
            let stale_mhc2 = self.loaded_mhc2(&def.key).is_some()
                || d.read_sdr_profile()
                    .is_some_and(|cur| mhc2::is_slot_for(&def.key, &cur));
            if !stale_mhc2 && nvapi::matrix_equals(nvapi::read_matrix(id).as_ref(), &m) {
                if let Ok(mut t) = self.color_lock.lock() {
                    t.watch_backoff.remove(&id);
                }
                continue;
            }

            // Respect exponential backoff if previous apply failed (e.g. -104 during standby/DRM)
            if let Ok(t) = self.color_lock.lock() {
                if let Some(b) = t.watch_backoff.get(&id) {
                    if now < b.next_retry {
                        continue;
                    }
                }
                if stale_mhc2
                    && t.mhc2_backoff
                        .get(&def.key)
                        .is_some_and(|b| now < b.next_retry)
                {
                    continue;
                }
            }

            if self
                .detect_osd_mode_checked(&d)
                .as_deref()
                .map(|mode| mode.to_ascii_lowercase().starts_with("creator"))
                .unwrap_or(false)
            {
                continue;
            }

            // When migrating away from MHC2 (e.g. backend switched to Nvapi), delegate to
            // `apply_preset_inner` so MHC2 is cleared before NVAPI CSC is written.
            if stale_mhc2 {
                if self.lab_active.load(Ordering::Acquire) || d.read_color().is_hdr_or_unknown() {
                    continue;
                }
                let rep = self
                    .apply_preset_inner(&d, preset, false, true, false, restore)
                    .report;
                if rep.failed {
                    let msg = rep.lines.join("; ");
                    if let Ok(mut t) = self.color_lock.lock() {
                        let entry =
                            t.mhc2_backoff
                                .entry(def.key.clone())
                                .or_insert_with(|| BackoffState {
                                    consecutive_errors: 0,
                                    next_retry: now,
                                    last_error_msg: String::new(),
                                    last_error_is_nvapi: false,
                                });
                        entry.consecutive_errors = entry.consecutive_errors.saturating_add(1);
                        let secs = match entry.consecutive_errors {
                            1 => 15,
                            2 => 45,
                            3 => 120,
                            _ => 300,
                        };
                        entry.next_retry = now + Duration::from_secs(secs);
                        if entry.last_error_msg != msg || entry.consecutive_errors == 1 {
                            entry.last_error_msg = msg.clone();
                            msgs.push(format!("{msg} (backing off)"));
                        }
                    }
                } else if !rep.lines.is_empty() {
                    msgs.push(rep.lines.join("; "));
                }
                continue;
            }

            // Hold color_lock and re-check lab_active + HDR mode right before writing
            // (DDC mode read above can stall for seconds while HDR/Color Lab toggled).
            let write_outcome = {
                let Ok(mut t) = self.color_lock.lock() else {
                    continue;
                };
                if self.lab_active.load(Ordering::Acquire) || d.read_color().is_hdr_or_unknown() {
                    continue;
                }
                let action = gpu_action(
                    Some(&preset.adjust),
                    false,
                    self.loaded_color(&def.key).as_ref(),
                    None,
                    false,
                );
                let res = write_gpu_color(id, &m, &preset.adjust, action);
                match res {
                    Ok(()) => {
                        t.last_applied.insert(id, preset.adjust.clone());
                        t.watch_backoff.remove(&id);
                        self.note_loaded_color(&def.key, Some(&preset.adjust));
                        Ok(())
                    }
                    Err((rc, err)) => {
                        if matches!(nvapi::query_active(id), Ok((false, _))) {
                            t.last_applied.remove(&id);
                            self.note_loaded_color(&def.key, None);
                        }
                        if cfg.color_backend == ColorBackend::Auto
                            && rc == nvapi::NVAPI_NOT_SUPPORTED
                            && d.mhc2_supported() == Some(true)
                        {
                            match self.apply_mhc2_locked(&d, preset, false, Some(id), &mut t) {
                                Ok(Some(m)) => {
                                    drop(t);
                                    if cfg.dither
                                        && !self.lab_active.load(Ordering::Acquire)
                                        && !d.read_color().is_hdr_or_unknown()
                                    {
                                        let _ = nvapi::ensure_dither_8bit_temporal(id);
                                    }
                                    msgs.push(m);
                                    continue;
                                }
                                Ok(None) => continue,
                                Err(mhc2_err) => {
                                    let entry =
                                        t.watch_backoff.entry(id).or_insert_with(|| BackoffState {
                                            consecutive_errors: 0,
                                            next_retry: now,
                                            last_error_msg: String::new(),
                                            last_error_is_nvapi: false,
                                        });
                                    entry.consecutive_errors =
                                        entry.consecutive_errors.saturating_add(1);
                                    let secs = match entry.consecutive_errors {
                                        1 => 15,
                                        2 => 45,
                                        3 => 120,
                                        _ => 300,
                                    };
                                    entry.next_retry = now + Duration::from_secs(secs);
                                    let should_log = entry.last_error_msg != mhc2_err
                                        || entry.consecutive_errors == 1;
                                    entry.last_error_msg = mhc2_err.clone();
                                    entry.last_error_is_nvapi = false;
                                    Err((mhc2_err, should_log))
                                }
                            }
                        } else {
                            let msg = format!("{}: color \"{}\" ({err})", d.label(), preset.name);
                            let mut should_log = true;
                            let entry = t.watch_backoff.entry(id).or_insert_with(|| BackoffState {
                                consecutive_errors: 0,
                                next_retry: now,
                                last_error_msg: String::new(),
                                last_error_is_nvapi: true,
                            });
                            entry.consecutive_errors = entry.consecutive_errors.saturating_add(1);
                            let secs = match entry.consecutive_errors {
                                1 => 15,
                                2 => 45,
                                3 => 120,
                                _ => 300,
                            };
                            entry.next_retry = now + Duration::from_secs(secs);
                            if entry.last_error_msg == msg && entry.consecutive_errors > 1 {
                                should_log = false;
                            } else {
                                entry.last_error_msg = msg.clone();
                            }
                            entry.last_error_is_nvapi = true;
                            Err((msg, should_log))
                        }
                    }
                }
            };
            match write_outcome {
                Ok(()) => {
                    if cfg.dither
                        && !self.lab_active.load(Ordering::Acquire)
                        && !d.read_color().is_hdr_or_unknown()
                    {
                        let _ = nvapi::ensure_dither_8bit_temporal(id);
                    }
                    msgs.push(format!("{}: color \"{}\"", d.label(), preset.name));
                }
                Err((msg, should_log)) => {
                    if should_log {
                        msgs.push(format!("{msg} (backing off)"));
                    }
                }
            }
        }

        if !msgs.is_empty() {
            log_msg(&format!("Watchdog: GPU color: {}", msgs.join("; ")));
        }
        msgs
    }

    /// Compares current display state against desired profile without changing anything.
    pub fn verify(&self, profile: &ProfileDef) -> Vec<String> {
        let mut diffs = Vec::new();
        let cfg = match self.config.read() {
            Ok(c) => c.clone(),
            Err(_) => return diffs,
        };
        for d in Display::enumerate(Some(&cfg)) {
            let Some(ref def) = d.def else { continue };
            let Some(s) = profile.settings.get(&def.key) else {
                continue;
            };
            let c = d.read_color();
            if !c.is_readable() && (s.hdr.is_some() || s.wcg.is_some()) {
                diffs.push(format!(
                    "{}: Windows color mode could not be read",
                    d.label()
                ));
            }
            if let Some(want_hdr) = s.hdr {
                if c.is_readable() && c.is_hdr() != want_hdr {
                    if want_hdr && c.policy_limited() {
                        diffs.push(format!("{}: HDR is blocked by Windows policy", d.label()));
                    } else if want_hdr && !c.hdr_supported() {
                        diffs.push(format!(
                            "{}: display does not report HDR support",
                            d.label()
                        ));
                    } else {
                        diffs.push(format!(
                            "{}: HDR is {}, should be {}",
                            d.label(),
                            if c.is_hdr() { "on" } else { "off" },
                            if want_hdr { "on" } else { "off" }
                        ));
                    }
                }
            }
            if let Some(want_wcg) = s.wcg {
                if c.is_readable() && !c.is_hdr() && c.is_wcg_on() != want_wcg {
                    diffs.push(format!(
                        "{}: ACM is {}, should be {}",
                        d.label(),
                        if c.is_wcg_on() { "on" } else { "off" },
                        if want_wcg { "on" } else { "off" }
                    ));
                }
            }
            let nvapi_state = nvapi::display_id(&d.gdi_name).ok().map(nvapi::query_active);
            let nvapi_active = matches!(nvapi_state, Some(Ok((true, _))));
            let nvapi_unreadable = matches!(nvapi_state, Some(Err(_)));
            let mhc2_active = s.hdr != Some(true)
                && s.color_preset.as_deref().is_some_and(|n| !n.is_empty())
                && self
                    .loaded_mhc2(&def.key)
                    .is_some_and(|st| Self::mhc2_matches_live(&d, &st));
            let skip_icc_check = mhc2_active
                || (s.hdr != Some(true)
                    && s.color_preset.as_deref().is_some_and(|n| !n.is_empty())
                    && cfg.color_backend == ColorBackend::Mhc2);
            if !skip_icc_check {
                if let Some(ref icc) = s.sdr_icc_profile {
                    if !icc.is_empty() {
                        let cur = d.read_sdr_profile();
                        if cur
                            .as_deref()
                            .map(|x| !x.eq_ignore_ascii_case(icc))
                            .unwrap_or(true)
                        {
                            diffs.push(format!(
                                "{}: color profile is {}, should be {icc}",
                                d.label(),
                                cur.as_deref().unwrap_or("-")
                            ));
                        }
                    }
                }
            }
            if mhc2_active && nvapi_active && s.hdr != Some(true) && !c.is_hdr_or_unknown() {
                diffs.push(format!(
                    "{}: both MHC2 and NVAPI CSC are active (double color transform)",
                    d.label()
                ));
            } else if mhc2_active
                && nvapi_unreadable
                && s.hdr != Some(true)
                && !c.is_hdr_or_unknown()
            {
                diffs.push(format!(
                    "{}: MHC2 is active but NVAPI CSC state could not be read",
                    d.label()
                ));
            } else if mhc2_active
                && cfg.color_backend == ColorBackend::Nvapi
                && s.hdr != Some(true)
                && !c.is_hdr_or_unknown()
            {
                diffs.push(format!(
                    "{}: MHC2 profile is active, backend is set to NVAPI CSC",
                    d.label()
                ));
            }
            if let Some(ref preset_name) = s.color_preset {
                if !preset_name.is_empty() && s.hdr != Some(true) && !c.is_hdr_or_unknown() {
                    if let Some(p) = cfg.find_preset(preset_name) {
                        let in_mhc2 = mhc2_active || cfg.color_backend == ColorBackend::Mhc2;
                        let matches_now = if mhc2_active {
                            !nvapi_active
                                && !nvapi_unreadable
                                && cfg.color_backend != ColorBackend::Nvapi
                                && self
                                    .loaded_mhc2(&def.key)
                                    .is_some_and(|st| Self::mhc2_matches_preset(&d, p, &st))
                        } else if cfg.color_backend == ColorBackend::Mhc2 {
                            false
                        } else {
                            Self::gpu_matches(&d, p)
                        };
                        if !matches_now
                            && !self
                                .detect_osd_mode_checked(&d)
                                .as_deref()
                                .map(|m| m.to_ascii_lowercase().starts_with("creator"))
                                .unwrap_or(false)
                        {
                            let label = if in_mhc2 {
                                "Color preset (MHC2)"
                            } else {
                                "GPU color"
                            };
                            diffs.push(format!(
                                "{}: {label} does not match \"{}\"",
                                d.label(),
                                p.name
                            ));
                        }
                    }
                }
            }
        }
        diffs
    }

    pub fn status_text(&self) -> String {
        let mut out = String::new();
        let active = self.active_profile();
        let cfg = self.config.read().map(|c| c.clone()).ok();
        out.push_str(&format!(
            "Active profile: {}\n",
            active.as_ref().map(|p| p.name.as_str()).unwrap_or("-")
        ));
        out.push_str(&format!(
            "NVIDIA driver: {}  (NVAPI: {})\n",
            nvidia_driver_version().as_deref().unwrap_or("?"),
            if nvapi::is_available() { "ok" } else { "n/a" }
        ));

        let displays = Display::enumerate(cfg.as_ref());
        for d in &displays {
            out.push('\n');
            out.push_str(&format!(
                "{}  ({}, target {})\n",
                d.label(),
                d.gdi_name,
                d.target_id
            ));
            out.push_str(&format!("  Windows color mode: {}\n", d.read_color()));
            out.push_str(&format!(
                "  Profile for apps: {}\n",
                d.read_app_profile().as_deref().unwrap_or("-")
            ));
            if let Some(ref c) = cfg {
                out.push_str(&format!("  GPU color: {}\n", self.describe_gpu_color(d, c)));
            }
            let mkey = monitor_key(d);
            if !self.ddc_backoff_allow(mkey) {
                let wait = self.ddc_backoff_remaining_secs(mkey);
                out.push_str(&format!(
                    "  Brightness: cooling down ({wait}s)   Contrast: n/a\n"
                ));
            } else if let Some(sess) = d.open_ddc() {
                let b = sess
                    .read_vcp(0x10)
                    .map(|(c, m)| format!("{c}/{m}"))
                    .unwrap_or_else(|| "n/a".into());
                let k = sess
                    .read_vcp(0x12)
                    .map(|(c, m)| format!("{c}/{m}"))
                    .unwrap_or_else(|| "n/a".into());
                out.push_str(&format!("  Brightness: {b}   Contrast: {k}\n"));
            } else {
                self.ddc_record_failure(mkey);
                out.push_str("  Brightness: n/a   Contrast: n/a\n");
            }
            if let Some(osd) = self.detect_osd_mode_checked(d) {
                out.push_str(&format!("  Monitor mode (detected via DDC): {osd}\n"));
            }
        }

        let diffs = active.as_ref().map(|p| self.verify(p)).unwrap_or_default();
        out.push('\n');
        if diffs.is_empty() {
            out.push_str("Check: everything matches the profile.\n");
        } else {
            out.push_str("Differences:\n  ");
            out.push_str(&diffs.join("\n  "));
            out.push('\n');
        }
        out
    }

    /// Strictly read-only capability scan across all connected GPUs and displays.
    /// Never writes NVAPI CSC, DDC/CI VCP values, or ICC profiles, and exposes no serials.
    pub fn probe_displays(&self) -> (Vec<GpuInfo>, Vec<DisplayProbe>) {
        let gpus = gpu_adapters();
        let cfg = self.config.read().map(|c| c.clone()).ok();
        let existing = cfg.as_ref().map(|c| c.monitors.as_slice()).unwrap_or(&[]);
        let displays = Display::enumerate(cfg.as_ref());
        let mut probes = Vec::with_capacity(displays.len());

        for d in &displays {
            let color = d.read_color();
            let edid = read_edid_info(&d.device_path);
            let mhc2 = d.mhc2_caps();
            let nvapi_status = match nvapi::display_id(&d.gdi_name) {
                Err(_) if !nvapi::is_available() => "Unavailable".into(),
                Err(e) => format!("Unavailable ({e})"),
                Ok(id) => {
                    let last_err = self.color_lock.lock().ok().and_then(|t| {
                        t.watch_backoff
                            .get(&id)
                            .filter(|b| b.last_error_is_nvapi && !b.last_error_msg.is_empty())
                            .map(|b| b.last_error_msg.clone())
                    });
                    if nvapi::circuit_tripped_for(id) {
                        match last_err {
                            Some(err) => {
                                format!(
                                    "Circuit breaker open · Set untested (read-only) · last: {err}"
                                )
                            }
                            None => "Circuit breaker open · Set untested (read-only)".to_string(),
                        }
                    } else {
                        let base = match nvapi::query_active(id) {
                            Ok((true, _)) => {
                                "Readable (active) · Set untested (read-only)".to_string()
                            }
                            Ok((false, _)) => {
                                "Readable (inactive) · Set untested (read-only)".to_string()
                            }
                            Err(e) if is_nvapi_not_supported(&e) => {
                                "Blocked (-104 NVAPI_NOT_SUPPORTED)".to_string()
                            }
                            Err(e) => format!("Error ({e})"),
                        };
                        match last_err {
                            Some(err) => format!("{base} · last: {err}"),
                            None => base,
                        }
                    }
                }
            };

            let mkey = monitor_key(d);
            let ddc = match self.ddc_backoff_check(mkey) {
                Err(secs) => DdcProbe {
                    responded: false,
                    cooling_down_secs: secs,
                    brightness: None,
                    contrast: None,
                    six_axis_codes: Vec::new(),
                },
                Ok(()) => {
                    if let Some(sess) = d.open_ddc() {
                        let pause = Duration::from_millis(20);
                        let brightness = sess.read_vcp(0x10);
                        thread::sleep(pause);
                        let contrast = sess.read_vcp(0x12);
                        let mut six_axis_codes = Vec::new();
                        for code in 0x59u8..=0x5Eu8 {
                            thread::sleep(pause);
                            if sess.read_vcp(code).is_some() {
                                six_axis_codes.push(code);
                            }
                        }
                        let responded = brightness.is_some()
                            || contrast.is_some()
                            || !six_axis_codes.is_empty();
                        if responded {
                            self.ddc_record_success(mkey);
                        } else {
                            self.ddc_record_failure(mkey);
                        }
                        DdcProbe {
                            responded,
                            cooling_down_secs: 0,
                            brightness,
                            contrast,
                            six_axis_codes,
                        }
                    } else {
                        self.ddc_record_failure(mkey);
                        DdcProbe {
                            responded: false,
                            cooling_down_secs: 0,
                            brightness: None,
                            contrast: None,
                            six_axis_codes: Vec::new(),
                        }
                    }
                }
            };

            let match_id = extract_edid_id(&d.device_path).unwrap_or_default();
            let name = d.label().to_string();
            let raw_key = if !d.friendly_name.is_empty() {
                &d.friendly_name
            } else if !match_id.is_empty() {
                &match_id
            } else {
                "display"
            };
            let suggested_key = unique_monitor_key(raw_key, existing);
            let id = if d.device_path.is_empty() {
                format!("{}:{}", d.gdi_name, d.target_id)
            } else {
                d.device_path.clone()
            };
            let suggested_six_axis = ddc.six_axis_codes.len() == 6;

            probes.push(DisplayProbe {
                id,
                key: d.def.as_ref().map(|x| x.key.clone()),
                name,
                gdi_name: d.gdi_name.clone(),
                target_id: d.target_id,
                match_id,
                mode: color.to_string(),
                bits: color.bits(),
                hdr_supported: color.hdr_supported(),
                hdr_on: color.is_hdr(),
                wcg_supported: color.wcg_supported(),
                wcg_on: color.is_wcg_on(),
                policy_limited: color.policy_limited(),
                nvapi_status,
                mhc2,
                edid,
                ddc,
                suggested_key,
                suggested_primaries: d.effective_primaries(),
                suggested_six_axis,
            });
        }
        (gpus, probes)
    }

    /// Anonymized JSON display inventory including EDID/CTA-861.3 metadata (no serial numbers).
    pub fn displays_json(&self) -> serde_json::Value {
        let cfg = self.config.read().map(|c| c.clone()).ok();
        let displays = Display::enumerate(cfg.as_ref());
        let allowed_inputs: Vec<serde_json::Value> = ALLOWED_INPUT_SOURCES
            .iter()
            .map(|(code, label)| serde_json::json!({"code": format!("0x{code:02X}"), "label": label}))
            .collect();
        let items: Vec<serde_json::Value> = displays
            .iter()
            .map(|d| {
                let key = d.def.as_ref().map(|x| x.key.as_str());
                let edid = read_edid_info(&d.device_path);
                let mode = d.read_color();
                let allow_input_switch = d.def.as_ref().is_some_and(|x| x.allow_input_switch);
                let (b_min, b_max) = Self::brightness_bounds(d);
                let gpu_color = cfg
                    .as_ref()
                    .map(|c| self.describe_gpu_color(d, c).to_string());
                let mkey = monitor_key(d);
                let brightness = if self.ddc_backoff_allow(mkey) {
                    match d.open_ddc() {
                        Some(sess) => sess
                            .read_vcp(0x10)
                            .map(|(cur, max)| serde_json::json!({"current": cur, "max": max})),
                        None => {
                            self.ddc_record_failure(mkey);
                            None
                        }
                    }
                } else {
                    None
                };
                serde_json::json!({
                    "key": key,
                    "label": d.label(),
                    "gdi_name": d.gdi_name,
                    "target_id": d.target_id,
                    "color_mode": mode.to_string(),
                    "hdr_on": mode.is_hdr(),
                    "hdr_supported": mode.hdr_supported(),
                    "hdr_user_enabled": mode.hdr_user_enabled(),
                    "wcg_on": mode.is_wcg_on(),
                    "wcg_supported": mode.wcg_supported(),
                    "wcg_user_enabled": mode.wcg_user_enabled(),
                    "policy_limited": mode.policy_limited(),
                    "mhc2_supported": d.mhc2_supported(),
                    "bits": mode.bits(),
                    "gpu_color": gpu_color,
                    "brightness": brightness,
                    "brightness_bounds": [b_min, b_max],
                    "allow_input_switch": allow_input_switch,
                    "allowed_input_sources": allowed_inputs,
                    "edid": edid,
                })
            })
            .collect();
        serde_json::json!({ "displays": items })
    }

    pub fn profiles_json(&self) -> serde_json::Value {
        let active = self.active_profile().map(|p| p.name);
        let profiles: Vec<serde_json::Value> = self
            .config
            .read()
            .map(|c| {
                c.profiles
                    .iter()
                    .map(|p| {
                        serde_json::json!({
                            "name": p.name,
                            "hotkey": p.hotkey,
                            "hdr": p.uses_hdr(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        serde_json::json!({ "active_profile": active, "profiles": profiles })
    }

    pub fn status_json(&self) -> serde_json::Value {
        let active = self.active_profile().map(|p| p.name);
        let auto_enabled = self.auto_enabled();
        let nvapi_ok = nvapi::is_available();
        let csc_breaker_tripped = nvapi::circuit_tripped();
        let driver = nvidia_driver_version();
        let displays = self.displays_json()["displays"].clone();
        let diffs = self
            .active_profile()
            .map(|p| self.verify(&p))
            .unwrap_or_default();
        let color_backend = self
            .config
            .read()
            .map(|c| c.color_backend)
            .unwrap_or_default();
        serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "active_profile": active,
            "auto_switch": auto_enabled,
            "color_backend": color_backend,
            "nvidia_driver": driver,
            "nvapi_available": nvapi_ok,
            "csc_circuit_tripped": csc_breaker_tripped,
            "displays": displays,
            "differences": diffs,
        })
    }

    pub fn learn_scan_diff(
        &self,
        monitor: &str,
        before: &str,
        after: &str,
        a: &BTreeMap<u8, (u32, u32)>,
        b: &BTreeMap<u8, (u32, u32)>,
    ) -> (String, Result<(), String>) {
        let mut out = String::new();
        let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
        let mon = crate::winutil::escape_control_chars(monitor);
        let bef = crate::winutil::escape_control_chars(before);
        let aft = crate::winutil::escape_control_chars(after);
        out.push_str(&format!("=== {ts}  {mon}: \"{bef}\" → \"{aft}\"\n"));
        let mut n = 0usize;
        for code in 0u8..=255 {
            let va = a.get(&code);
            let vb = b.get(&code);
            if va == vb {
                continue;
            }
            let sa = va
                .map(|(c, m)| format!("{c}/{m}"))
                .unwrap_or_else(|| "-".into());
            let sb = vb
                .map(|(c, m)| format!("{c}/{m}"))
                .unwrap_or_else(|| "-".into());
            out.push_str(&format!("  0x{code:02X}: {sa} → {sb}\n"));
            n += 1;
        }
        if n == 0 {
            out.push_str("  no change found\n");
        }
        out.push_str(&format!(
            "  ({} codes read before, {} after)\n",
            a.len(),
            b.len()
        ));

        let learn_path = self.paths.learn_log();
        if let Ok(meta) = std::fs::metadata(&learn_path) {
            if meta.len() >= 1024 * 1024 {
                let old = learn_path.with_file_name("learn-scans.old.txt");
                let _ = std::fs::remove_file(&old);
                let _ = std::fs::rename(&learn_path, old);
            }
        }
        let saved = OpenOptions::new()
            .create(true)
            .append(true)
            .open(learn_path)
            .and_then(|mut f| f.write_all(format!("{out}\n").as_bytes()))
            .map_err(|e| e.to_string());
        (out, saved)
    }
}

/// Polls DisplayConfig until `predicate` holds (or timeout) and returns the final mode readback.
fn wait_for_color_state<F: Fn(crate::display::DisplayColorMode) -> bool>(
    d: &Display,
    predicate: F,
    timeout: Duration,
    settle: Duration,
) -> crate::display::DisplayColorMode {
    let start = Instant::now();
    let mut last = d.read_color();
    while start.elapsed() < timeout {
        thread::sleep(Duration::from_millis(120));
        last = d.read_color();
        if predicate(last) {
            if !settle.is_zero() {
                thread::sleep(settle);
                last = d.read_color();
            }
            return last;
        }
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn plain() -> ColorAdjust {
        ColorAdjust::default()
    }

    /// Same matrix as `plain`, plus a gamma ramp.
    fn ramp(gamma: f64) -> ColorAdjust {
        ColorAdjust { gamma, ..plain() }
    }

    #[test]
    fn leaving_a_gamma_ramp_resets_it_even_with_the_same_matrix() {
        let (old, new) = (ramp(2.4), plain());
        for (matches, written) in [(true, Some(&old)), (true, None), (false, None)] {
            assert_eq!(
                gpu_action(Some(&new), matches, Some(&old), written, false),
                GpuAction::ResetThenWrite
            );
        }
    }

    #[test]
    fn the_loaded_colour_is_shared_between_processes() {
        let dir = std::env::temp_dir().join(format!("mp-test-loaded-{}", std::process::id()));
        let paths = AppPaths { dir };
        let _ = fs::remove_dir_all(&paths.dir);
        let process = || {
            let cfg = AppConfig::default_with_monitors(Vec::new());
            Engine::from_loaded(paths.clone(), Ok(cfg), Vec::new(), &[])
        };
        let (daemon, dashboard) = (process(), process());
        dashboard.note_loaded_color("m1", Some(&ramp(2.4)));
        assert_eq!(daemon.loaded_color("m1"), Some(ramp(2.4)));
        daemon.note_loaded_color("m1", None);
        assert_eq!(dashboard.loaded_color("m1"), None);
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_failed_gpu_read_keeps_the_remembered_ramp() {
        let dir = std::env::temp_dir().join(format!("mp-test-unread-{}", std::process::id()));
        let paths = AppPaths { dir };
        let _ = fs::remove_dir_all(&paths.dir);
        let cfg = AppConfig::default_with_monitors(Vec::new());
        let engine = Engine::from_loaded(paths.clone(), Ok(cfg), Vec::new(), &[]);
        engine.note_loaded_color("m1", Some(&ramp(2.4)));

        let read_error = Err("Read: error".to_string());
        let result = engine.switch_off("m1", read_error, || panic!("state unknown"));
        assert!(result.is_err());
        assert_eq!(engine.loaded_color("m1"), Some(ramp(2.4)));

        // A failed switch-off keeps it as well.
        let result = engine.switch_off("m1", Ok(true), || Err("Turn off".into()));
        assert!(result.is_err());
        assert_eq!(engine.loaded_color("m1"), Some(ramp(2.4)));

        // Only a driver that reports nothing active, or a successful switch-off, clears it.
        assert_eq!(engine.switch_off("m1", Ok(true), || Ok(())), Ok(true));
        assert_eq!(engine.loaded_color("m1"), None);
        engine.note_loaded_color("m1", Some(&ramp(2.4)));
        let result = engine.switch_off("m1", Ok(false), || panic!("nothing active"));
        assert_eq!(result, Ok(false));
        assert_eq!(engine.loaded_color("m1"), None);
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn no_preset_takes_back_the_colour_this_program_loaded() {
        for old in [plain(), ramp(2.4)] {
            assert_eq!(
                gpu_action(None, false, Some(&old), None, false),
                GpuAction::Disable
            );
        }
        // Nothing of ours is loaded: leave the colours of other tools alone.
        assert_eq!(gpu_action(None, false, None, None, true), GpuAction::Keep);
    }

    #[test]
    fn a_matching_colour_is_not_written_again() {
        let (a, b) = (plain(), ramp(2.4));
        for force in [false, true] {
            assert_eq!(
                gpu_action(Some(&a), true, None, None, force),
                GpuAction::Keep
            );
            assert_eq!(
                gpu_action(Some(&a), true, Some(&a), Some(&a), force),
                GpuAction::Keep
            );
        }
        assert_eq!(
            gpu_action(Some(&b), true, Some(&b), Some(&b), false),
            GpuAction::Keep
        );
        assert_eq!(
            gpu_action(Some(&a), false, None, None, false),
            GpuAction::Write
        );
    }

    #[test]
    fn a_gamma_ramp_is_written_unless_it_is_surely_loaded() {
        let (a, b) = (ramp(2.4), ramp(2.0));
        // Forced, new in this process, replaced by another process, other matrix.
        for (matches, loaded, written, force) in [
            (true, Some(&a), Some(&a), true),
            (true, Some(&a), None, false),
            (true, Some(&b), Some(&a), false),
            (false, Some(&a), Some(&a), false),
        ] {
            assert_eq!(
                gpu_action(Some(&a), matches, loaded, written, force),
                GpuAction::Write
            );
        }
    }

    #[test]
    fn defaults_standing_in_for_config_json_are_never_saved() {
        let dir = std::env::temp_dir().join(format!("mp-test-standin-{}", std::process::id()));
        let paths = AppPaths { dir };
        fs::create_dir_all(&paths.dir).unwrap();
        // The file is fine again by the time of saving, e.g. a lock is gone.
        fs::write(paths.config(), "{ \"Dither\": false }").unwrap();
        let engine = Engine::from_loaded(paths.clone(), Err("locked".into()), Vec::new(), &[]);
        assert_eq!(engine.config_problem().as_deref(), Some("locked"));
        assert!(engine.change_config(|c| c.dither = false).is_err());
        assert!(engine.config.read().unwrap().dither);
        assert_eq!(
            fs::read_to_string(paths.config()).unwrap(),
            "{ \"Dither\": false }"
        );
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_change_counts_only_if_it_was_saved() {
        let dir = std::env::temp_dir().join(format!("mp-test-change-{}", std::process::id()));
        let paths = AppPaths { dir };
        let _ = fs::remove_dir_all(&paths.dir);
        fs::create_dir_all(&paths.dir).unwrap();
        let cfg = AppConfig::default_with_monitors(Vec::new());
        let engine = Engine::from_loaded(paths.clone(), Ok(cfg), Vec::new(), &[]);

        engine.change_config(|c| c.dither = false).unwrap();
        assert!(!engine.config.read().unwrap().dither);
        assert!(!paths.load_config(Vec::new()).unwrap().dither);

        // A folder in the file's place cannot be read or replaced.
        fs::remove_file(paths.config()).unwrap();
        fs::create_dir(paths.config()).unwrap();
        assert!(engine.change_config(|c| c.dither = true).is_err());
        assert!(!engine.config.read().unwrap().dither);
        let _ = fs::remove_dir_all(&paths.dir);
    }

    /// An engine on an empty folder in which a folder takes the place of `blocked`, so
    /// that this file can neither be read nor written.
    fn blocked_engine(name: &str, blocked: &str) -> Engine {
        let dir = std::env::temp_dir().join(format!("mp-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(blocked)).unwrap();
        let cfg = AppConfig::default_with_monitors(Vec::new());
        Engine::from_loaded(AppPaths { dir }, Ok(cfg), Vec::new(), &[])
    }

    #[test]
    fn a_learn_scan_that_cannot_be_written_says_so() {
        let engine = blocked_engine("learn", "learn-scans.txt");
        let scan = BTreeMap::from([(0x10u8, (1u32, 100u32))]);
        let (text, saved) =
            engine.learn_scan_diff("Monitor A", "before", "after", &BTreeMap::new(), &scan);
        assert!(text.contains("0x10"));
        assert!(saved.is_err());
        let _ = fs::remove_dir_all(&engine.paths.dir);
    }

    #[test]
    fn a_switch_that_cannot_be_written_says_so() {
        let engine = blocked_engine("switch-blocked", "state.json");
        // The dashboard takes it back, the tray keeps it for as long as it runs.
        assert!(engine.save_auto_enabled(false).is_err());
        assert!(engine.auto_enabled());
        assert!(engine.set_auto_enabled(false).is_err());
        assert!(!engine.auto_enabled());
        let _ = fs::remove_dir_all(&engine.paths.dir);
    }

    #[test]
    fn a_change_keeps_what_another_process_saved() {
        let dir = std::env::temp_dir().join(format!("mp-test-two-writers-{}", std::process::id()));
        let paths = AppPaths { dir };
        let _ = fs::remove_dir_all(&paths.dir);
        let cfg = AppConfig::default_with_monitors(Vec::new());
        paths.save_config(&cfg).unwrap();
        let window = Engine::for_test(paths.clone(), cfg.clone());
        let daemon = Engine::for_test(paths.clone(), cfg);

        daemon.change_config(|c| c.auto.rules.clear()).unwrap();
        window.change_config(|c| c.dither = false).unwrap();

        let saved = paths.load_config(Vec::new()).unwrap();
        assert!(!saved.dither);
        assert!(saved.auto.rules.is_empty());
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn a_refused_change_saves_nothing() {
        let dir = std::env::temp_dir().join(format!("mp-test-refused-{}", std::process::id()));
        let paths = AppPaths { dir };
        let _ = fs::remove_dir_all(&paths.dir);
        let engine = Engine::for_test(paths.clone(), AppConfig::default_with_monitors(Vec::new()));
        let refused: Result<(), String> = engine.try_change_config(|c| {
            c.dither = false;
            Err("no".into())
        });
        assert_eq!(refused, Err("no".into()));
        assert!(engine.config.read().unwrap().dither);
        assert!(!paths.config().exists());
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn restores_sdr_brightness_only_on_hdr_exit_without_override() {
        assert!(should_restore_sdr_brightness(
            true,
            Some(false),
            false,
            false
        ));
        assert!(!should_restore_sdr_brightness(true, None, false, false));
        assert!(!should_restore_sdr_brightness(
            false,
            Some(false),
            false,
            false
        ));
        assert!(!should_restore_sdr_brightness(
            true,
            Some(true),
            false,
            false
        ));
        assert!(!should_restore_sdr_brightness(
            true,
            Some(false),
            true,
            false
        ));
        assert!(!should_restore_sdr_brightness(
            true,
            Some(false),
            false,
            true
        ));
    }

    #[test]
    fn brightness_memory_and_bounds_clamping() {
        let dir = std::env::temp_dir().join(format!("mp-test-bmem-{}", std::process::id()));
        let paths = AppPaths { dir };
        let _ = fs::remove_dir_all(&paths.dir);
        let cfg = AppConfig::default_with_monitors(Vec::new());
        let engine = Engine::for_test(paths.clone(), cfg);
        engine.remember_sdr_brightness("m1", 42);
        assert_eq!(engine.remembered_sdr_brightness("m1"), Some(42));
        engine.remember_sdr_brightness("m1", 120);
        assert_eq!(engine.remembered_sdr_brightness("m1"), Some(100));
        let reloaded = paths.load_state();
        assert_eq!(reloaded.last_brightness_sdr.get("m1"), Some(&100));

        let d = Display {
            gdi_name: r"\\.\DISPLAY1".into(),
            device_path: String::new(),
            friendly_name: "Test".into(),
            adapter: windows::Win32::Foundation::LUID::default(),
            source_id: 0,
            target_id: 0,
            edid_primaries: None,
            def: Some(MonitorDef {
                key: "m1".into(),
                name: "Test".into(),
                match_str: "TST".into(),
                primaries: None,
                six_axis: false,
                mode_signatures: Vec::new(),
                ddc_delay_ms: 50,
                brightness_min: 15,
                brightness_max: 80,
                allow_input_switch: false,
            }),
        };
        assert_eq!(Engine::clamp_raw_brightness(&d, 250, 250), (200, 80));
        assert_eq!(Engine::clamp_raw_brightness(&d, 5, 250), (38, 15));
        assert_eq!(Engine::clamp_raw_brightness(&d, 125, 250), (125, 50));

        // Prove apply_preset does NOT keep color_lock held across DDC backoff helpers.
        let src = include_str!("engine.rs");
        let ap = src
            .split("pub fn apply_preset(")
            .nth(1)
            .unwrap()
            .split("fn switch_off(")
            .next()
            .unwrap();
        let lock_open = ap.find("self.color_lock.lock()").unwrap();
        let dither_at = ap.find("if dither {").unwrap();
        let backoff_at = ap.find("self.ddc_backoff_allow(").unwrap();
        let guard_scope = ap[lock_open..dither_at].replace("\r\n", "\n");
        assert!(guard_scope.contains("\n        };"));
        assert!(dither_at < backoff_at);
        let _ = fs::remove_dir_all(&paths.dir);
    }

    #[test]
    fn merge_post_hdr_retry_keeps_done_lines_and_real_failures() {
        // Case 1: brightness succeeded, CSC returned -104 first and warned on retry -> NOT failed.
        let mut first = PresetOutcome::default();
        let stale = "Dell: color \"Natural+\" (Set: -104 (NVAPI_NOT_SUPPORTED))".to_string();
        first.csc_not_supported_line = Some(stale.clone());
        first.report.fail(stale);
        first.report.done("Dell: brightness 50%".to_string());

        let mut retry = PresetOutcome {
            csc_attempted: true,
            dither_checked: true,
            ..Default::default()
        };
        retry.report.warn(
            "Dell: color \"Natural+\" (Set: -104 (NVAPI_NOT_SUPPORTED)) (post-HDR driver limitation)"
                .to_string(),
        );

        let merged = merge_post_hdr_retry(first, retry);
        assert!(!merged.failed);
        assert_eq!(merged.warnings.len(), 1);
        assert!(merged.lines.iter().any(|l| l == "Dell: brightness 50%"));
        assert!(!merged
            .lines
            .iter()
            .any(|l| l == "Dell: color \"Natural+\" (Set: -104 (NVAPI_NOT_SUPPORTED))"));
        assert!(merged
            .lines
            .iter()
            .any(|l| l.contains("(post-HDR driver limitation)")));

        // Case 2: real DDC error on first pass must remain a hard failure.
        let mut first2 = PresetOutcome::default();
        let stale2 = "Dell: color \"Natural+\" (Set: -104 (NVAPI_NOT_SUPPORTED))".to_string();
        first2.csc_not_supported_line = Some(stale2.clone());
        first2.report.fail(stale2);
        first2.other_failed = true;
        first2.report.fail("Dell: DDC/CI unavailable".to_string());

        let mut retry2 = PresetOutcome {
            csc_attempted: true,
            ..Default::default()
        };
        retry2.report.done("Dell: color \"Natural+\"".to_string());

        let merged2 = merge_post_hdr_retry(first2, retry2);
        assert!(merged2.failed);
        assert!(merged2
            .lines
            .iter()
            .any(|l| l == "Dell: DDC/CI unavailable"));
        assert!(merged2
            .lines
            .iter()
            .any(|l| l == "Dell: color \"Natural+\""));

        // Case 3: skipped retry (e.g. DP mode flicker -> Unreadable) MUST NOT drop -104 failure.
        let mut first3 = PresetOutcome::default();
        let stale3 = "Dell: color \"Natural+\" (Set: -104 (NVAPI_NOT_SUPPORTED))".to_string();
        first3.csc_not_supported_line = Some(stale3.clone());
        first3.report.fail(stale3.clone());
        first3.report.dither_problem = Some("Dell: dithering failed".into());
        let skipped = PresetOutcome::default(); // csc_attempted = false, dither_checked = false
        let merged3 = merge_post_hdr_retry(first3, skipped);
        assert!(merged3.failed);
        assert!(merged3.lines.iter().any(|l| l == &stale3));
        assert_eq!(
            merged3.dither_problem.as_deref(),
            Some("Dell: dithering failed")
        );

        // Case 4: retry re-checked dithering and succeeded -> clears stale dither_problem.
        let mut first4 = PresetOutcome::default();
        first4.report.dither_problem = Some("Dell: dithering failed".into());
        let retry4 = PresetOutcome {
            csc_attempted: true,
            dither_checked: true,
            ..Default::default()
        };
        let merged4 = merge_post_hdr_retry(first4, retry4);
        assert!(merged4.dither_problem.is_none());
    }
}

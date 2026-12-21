//! The state of the window, its background work and the frame around the views.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Key, Modifiers, ViewportCommand};

use crate::actions::{self, Action, Live, Snapshot};
use crate::assign;
use crate::config::{AppConfig, ColorPreset, ProfileDef};
use crate::display::{DisplayProbe, GpuInfo};
use crate::engine::Report;
use crate::ipc;
use crate::jellyfin::Status;
use crate::modesig::Scan;

use super::automation::Automation;
use super::backend::{Backend, MonitorSnap};
use super::color_lab::{Lab, Pending};
use super::model::{self, LabStatus};
use super::palette::Palette;
use super::system::System;
use super::theme::{self, icon, Tokens};
use super::widgets::{self, Btn};
use super::DashboardTab;

/// How long a result or an undo line stays.
pub const SHOWN_FOR: Duration = Duration::from_secs(8);
/// The window width below which the Command Desk top bar folds onto two rows.
pub const NARROW: f32 = 780.0;

pub enum Event {
    Displays {
        monitors: Vec<MonitorSnap>,
        differences: Vec<String>,
        jellyfin: Status,
    },
    Applied {
        profile: String,
        report: Report,
    },
    InputSwitched(Result<String, String>),
    PauseFailed(String),
    Lab {
        display: String,
        status: LabStatus,
    },
    Scanned {
        ticket: u64,
        scan: Option<Scan>,
    },
    Probed {
        ticket: u64,
        gpus: Vec<GpuInfo>,
        probes: Vec<DisplayProbe>,
    },
    JellyfinTested(Status),
    Snapshot(Box<Snapshot>, bool),
    WorkerPanicked,
    Assigned {
        change: AssignChange,
        saved: Result<(), String>,
    },
}

/// A change of app assignments with what the window says afterwards.
#[derive(Debug, Clone)]
pub struct AssignChange {
    pub actions: Vec<Action>,
    /// The sentence of the undo line and how to take the change back.
    pub undo: Option<(String, Vec<Action>)>,
    pub place: Place,
}

/// Where an assignment was changed, so the result shows there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Place {
    LastApp,
    YourApps,
}

pub struct UndoLine {
    pub place: Place,
    pub text: String,
    pub actions: Vec<Action>,
    pub until: Instant,
}

/// A control the command palette asks to focus.
#[derive(Debug, Clone, PartialEq)]
pub enum Focus {
    Brightness(String),
    Compare,
    LearnScan,
    RuleTest,
}

pub struct App {
    pub backend: Arc<dyn Backend>,
    ctx: egui::Context,
    events: Receiver<Event>,
    sender: Sender<Event>,
    /// Presets for the live preview; the newest one wins.
    pub preview: Sender<(u64, String, ColorPreset)>,
    preview_gen: Arc<std::sync::atomic::AtomicU64>,
    /// The Color Lab is open, so the tray waits to re-apply the profile.
    lab_open: Arc<AtomicBool>,

    pub view: DashboardTab,
    pub cfg: AppConfig,
    pub config_problem: Option<String>,
    pub active: Option<ProfileDef>,
    pub auto: bool,
    pub autostart: bool,

    pub monitors: Vec<MonitorSnap>,
    pub loaded: bool,
    pub checking: bool,
    pub checked_at: String,
    pub differences: Vec<String>,
    pub jellyfin: Status,

    pub applying: Option<String>,
    /// A profile chosen while one was being applied; it follows.
    pub queued: Option<String>,
    /// When the last apply finished, for the closing ring.
    pub applied_at: Option<f64>,
    pub apply_errors: Vec<String>,
    pub apply_result: Option<(String, Instant)>,
    /// A failure that has no place of its own in the current view.
    pub notice: Option<(String, Instant)>,
    /// Brightness writes waiting to be flushed per display id: `(percent, due)`.
    pub brightness: std::collections::BTreeMap<String, (i32, Instant)>,

    /// The state of the tray and whether it came from a running one.
    pub snapshot: Option<(Snapshot, bool)>,
    pub undo: Option<UndoLine>,
    pub assign_error: Option<(String, AssignChange)>,
    pub focus: Option<Focus>,
    /// A profile was applied in the Color Lab: the next read tells what the display shows.
    lab_stale: bool,

    pub lab: Lab,
    pub automation: Automation,
    pub system: System,
    pub palette: Palette,

    /// Explicit theme override (`None` follows Windows). Switched instantaneously with zero flash.
    pub theme_pref: Option<egui::Theme>,
    /// Display IDs whose Command Desk EDID / 0x60 details drawer is expanded.
    pub expanded_displays: std::collections::BTreeSet<String>,
    /// Cancel signal for an active Learn VCP scan so the user is never trapped.
    pub scan_cancel: Arc<AtomicBool>,

    close_confirmed: bool,
}

/// The lab worker: only the newest preset matching the current generation is shown.
fn preview_worker(
    backend: Arc<dyn Backend>,
    ctx: egui::Context,
    done: Sender<Event>,
    gen: Arc<std::sync::atomic::AtomicU64>,
) -> Sender<(u64, String, ColorPreset)> {
    let (tx, rx) = mpsc::channel::<(u64, String, ColorPreset)>();
    thread::spawn(move || {
        while let Ok(mut next) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                next = newer;
            }
            if next.0 != gen.load(Ordering::Acquire) {
                continue;
            }
            let display = next.1.clone();
            let status = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                backend.preview(&next.1, &next.2)
            })) {
                Ok(s) => s,
                Err(_) => LabStatus::note("Preview encountered an unexpected error."),
            };
            if next.0 != gen.load(Ordering::Acquire) {
                continue;
            }
            if done.send(Event::Lab { display, status }).is_err() {
                break;
            }
            ctx.request_repaint();
        }
    });
    tx
}

impl App {
    pub fn new(
        backend: Arc<dyn Backend>,
        ctx: egui::Context,
        view: DashboardTab,
        lab_open: Arc<AtomicBool>,
    ) -> Self {
        let (sender, events) = mpsc::channel();
        let preview_gen = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let preview = preview_worker(
            Arc::clone(&backend),
            ctx.clone(),
            sender.clone(),
            Arc::clone(&preview_gen),
        );
        let cfg = backend.config();
        let mut app = Self {
            config_problem: backend.config_problem(),
            active: backend.active_profile(),
            auto: backend.auto_enabled(),
            autostart: backend.autostart(),
            view,
            automation: Automation::new(&cfg),
            system: System::new(backend.driver_version(), backend.exe_path()),
            lab: Lab::new(),
            palette: Palette::default(),
            cfg,
            backend,
            ctx,
            events,
            sender,
            preview,
            preview_gen,
            lab_open,
            monitors: Vec::new(),
            loaded: false,
            checking: false,
            checked_at: String::new(),
            differences: Vec::new(),
            jellyfin: Status {
                connected: false,
                text: "connecting…".into(),
            },
            applying: None,
            queued: None,
            applied_at: None,
            apply_errors: Vec::new(),
            apply_result: None,
            notice: None,
            brightness: std::collections::BTreeMap::new(),
            snapshot: None,
            undo: None,
            assign_error: None,
            focus: None,
            lab_stale: false,
            theme_pref: None,
            expanded_displays: std::collections::BTreeSet::new(),
            scan_cancel: Arc::new(AtomicBool::new(false)),
            close_confirmed: false,
        };
        app.refresh_displays();
        app.refresh_log();
        app.refresh_snapshot();
        app
    }

    /// Runs `job` away from the window and wakes it with the result (panic-safe).
    pub fn spawn(&self, job: impl FnOnce(&dyn Backend) -> Event + Send + 'static) {
        let backend = Arc::clone(&self.backend);
        let sender = self.sender.clone();
        let ctx = self.ctx.clone();
        thread::spawn(move || {
            let ev = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                job(backend.as_ref())
            })) {
                Ok(ev) => ev,
                Err(_) => Event::WorkerPanicked,
            };
            let _ = sender.send(ev);
            ctx.request_repaint();
        });
    }

    pub fn current_preview_gen(&self) -> u64 {
        self.preview_gen.load(Ordering::Acquire)
    }

    pub fn bump_preview_gen(&self) -> u64 {
        self.preview_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Takes over what the configuration and the state say now.
    pub fn sync(&mut self) {
        self.cfg = self.backend.config();
        self.config_problem = self.backend.config_problem();
        self.active = self.backend.active_profile();
        self.auto = self.backend.auto_enabled();
    }

    pub fn active_name(&self) -> &str {
        self.active.as_ref().map_or("-", |p| p.name.as_str())
    }

    /// The displays that are part of the configuration.
    pub fn known(&self) -> impl Iterator<Item = &MonitorSnap> {
        self.monitors.iter().filter(|m| m.key.is_some())
    }

    pub fn held_by(&self) -> Option<&str> {
        let (snapshot, _) = self.snapshot.as_ref()?;
        snapshot.live.held_by.as_deref()
    }

    pub fn paused_remaining_secs(&self) -> u64 {
        self.snapshot
            .as_ref()
            .and_then(|(s, _)| s.live.paused_remaining_secs)
            .unwrap_or(0)
    }

    pub fn tray_running(&self) -> bool {
        self.snapshot.as_ref().is_some_and(|(_, running)| *running)
    }

    pub fn theme_label(&self) -> &'static str {
        match self.theme_pref {
            Some(egui::Theme::Dark) => "Dark",
            Some(egui::Theme::Light) => "Light",
            None => "Auto",
        }
    }

    pub fn cycle_theme(&mut self) {
        self.theme_pref = match self.theme_pref {
            Some(egui::Theme::Dark) => Some(egui::Theme::Light),
            Some(egui::Theme::Light) => None,
            None => Some(egui::Theme::Dark),
        };
        theme::set_theme_pref(&self.ctx, self.theme_pref);
    }

    pub fn pause_auto(&mut self, minutes: u64) {
        let cmd = Action::PauseAuto {
            minutes: minutes.min(480),
        }
        .command();
        let sender = self.sender.clone();
        self.spawn(move |backend| {
            if let Err(e) = backend.ask_tray(&cmd) {
                let _ = sender.send(Event::PauseFailed(format!(
                    "Could not update auto-switch pause: {e}"
                )));
            }
            let (snapshot, tray) = read_snapshot(backend);
            Event::Snapshot(Box::new(snapshot), tray)
        });
    }

    pub fn safe_reset(&mut self) {
        if self.unsaved() {
            self.ask(Pending::SafeReset);
            return;
        }
        if self.applying.is_some() {
            return;
        }
        self.bump_preview_gen();
        self.brightness.clear();
        self.applying = Some("Safe reset".into());
        self.applied_at = None;
        self.apply_errors.clear();
        self.apply_result = None;
        self.spawn(|backend| {
            let report = backend.safe_reset();
            Event::Applied {
                profile: "Safe reset".into(),
                report,
            }
        });
    }

    pub fn switch_input(&mut self, id: String, code: u8) {
        if self.applying.is_some() {
            self.report_problem(
                "Wait for the profile switch to finish before switching input.".into(),
            );
            return;
        }
        let backend = Arc::clone(&self.backend);
        let sender = self.sender.clone();
        let ctx = self.ctx.clone();
        thread::spawn(move || {
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                backend.set_input_source(&id, code)
            })) {
                Ok(Ok(())) => {
                    let label = crate::display::input_source_label(code).unwrap_or("?");
                    Ok(format!("Input switched to 0x{code:02X} ({label})."))
                }
                Ok(Err(e)) => Err(e),
                Err(_) => Err("Unexpected internal error while switching input.".into()),
            };
            let _ = sender.send(Event::InputSwitched(result));
            ctx.request_repaint();
        });
    }

    pub fn refresh_displays(&mut self) {
        self.checking = true;
        self.spawn(|backend| {
            backend.reload_state();
            Event::Displays {
                monitors: backend.read_displays(),
                differences: backend.differences(),
                jellyfin: backend.jellyfin_status(),
            }
        });
    }

    /// "Check again": a new read, and old errors are gone.
    pub fn check_again(&mut self) {
        self.apply_errors.clear();
        self.apply_result = None;
        self.refresh_displays();
        self.refresh_snapshot();
    }

    pub fn refresh_log(&mut self) {
        self.system.log = self
            .backend
            .read_log()
            .map(|log| model::log_tail(&log))
            .unwrap_or_default();
    }

    pub fn refresh_snapshot(&mut self) {
        self.spawn(|backend| {
            backend.reload_config();
            let (snapshot, tray) = read_snapshot(backend);
            Event::Snapshot(Box::new(snapshot), tray)
        });
    }

    /// Unsaved changes of the Color Lab would be lost by what comes next.
    pub(super) fn unsaved(&self) -> bool {
        self.view == DashboardTab::Lab && self.lab.dirty
    }

    /// Asks before unsaved changes are lost; the view scrolls to the question.
    pub fn ask(&mut self, pending: Pending) {
        self.lab.pending = Some(pending);
        self.lab.fresh_question = true;
        self.ctx.request_repaint();
    }

    /// Switches the view; unsaved changes of the Color Lab are asked about first.
    pub fn go(&mut self, view: DashboardTab) {
        if view == self.view {
            return;
        }
        if self.unsaved() {
            self.ask(Pending::View(view));
            return;
        }
        self.enter(view);
    }

    pub fn enter(&mut self, view: DashboardTab) {
        let leaving_lab = self.view == DashboardTab::Lab && view != DashboardTab::Lab;
        if self.view == DashboardTab::Auto && view != DashboardTab::Auto {
            crate::winutil::zero_string(&mut self.automation.key);
        }
        self.view = view;
        if leaving_lab {
            self.bump_preview_gen();
            self.backend.notify("lab-end");
            self.lab_open.store(false, Ordering::Relaxed);
            self.lab.close();
        }
        match view {
            DashboardTab::Lab => {
                self.backend.notify("lab-start");
                self.lab_open.store(true, Ordering::Relaxed);
                self.sync_lab();
            }
            DashboardTab::Overview => self.refresh_displays(),
            DashboardTab::Auto => self.refresh_snapshot(),
            DashboardTab::Tools => self.refresh_log(),
        }
    }

    /// A profile chosen by hand: the rail, the top bar or the palette.
    pub fn choose_profile(&mut self, name: &str) {
        if self.unsaved() {
            self.ask(Pending::Profile(name.to_string()));
            return;
        }
        if let Some(running) = &self.applying {
            // The last choice wins; going back to the running one leaves nothing to follow.
            self.queued = (running != name).then(|| name.to_string());
            return;
        }
        if let Some(profile) = self.cfg.find_profile(name).cloned() {
            if self.lab_open.load(Ordering::Relaxed) && self.view != DashboardTab::Lab {
                self.backend.notify("lab-end");
                self.lab_open.store(false, Ordering::Relaxed);
            }
            self.lab.live_at = None;
            self.apply(profile, false, true, "window");
        }
    }

    /// `manual`: tell the tray first, so the automatic does not switch in between.
    pub fn apply(&mut self, profile: ProfileDef, force: bool, manual: bool, reason: &'static str) {
        if self.applying.is_some() {
            return;
        }
        self.bump_preview_gen();
        self.brightness.clear();
        self.applying = Some(profile.name.clone());
        self.applied_at = None;
        self.apply_errors.clear();
        self.apply_result = None;
        self.spawn(move |backend| {
            if manual {
                backend.notify(&ipc::manual_choice(&profile.name));
            }
            let report = backend.apply(&profile, force, reason);
            backend.notify("reload");
            Event::Applied {
                profile: profile.name,
                report,
            }
        });
    }

    pub fn reapply_active(&mut self, reason: &'static str) {
        if self.unsaved() {
            self.ask(Pending::Reapply(reason));
            return;
        }
        if let Some(profile) = self.backend.active_profile() {
            self.apply(profile, true, false, reason);
        }
    }

    pub fn set_auto(&mut self, on: bool) {
        match self.backend.save_auto_enabled(on) {
            Ok(()) => self.backend.notify("reload"),
            Err(e) => self.report_problem(format!("Auto switch not changed: {e}")),
        }
        self.auto = self.backend.auto_enabled();
        self.refresh_snapshot();
    }

    pub fn set_autostart(&mut self, on: bool) {
        if let Err(e) = self.backend.set_autostart(on) {
            self.report_problem(format!("Autostart not changed: {e}"));
        }
        self.autostart = self.backend.autostart();
    }

    pub fn report_problem(&mut self, words: String) {
        self.notice = Some((words, Instant::now() + SHOWN_FOR));
    }

    /// Saves a change of the configuration and tells the tray; `Err` is the message to show.
    pub fn save(&mut self, mut change: impl FnMut(&mut AppConfig)) -> Result<(), String> {
        let saved = self
            .backend
            .change_config(&mut |cfg| {
                change(cfg);
                Ok(())
            })
            .map_err(|e| format!("Not saved: {e}"));
        if saved.is_ok() {
            self.backend.notify("reload");
        }
        self.sync();
        saved
    }

    /// Changes assignments: through the tray, or in the file when none is running.
    pub fn change_assignment(&mut self, change: AssignChange) {
        self.assign_error = None;
        self.undo = None;
        self.spawn(move |backend| {
            let saved = change
                .actions
                .iter()
                .try_for_each(|action| run_assignment(backend, action));
            Event::Assigned { change, saved }
        });
    }

    fn receive(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Displays {
                    mut monitors,
                    differences,
                    jellyfin,
                } => {
                    // Preserve optimistic slider positions for displays with pending debounced writes.
                    for m in &mut monitors {
                        if let (Some((pct, _)), Some((_, max))) =
                            (self.brightness.get(&m.id), m.brightness)
                        {
                            let want = (f64::from(max) * f64::from(*pct) / 100.0).round() as u32;
                            m.brightness = Some((want, max));
                        }
                    }
                    self.expanded_displays
                        .retain(|id| monitors.iter().any(|m| &m.id == id));
                    self.monitors = monitors;
                    self.differences = differences;
                    self.jellyfin = jellyfin;
                    self.checking = false;
                    self.checked_at = chrono::Local::now().format("%H:%M").to_string();
                    self.sync();
                    let first = !self.loaded;
                    self.loaded = true;
                    let stale = std::mem::take(&mut self.lab_stale);
                    if self.view == DashboardTab::Lab {
                        if first || self.lab_monitor().is_none() {
                            self.sync_lab();
                        } else if stale && !self.lab.dirty {
                            self.show_device_status();
                        }
                    }
                }
                Event::Applied { profile, report } => self.applied(&profile, report),
                Event::InputSwitched(result) => match result {
                    Ok(msg) => self.apply_result = Some((msg, Instant::now() + SHOWN_FOR)),
                    Err(err) => self.report_problem(format!("Input switch failed: {err}")),
                },
                Event::PauseFailed(err) => self.report_problem(err),
                Event::Lab { display, status } => {
                    if self.lab.display.as_deref() == Some(display.as_str()) {
                        self.lab.status = status;
                    }
                }
                Event::Scanned { ticket, scan } => self.scanned(ticket, scan),
                Event::Probed {
                    ticket,
                    gpus,
                    probes,
                } => {
                    if ticket == self.system.probe_ticket {
                        self.system.probing = false;
                        self.system.probe_gpus = gpus;
                        self.system.probe_results = probes;
                    }
                }
                Event::JellyfinTested(status) => {
                    self.automation.message = status.text.clone();
                    self.jellyfin = status;
                }
                Event::WorkerPanicked => {
                    self.applying = None;
                    self.queued = None;
                    self.checking = false;
                    self.loaded = true;
                    if self.system.learn.scanning() {
                        self.system.learn.restart();
                    }
                    self.system.probing = false;
                    self.report_problem("A background task stopped unexpectedly.".into());
                }
                Event::Snapshot(snapshot, tray) => {
                    self.snapshot = Some((*snapshot, tray));
                    self.sync();
                }
                Event::Assigned { change, saved } => {
                    match saved {
                        Ok(()) => {
                            self.undo = change.undo.map(|(text, actions)| UndoLine {
                                place: change.place,
                                text,
                                actions,
                                until: Instant::now() + SHOWN_FOR,
                            });
                        }
                        Err(e) => {
                            let words = format!("Could not save the assignment: {e}");
                            self.assign_error = Some((words, change));
                        }
                    }
                    self.sync();
                    self.refresh_snapshot();
                }
            }
        }
    }

    fn applied(&mut self, profile: &str, report: Report) {
        self.applying = None;
        self.applied_at = Some(self.ctx.input(|i| i.time));
        let ok = !report.failed && report.dither_problem.is_none();
        if ok {
            let mut text = model::applied_sentence(profile, &report.lines);
            if !report.warnings.is_empty() {
                text = format!("{text} (warning: {})", report.warnings.join(" · "));
            }
            self.apply_result = Some((text, Instant::now() + SHOWN_FOR));
        } else {
            self.apply_errors = report.lines;
            if let Some(problem) = report.dither_problem {
                if !self.apply_errors.iter().any(|l| l.contains(&problem)) {
                    self.apply_errors.push(problem);
                }
            }
            if self.view != DashboardTab::Overview {
                let words = format!("{profile}: {}", self.apply_errors.join("  "));
                self.report_problem(words);
            }
        }
        self.sync();
        self.refresh_displays();
        self.refresh_snapshot();
        if profile != "Safe reset" && self.unsaved() {
            // The profile was written over the preview: the edit goes to the display again.
            self.show_live();
        } else if self.view == DashboardTab::Lab {
            self.sync_lab();
            self.lab_stale = true;
        }
        if let Some(next) = self.queued.take() {
            // Issue #1: never wipe errors of a failed apply or replace an open discard prompt.
            if ok && !self.unsaved() {
                self.choose_profile(&next);
            } else if ok {
                self.report_problem(format!(
                    "Queued switch to \"{next}\" was skipped because Color Lab has unsaved changes."
                ));
            } else {
                self.report_problem(format!(
                    "Queued switch to \"{next}\" was paused because \"{profile}\" failed."
                ));
            }
        }
    }

    /// Timed work: debounced writes and lines that expire.
    fn tick(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let mut wait = |until: Instant| next = Some(next.map_or(until, |n| n.min(until)));

        let due_ids: Vec<String> = self
            .brightness
            .iter()
            .filter(|(_, (_, due))| now >= *due)
            .map(|(id, _)| id.clone())
            .collect();
        for id in due_ids {
            if let Some((percent, _)) = self.brightness.remove(&id) {
                let backend = Arc::clone(&self.backend);
                thread::spawn(move || {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        backend.set_brightness(&id, percent);
                    }));
                });
            }
        }
        for (_, due) in self.brightness.values() {
            wait(*due);
        }
        if let Some(due) = self.lab.live_at {
            if now >= due {
                self.lab.live_at = None;
                self.show_live();
            } else {
                wait(due);
            }
        }
        let mut expire = |until: Option<Instant>| match until {
            Some(until) if now >= until => true,
            Some(until) => {
                wait(until);
                false
            }
            None => false,
        };
        if expire(self.apply_result.as_ref().map(|r| r.1)) {
            self.apply_result = None;
        }
        if expire(self.notice.as_ref().map(|n| n.1)) {
            self.notice = None;
        }
        if expire(self.undo.as_ref().map(|u| u.until)) {
            self.undo = None;
        }
        if expire(self.system.removed.as_ref().map(|r| r.until)) {
            self.system.removed = None;
        }
        if expire(self.system.copied.map(|c| c.1)) {
            self.system.copied = None;
        }
        if let Some(until) = next {
            ctx.request_repaint_after(until.saturating_duration_since(now));
        }
    }

    /// `true` while a text field has the keyboard.
    pub fn typing(ctx: &egui::Context) -> bool {
        ctx.memory(|m| m.focused())
            .is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some())
    }

    /// The shortcuts of SPEC section 10, taken before any widget sees the keys.
    fn keys(&mut self, ctx: &egui::Context) {
        let press =
            |modifiers: Modifiers, key: Key| ctx.input_mut(|i| i.consume_key(modifiers, key));
        if press(Modifiers::COMMAND, Key::K) {
            self.toggle_palette();
        }
        if self.palette.open {
            self.palette_keys(ctx);
            return;
        }
        for (key, view) in [
            (Key::Num1, DashboardTab::Overview),
            (Key::Num2, DashboardTab::Lab),
            (Key::Num3, DashboardTab::Auto),
            (Key::Num4, DashboardTab::Tools),
        ] {
            if press(Modifiers::COMMAND, key) {
                self.go(view);
            }
        }
        if press(Modifiers::COMMAND, Key::W) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if press(Modifiers::NONE, Key::F5) {
            match self.view {
                DashboardTab::Overview => self.check_again(),
                DashboardTab::Tools => self.refresh_log(),
                _ => {}
            }
        }
        if self.view == DashboardTab::Lab {
            self.lab_keys(ctx);
        }
    }

    /// Unsaved changes also keep the window open until the user has answered.
    fn cleanup_before_close(&mut self) {
        crate::winutil::zero_string(&mut self.automation.key);
        self.bump_preview_gen();
        self.scan_cancel.store(true, Ordering::Relaxed);
        // Best-effort non-blocking brightness flush (bounded wait) so slow DDC never freezes UI.
        let pending = std::mem::take(&mut self.brightness);
        if !pending.is_empty() {
            let handles: Vec<_> = pending
                .into_iter()
                .map(|(id, (percent, _))| {
                    let backend = Arc::clone(&self.backend);
                    thread::spawn(move || {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            backend.set_brightness(&id, percent);
                        }));
                    })
                })
                .collect();
            let _ = handles.len();
        }
    }

    fn guard_close(&mut self, ctx: &egui::Context) {
        let closing = ctx.input(|i| i.viewport().close_requested());
        if closing && !self.close_confirmed {
            if self.unsaved() {
                self.palette.open = false;
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.ask(Pending::Close);
            } else if self.system.learn.scanning() {
                // Cancel the read-only VCP scan and allow close right away.
                self.scan_cancel.store(true, Ordering::Relaxed);
                self.system.learn.restart();
                self.cleanup_before_close();
            } else if self.applying.is_some() {
                self.palette.open = false;
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.report_problem(
                    "Profile switch in progress — try closing again in a moment.".into(),
                );
            } else {
                self.cleanup_before_close();
            }
        }
    }

    pub fn close_now(&mut self) {
        self.cleanup_before_close();
        self.close_confirmed = true;
        self.ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    /// The banners every view shows.
    fn banners(&mut self, ui: &mut egui::Ui) {
        let t = Tokens::of(ui.ctx());
        if let Some(problem) = self.config_problem.clone() {
            widgets::panel(ui, |ui| {
                widgets::notice(
                    ui,
                    icon::ERROR,
                    t.danger,
                    format!("Showing default settings. Changes cannot be saved. {problem}"),
                );
            });
            ui.add_space(8.0);
        }
        if let Some((words, _)) = self.notice.clone() {
            widgets::panel(ui, |ui| {
                ui.horizontal_top(|ui| {
                    widgets::glyph(ui, icon::ERROR, 16.0, t.danger);
                    ui.vertical(|ui| {
                        widgets::text(ui, words, theme::body(), t.text);
                        if Btn::new("Dismiss").quiet().show(ui).clicked() {
                            self.notice = None;
                        }
                    });
                });
            });
            ui.add_space(8.0);
        }
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.y = 8.0;
        self.banners(ui);
        match self.view {
            DashboardTab::Overview => self.displays_view(ui),
            DashboardTab::Lab => self.color_lab_view(ui),
            DashboardTab::Auto => self.automation_view(ui),
            DashboardTab::Tools => self.system_view(ui),
        }
    }

    pub fn frame(&mut self, ctx: &egui::Context, scroll: Option<f32>) {
        self.receive();
        self.guard_close(ctx);
        self.keys(ctx);
        self.tick(ctx);

        let t = Tokens::of(ctx);
        let narrow = ctx.screen_rect().width() < NARROW;
        self.command_bar(ctx, narrow);
        self.status_footer(ctx, narrow);

        let margin = if narrow {
            egui::Margin::symmetric(14.0, 12.0)
        } else {
            egui::Margin::symmetric(22.0, 18.0)
        };
        let max_desk = match self.view {
            DashboardTab::Overview => super::shell::DESK_MAX,
            _ => 980.0,
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(t.bg))
            .show(ctx, |ui| {
                let full_rect = ui.max_rect();
                if full_rect.width() > super::shell::DESK_MAX + 2.0 {
                    let desk_left = full_rect.center().x - super::shell::DESK_MAX / 2.0;
                    let desk_right = desk_left + super::shell::DESK_MAX;
                    let p = ui.painter();
                    let stroke = egui::Stroke::new(1.0_f32, t.edge);
                    p.vline(desk_left, full_rect.y_range(), stroke);
                    p.vline(desk_right, full_rect.y_range(), stroke);
                }
                let mut area = egui::ScrollArea::vertical()
                    .id_salt(("view", self.view as u8))
                    .auto_shrink([false, false]);
                if let Some(offset) = scroll {
                    area = area.vertical_scroll_offset(offset);
                }
                area.show(ui, |ui| {
                    let avail = ui.available_width();
                    let frame_w = avail.min(super::shell::DESK_MAX);
                    let side_pad = ((avail - frame_w) / 2.0).max(0.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        if side_pad > 0.0 {
                            ui.add_space(side_pad);
                        }
                        ui.allocate_ui_with_layout(
                            egui::vec2(frame_w, 0.0),
                            egui::Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_width(frame_w);
                                egui::Frame::none().inner_margin(margin).show(ui, |ui| {
                                    let inner = ui.available_width().min(max_desk);
                                    ui.set_width(inner);
                                    self.content(ui);
                                });
                            },
                        );
                    });
                });
            });
        self.palette_overlay(ctx);
    }

    /// Nothing is being read or applied, so a screenshot shows a finished window.
    pub fn settled(&self) -> bool {
        self.loaded && !self.checking && self.applying.is_none() && self.snapshot.is_some()
    }
}

/// What the tray knows; without one, what the configuration says.
fn read_snapshot(backend: &dyn Backend) -> (Snapshot, bool) {
    let from_tray = backend
        .ask_tray(ipc::SNAPSHOT)
        .ok()
        .and_then(|json| serde_json::from_str::<Snapshot>(&json).ok());
    match from_tray {
        Some(snapshot) => (snapshot, true),
        None => {
            let active = backend.active_profile().map(|p| p.name);
            let snapshot = actions::snapshot(
                &backend.config(),
                active,
                backend.auto_enabled(),
                Live::default(),
            );
            (snapshot, false)
        }
    }
}

fn run_assignment(backend: &dyn Backend, action: &Action) -> Result<(), String> {
    match backend.ask_tray(&action.command()) {
        Ok(_) => {
            backend.reload_config();
            Ok(())
        }
        Err(e) if e == ipc::NOT_RUNNING => backend.change_config(&mut |cfg| match action {
            Action::Assign { app, profile } => assign::assign(cfg, app, profile).map(|_| ()),
            Action::Unassign { app } => assign::unassign(cfg, app).map(|_| ()),
            Action::SetHold { app, on } => assign::set_hold(cfg, app, *on),
            Action::Apply { .. } | Action::SetAuto { .. } | Action::PauseAuto { .. } => {
                Err("This needs the tray app.".into())
            }
        }),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui::{pos2, vec2, Galley, RawInput, Rect, Shape, Theme};

    use super::*;
    use crate::config::{PROFILE_DESKTOP, PROFILE_HDR, PROFILE_VIVID};
    use crate::ui::demo::{DemoBackend, SCENES};
    use crate::ui::learn::Step;
    use crate::ui::palette::Run;

    const VIEWS: [DashboardTab; 4] = [
        DashboardTab::Overview,
        DashboardTab::Lab,
        DashboardTab::Auto,
        DashboardTab::Tools,
    ];

    fn window(scene: &str, view: DashboardTab) -> App {
        window_on(Arc::new(DemoBackend::new(scene)), view)
    }

    fn window_on(backend: Arc<DemoBackend>, view: DashboardTab) -> App {
        let ctx = egui::Context::default();
        theme::install(&ctx, Some(Theme::Dark));
        let mut app = App::new(backend, ctx, view, Arc::new(AtomicBool::new(false)));
        wait(&mut app, App::settled);
        app
    }

    /// Takes the results of the background work until `done`.
    fn wait(app: &mut App, done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        loop {
            app.receive();
            if done(app) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "never finished");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn open_in_color_lab_takes_the_display_that_was_asked_for() {
        let mut app = window("diff", DashboardTab::Overview);
        app.open_in_lab("demo-b");
        assert_eq!(app.view, DashboardTab::Lab);
        assert_eq!(app.lab_monitor().unwrap().name, "Demo TV 55");
        // The order of the displays may change between two reads.
        app.monitors.reverse();
        assert_eq!(app.lab_monitor().unwrap().name, "Demo TV 55");
        app.enter(DashboardTab::Overview);
        app.open_in_lab("demo-a");
        assert_eq!(app.lab_monitor().unwrap().name, "Demo Panel 27");
    }

    /// Moves a slider, as a person would.
    fn edit(app: &mut App) {
        app.lab.work.adjust.saturation = 1.3;
        app.changed();
    }

    fn kept(app: &App) -> bool {
        app.lab.dirty && app.lab.work.adjust.saturation == 1.3
    }

    #[test]
    fn unsaved_color_changes_are_asked_about_before_anything_applies() {
        for (run, reason) in [
            (Run::Reapply, "window"),
            (Run::FixDifferences, "window fix"),
        ] {
            let mut app = window("diff", DashboardTab::Lab);
            edit(&mut app);
            let ctx = app.ctx.clone();
            app.run(&ctx, run);
            assert_eq!(app.lab.pending, Some(Pending::Reapply(reason)));
            assert!(app.applying.is_none() && app.view == DashboardTab::Lab);
            assert!(kept(&app));
            app.discard();
            assert!(app.applying.is_some());
            assert_eq!(app.view, DashboardTab::Overview);
        }
        let mut app = window("diff", DashboardTab::Lab);
        edit(&mut app);
        app.reapply_active("System");
        app.choose_profile(PROFILE_DESKTOP);
        app.sync_lab();
        assert!(app.applying.is_none() && kept(&app));
        assert_eq!(
            app.lab.pending,
            Some(Pending::Profile(PROFILE_DESKTOP.into()))
        );
    }

    #[test]
    fn an_apply_that_ends_while_sliders_move_keeps_the_changes() {
        let demo = Arc::new(DemoBackend::new("default"));
        let mut app = window_on(Arc::clone(&demo), DashboardTab::Lab);
        app.choose_profile(PROFILE_DESKTOP);
        assert!(app.applying.is_some());
        edit(&mut app);
        app.lab.live_at = None;
        demo.touched.lock().unwrap().clear();
        wait(&mut app, |a| a.applying.is_none() && !a.checking);
        assert!(kept(&app));
        // The profile just written is on the display; the edit goes there again.
        wait(&mut app, |_| touched(&demo, "preview", "demo-a"));
    }

    fn touched(demo: &DemoBackend, what: &str, id: &str) -> bool {
        let list = demo.touched.lock().unwrap();
        list.iter().any(|(w, i)| *w == what && i == id)
    }

    #[test]
    fn two_equal_monitors_are_told_apart_by_their_device() {
        let demo = Arc::new(DemoBackend::new("default"));
        let mut app = window_on(Arc::clone(&demo), DashboardTab::Overview);
        app.monitors[1].key = app.monitors[0].key.clone();
        app.monitors[1].name = app.monitors[0].name.clone();
        let second = app.monitors[1].id.clone();

        app.open_in_lab(&second);
        assert_eq!(app.lab_monitor().unwrap().id, second);
        // The test pattern of the Color Lab goes to the screen of the chosen display.
        assert_eq!(
            app.lab_monitor().unwrap().gdi_name,
            app.monitors[1].gdi_name
        );
        app.show_live();
        wait(&mut app, |_| touched(&demo, "preview", &second));
        assert!(!touched(&demo, "preview", &app.monitors[0].id));
        let first = app.monitors[0].id.clone();
        app.select_lab_display(&first);
        app.select_lab_display(&second);
        assert_eq!(app.lab_monitor().unwrap().id, second);

        app.enter(DashboardTab::Tools);
        draw(&mut app, 980.0);
        app.choose_learn_display(&second);
        draw(&mut app, 980.0);
        app.system.learn.before = "Standard".into();
        app.start_scan(1);
        wait(&mut app, |a| a.system.learn.step == Step::WaitChange);
        assert!(touched(&demo, "scan", &second));
        assert!(!touched(&demo, "scan", &first));

        assert_ne!(
            model::display_label(&app.monitors, &app.monitors[0]),
            model::display_label(&app.monitors, &app.monitors[1])
        );
    }

    #[test]
    fn a_profile_chosen_while_another_is_applied_follows_it() {
        let mut app = window("default", DashboardTab::Overview);
        app.choose_profile(PROFILE_DESKTOP);
        app.choose_profile(PROFILE_HDR);
        assert_eq!(app.queued.as_deref(), Some(PROFILE_HDR));
        wait(&mut app, |a| a.applying.is_none() && a.queued.is_none());
        assert_eq!(app.active_name(), PROFILE_HDR);
        // Back to the one being applied: nothing is left to follow.
        app.choose_profile(PROFILE_DESKTOP);
        app.choose_profile(PROFILE_VIVID);
        app.choose_profile(PROFILE_DESKTOP);
        assert_eq!(app.queued, None);
        wait(&mut app, |a| a.applying.is_none());
        assert_eq!(app.active_name(), PROFILE_DESKTOP);
    }

    #[test]
    fn the_color_lab_names_the_gpu_color_of_the_profile_just_applied() {
        let mut app = window("default", DashboardTab::Lab);
        let before = app.lab.status.shown(false);
        app.choose_profile(PROFILE_DESKTOP);
        wait(&mut app, |a| a.applying.is_none() && !a.checking);
        let shown = app.lab.status.shown(false);
        let monitor = app.lab_monitor().unwrap();
        assert_eq!(shown, format!("{}: {}", monitor.name, monitor.gpu));
        assert_ne!(shown, before);
    }

    #[test]
    fn a_learn_scan_ends_with_a_saved_signature_only_if_it_was_saved() {
        let mut app = window("default", DashboardTab::Tools);
        draw(&mut app, 980.0);
        app.system.learn.before = "Standard".into();
        app.start_scan(1);
        wait(&mut app, |a| a.system.learn.step == Step::WaitChange);
        app.system.learn.after = "Movie".into();
        app.start_scan(2);
        wait(&mut app, |a| a.system.learn.step == Step::WaitReturn);
        app.start_scan(3);
        wait(&mut app, |a| a.system.learn.step == Step::Found);

        app.system.learn.after = "standard".into();
        app.save_detection();
        assert!(matches!(app.system.learn.step, Step::SaveFailed(_)));

        app.system.learn.after = "Movie".into();
        app.save_detection();
        assert_eq!(app.system.learn.step, Step::Saved);
        let modes: Vec<&str> = app.cfg.monitors[0]
            .mode_signatures
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(modes, ["Standard", "Movie"]);
    }

    #[test]
    fn an_assignment_works_with_and_without_the_tray_and_can_be_undone() {
        for scene in ["default", "no-tray"] {
            let mut app = window(scene, DashboardTab::Auto);
            let change = crate::ui::automation::assign_change(
                &app.cfg,
                "viewer.exe",
                PROFILE_VIVID,
                Place::LastApp,
            );
            app.change_assignment(change);
            wait(&mut app, |a| a.undo.is_some());
            assert!(assign::assigned_rule(&app.cfg, "viewer.exe").is_some());
            let undo = app.undo.take().unwrap();
            app.change_assignment(AssignChange {
                actions: undo.actions,
                undo: None,
                place: undo.place,
            });
            wait(&mut app, |a| {
                assign::assigned_rule(&a.cfg, "viewer.exe").is_none()
            });
            assert!(app.assign_error.is_none(), "{scene}");
        }
    }

    /// One frame without a window.
    fn draw(app: &mut App, width: f32) {
        frame(app, vec2(width, 720.0), None);
    }

    /// One frame and the texts that can be seen in it.
    fn frame(app: &mut App, size: egui::Vec2, scroll: Option<f32>) -> Vec<Arc<Galley>> {
        fn texts(shape: &Shape, clip: Rect, into: &mut Vec<Arc<Galley>>) {
            match shape {
                Shape::Vec(list) => list.iter().for_each(|s| texts(s, clip, into)),
                Shape::Text(text) if clip.intersects(shape.visual_bounding_rect()) => {
                    into.push(text.galley.clone());
                }
                _ => {}
            }
        }
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), size)),
            ..Default::default()
        };
        let ctx = app.ctx.clone();
        let output = ctx.run(input, |ctx| app.frame(ctx, scroll));
        let mut seen = Vec::new();
        for clipped in &output.shapes {
            texts(&clipped.shape, clipped.clip_rect, &mut seen);
        }
        seen
    }

    fn find<'a>(seen: &'a [Arc<Galley>], words: &str) -> Option<&'a Arc<Galley>> {
        seen.iter().find(|g| g.text().contains(words))
    }

    #[test]
    fn the_discard_question_is_seen_from_the_bottom_of_the_color_lab() {
        let mut app = window("default", DashboardTab::Lab);
        let size = vec2(520.0, 480.0);
        frame(&mut app, size, None);
        frame(&mut app, size, Some(5000.0));
        let bottom = frame(&mut app, size, None);
        assert!(find(&bottom, "Use in profiles").is_some());
        assert!(find(&bottom, "Reset to sRGB").is_none());
        edit(&mut app);
        app.choose_profile(PROFILE_DESKTOP);
        let seen = (0..90).map(|_| frame(&mut app, size, None)).last().unwrap();
        assert!(find(&seen, "Discard unsaved changes").is_some());
        // Scrolled away and asked again: it comes back.
        frame(&mut app, size, Some(5000.0));
        app.choose_profile(PROFILE_VIVID);
        let seen = (0..90).map(|_| frame(&mut app, size, None)).last().unwrap();
        assert!(find(&seen, "Discard unsaved changes").is_some());
    }

    #[test]
    fn long_names_stay_readable() {
        let mut app = window("default", DashboardTab::Overview);
        let long = "Demo Panel with a very long marketing name 27 inch Ultra Wide Edition";
        app.monitors[0].name = long.into();
        for width in [980.0, 520.0] {
            frame(&mut app, vec2(width, 720.0), None);
            let seen = frame(&mut app, vec2(width, 720.0), None);
            let name = find(&seen, "Demo Panel with").unwrap();
            assert!(name.elided, "{width}");
            assert!(find(&seen, "10-bit").is_some(), "{width}");
        }
        // A profile name that does not fit one line of the rail takes two.
        let seen = frame(&mut app, vec2(980.0, 720.0), None);
        let profile = find(&seen, PROFILE_HDR).unwrap();
        assert!(!profile.elided);
        assert_eq!(profile.rows.len(), 2);
    }

    #[test]
    fn every_view_draws_in_every_scene_wide_narrow_and_with_the_palette() {
        for scene in SCENES {
            for theme in [Theme::Light, Theme::Dark] {
                for view in VIEWS {
                    let mut app = window(scene, view);
                    theme::install(&app.ctx, Some(theme));
                    for width in [980.0, 520.0] {
                        draw(&mut app, width);
                        draw(&mut app, width);
                    }
                    app.toggle_palette();
                    draw(&mut app, 520.0);
                    draw(&mut app, 520.0);
                    assert_eq!(app.view, view, "{scene}");
                }
            }
        }
    }
}

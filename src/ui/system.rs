//! The System view: startup, maintenance, the monitor learn scan, MCP, activity and about.

use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Ui};

use crate::config::{ColorBackend, ModeSignature};
use crate::modesig::{self, Scan};

use super::app::{App, Event, Focus, SHOWN_FOR};
use super::backend::FileKind;
use super::backend::MonitorSnap;
use super::displays::view_header;
use super::learn::{Learn, Step};
use super::model::{self, LogLevel};
use super::theme::{self, icon};
use super::widgets::{self, Btn, Ring};

const MCP_COMMAND: &str = "Colorway.exe --mcp";
const MCP_TEXT: &str = "Colorway can run as a local MCP server over standard input and output \
    (8 tools: get_status, get_display_info, list_profiles, apply_profile, set_auto_switch, \
    pause_auto, assign_app, remove_assignment). Raw monitor commands, input switches, window \
    titles, program paths, media titles and EDID serial numbers are never exposed. The tray \
    app must be running.";
const SAME_NAMES: &str = "The two modes need different names.";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Copied {
    Command,
    Config,
}

/// A removed detection signature, for the undo line.
pub struct Removed {
    key: String,
    signatures: Vec<ModeSignature>,
    pub until: Instant,
}

/// The display of the learn scan.
#[derive(Clone)]
struct Target {
    id: String,
    key: String,
    name: String,
}

fn target_of(monitors: &[MonitorSnap], m: &MonitorSnap) -> Option<Target> {
    Some(Target {
        id: m.id.clone(),
        key: m.key.clone()?,
        name: model::display_label(monitors, m),
    })
}

pub struct System {
    /// The last lines of the log, newest first.
    pub log: Vec<String>,
    pub removed: Option<Removed>,
    pub copied: Option<(Copied, Instant)>,
    pub learn: Learn,
    target: Option<Target>,
    /// Why "Remove detection" or its undo did not work.
    problem: Option<String>,
    backend_problem: Option<String>,
    pub(super) driver: Option<String>,
    exe_path: String,
}

impl System {
    pub fn new(driver: Option<String>, exe_path: String) -> Self {
        Self {
            log: Vec::new(),
            removed: None,
            copied: None,
            learn: Learn::default(),
            target: None,
            problem: None,
            backend_problem: None,
            driver,
            exe_path,
        }
    }
}

impl App {
    pub fn reload_configuration(&mut self) {
        self.backend.reload_config();
        self.backend.notify("reload");
        self.sync();
        self.refresh_displays();
        self.refresh_snapshot();
        self.refresh_log();
    }

    pub fn copy_mcp(&mut self, ctx: &egui::Context, what: Copied) {
        let text = match what {
            Copied::Command => MCP_COMMAND.to_string(),
            Copied::Config => model::client_config(&self.system.exe_path),
        };
        self.backend.copy(ctx, &text);
        self.system.copied = Some((what, Instant::now() + Duration::from_secs(2)));
    }

    fn target(&self, id: &str) -> Option<Target> {
        let found = self.known().find(|m| m.id == id)?;
        target_of(&self.monitors, found)
    }

    /// Keeps the chosen display; picks the first known one while no scan is under way.
    fn learn_target(&mut self) -> Option<Target> {
        let chosen = self.system.target.as_ref();
        if let Some(found) = chosen.and_then(|t| self.target(&t.id)) {
            self.system.target = Some(found);
        } else if self.system.learn.step == Step::Idle {
            let first = self.known().next();
            self.system.target = first.and_then(|m| target_of(&self.monitors, m));
        }
        self.system.target.clone()
    }

    /// Another display for the learn scan, which then starts over.
    pub fn choose_learn_display(&mut self, id: &str) {
        if let Some(target) = self.target(id) {
            self.system.target = Some(target);
            self.system.learn.restart();
        }
    }

    pub fn start_scan(&mut self, step: u8) {
        let Some(target) = self.system.target.clone() else {
            return;
        };
        self.scan_cancel
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let cancel = std::sync::Arc::clone(&self.scan_cancel);
        let ticket = self.system.learn.start(step);
        self.spawn(move |backend| Event::Scanned {
            ticket,
            scan: backend.scan_cancelable(&target.id, Some(cancel.as_ref())),
        });
    }

    /// The result of a learn scan. After the second one the notes are written.
    pub fn scanned(&mut self, ticket: u64, scan: Option<Scan>) {
        if !self.system.learn.scanned(ticket, scan) {
            return;
        }
        let Some(target) = self.system.target.clone() else {
            return;
        };
        let (before, after) = self.system.learn.names();
        let (a, b) = self.system.learn.scans();
        let (text, written) = self
            .backend
            .write_scan_notes(&target.name, &before, &after, a, b);
        let result = match &written {
            Ok(()) => "saved".to_string(),
            Err(e) => format!("saving failed: {e}"),
        };
        self.backend.log(&format!(
            "Learn scan {}: \"{before}\" → \"{after}\" {result}",
            target.name
        ));
        self.system.learn.notes_written(text, written);
        self.refresh_log();
    }

    pub fn save_detection(&mut self) {
        let Some(target) = self.system.target.clone() else {
            return;
        };
        let (before, after) = self.system.learn.names();
        let codes = self.system.learn.codes.clone();
        let saved = self.backend.change_config(&mut |cfg| {
            modesig::save_signature(cfg, &target.key, &before, &after, &codes).map(|_| ())
        });
        if saved.is_ok() {
            self.backend.notify("reload");
            self.system.removed = None;
        }
        self.system.learn.saved(saved);
        self.sync();
        self.refresh_displays();
    }

    fn remove_detection(&mut self, key: &str) {
        let mut taken = Vec::new();
        let removed = self.backend.change_config(&mut |cfg| {
            taken = modesig::remove_signatures(cfg, key)?;
            Ok(())
        });
        match removed {
            Ok(()) => {
                self.backend.notify("reload");
                self.system.problem = None;
                self.system.removed = Some(Removed {
                    key: key.to_string(),
                    signatures: taken,
                    until: Instant::now() + SHOWN_FOR,
                });
            }
            Err(e) => self.system.problem = Some(format!("Not saved: {e}")),
        }
        self.sync();
        self.refresh_displays();
    }

    fn restore_detection(&mut self) {
        let Some(removed) = self.system.removed.take() else {
            return;
        };
        let restored = self.backend.change_config(&mut |cfg| {
            modesig::restore_signatures(cfg, &removed.key, removed.signatures.clone())
        });
        match restored {
            Ok(()) => {
                self.backend.notify("reload");
                self.system.problem = None;
            }
            Err(e) => self.system.problem = Some(format!("Not saved: {e}")),
        }
        self.sync();
        self.refresh_displays();
    }

    fn startup(&mut self, ui: &mut Ui) {
        widgets::panel(ui, |ui| {
            widgets::heading(ui, "Startup & Color Backend");
            if widgets::toggle(ui, self.autostart, "Start with Windows").clicked() {
                self.set_autostart(!self.autostart);
            }
            widgets::caption(ui, "Starts quietly in the tray");
            ui.add_space(6.0);
            widgets::hairline(ui);
            ui.add_space(4.0);
            let current = self.cfg.color_backend;
            let mut chosen = None;
            widgets::split_row(
                ui,
                |ui| {
                    ui.vertical(|ui| {
                        widgets::text(
                            ui,
                            "Color backend",
                            theme::strong(),
                            widgets::tokens(ui).text,
                        );
                        widgets::caption(
                            ui,
                            "Auto tries NVAPI first and switches to Windows MHC2 ICC profiles on \
                             driver error -104 (R590+/R620).",
                        );
                    });
                },
                |ui| {
                    widgets::picker(ui, "color-backend", current.label(), 200.0, |ui| {
                        for opt in [ColorBackend::Auto, ColorBackend::Nvapi, ColorBackend::Mhc2] {
                            if ui.selectable_label(current == opt, opt.label()).clicked() {
                                chosen = Some(opt);
                            }
                        }
                    });
                },
            );
            if let Some(next) = chosen {
                if next != current {
                    match self.backend.change_config(&mut |cfg| {
                        cfg.color_backend = next;
                        Ok(())
                    }) {
                        Ok(()) => {
                            self.backend.notify("reload");
                            self.system.backend_problem = None;
                            self.sync();
                            self.reapply_active("color backend changed");
                        }
                        Err(e) => {
                            self.system.backend_problem = Some(format!("Not saved: {e}"));
                        }
                    }
                }
            }
            if let Some(problem) = &self.system.backend_problem {
                widgets::error(ui, problem.clone());
            }
        });
    }

    fn maintenance(&mut self, ui: &mut Ui) {
        widgets::panel(ui, |ui| {
            widgets::heading(ui, "Maintenance");
            ui.horizontal_wrapped(|ui| {
                let reapply = Btn::new("Re-apply active profile")
                    .icon(icon::REFRESH)
                    .enabled_if(self.applying.is_none(), "A profile is being applied")
                    .show(ui);
                if reapply.clicked() {
                    self.reapply_active("System");
                }
                if Btn::new("Reload configuration").show(ui).clicked() {
                    self.reload_configuration();
                }
                for (words, file) in [
                    ("Open config file", FileKind::Config),
                    ("Open log file", FileKind::Log),
                    ("Open scan notes", FileKind::ScanNotes),
                ] {
                    if Btn::new(words).icon(icon::OPEN_FILE).show(ui).clicked() {
                        self.backend.open(file);
                    }
                }
            });
            ui.add_space(6.0);
            widgets::hairline(ui);
            ui.add_space(4.0);
            widgets::split_row(
                ui,
                |ui| {
                    ui.vertical(|ui| {
                        widgets::text(
                            ui,
                            "Emergency recovery (Safe reset)",
                            theme::strong(),
                            widgets::tokens(ui).text,
                        );
                        widgets::caption(
                            ui,
                            "Turns GPU color off on readable SDR displays and clears the active \
                             profile without modifying config.json.",
                        );
                    });
                },
                |ui| {
                    let reset = Btn::new("Safe reset")
                        .icon(icon::WARNING)
                        .enabled_if(self.applying.is_none(), "A profile is being applied")
                        .show(ui);
                    if reset.clicked() {
                        self.safe_reset();
                    }
                },
            );
            if self.applying.is_some() {
                ui.horizontal(|ui| {
                    widgets::spinner(ui);
                    widgets::caption(ui, "Applying…");
                });
            } else if let Some((words, _)) = &self.apply_result {
                widgets::caption(ui, words.clone());
            }
        });
    }

    /// Takes the focus if "Start monitor learn scan" asked for it.
    fn wants_learn_focus(&mut self, response: &egui::Response) {
        if self.focus == Some(Focus::LearnScan) {
            response.request_focus();
            response.scroll_to_me(Some(Align::Center));
            self.focus = None;
        }
    }

    fn learn_idle(&mut self, ui: &mut Ui, target: &Target) {
        let width = ui.available_width().min(320.0);
        widgets::field(
            ui,
            "Current OSD mode (e.g. Standard)",
            &mut self.system.learn.before,
            width,
            "",
            false,
        );
        let start = Btn::new("1. Start scan").primary().show(ui);
        self.wants_learn_focus(&start);
        if start.clicked() {
            self.start_scan(1);
        }
        let modes: Vec<String> = self
            .cfg
            .monitors
            .iter()
            .find(|m| m.key == target.key)
            .map(|m| m.mode_signatures.iter().map(|s| s.name.clone()).collect())
            .unwrap_or_default();
        if !modes.is_empty() {
            ui.horizontal_wrapped(|ui| {
                widgets::caption(ui, format!("Detection saved for: {}", modes.join(", ")));
                if Btn::new("Remove detection")
                    .quiet()
                    .icon(icon::DELETE)
                    .show(ui)
                    .clicked()
                {
                    self.remove_detection(&target.key);
                }
            });
        }
    }

    fn learn_wait_change(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        let words = format!(
            "{} codes read. Now switch the monitor to the other mode in its own menu.",
            self.system.learn.first_count()
        );
        widgets::text(ui, words, theme::body(), t.text);
        let width = ui.available_width().min(320.0);
        widgets::field(
            ui,
            "New OSD mode (e.g. Creator)",
            &mut self.system.learn.after,
            width,
            "",
            false,
        );
        widgets::caption(
            ui,
            "A mode whose name starts with “Creator” pauses GPU color.",
        );
        let (before, after) = self.system.learn.names();
        let same = before.eq_ignore_ascii_case(&after);
        if same {
            widgets::error(ui, SAME_NAMES);
        }
        ui.horizontal_wrapped(|ui| {
            let start = Btn::new("2. Start scan")
                .primary()
                .enabled_if(!same, SAME_NAMES)
                .show(ui);
            self.wants_learn_focus(&start);
            if start.clicked() {
                self.start_scan(2);
            }
            if Btn::new("New scan").quiet().show(ui).clicked() {
                self.system.learn.restart();
            }
        });
    }

    fn learn_wait_return(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        match &self.system.learn.notes_error {
            None => widgets::notice(ui, icon::CHECK, t.text, "Saved to learn-scans.txt"),
            Some(e) => widgets::notice(
                ui,
                icon::ERROR,
                t.danger,
                format!("Could not write learn-scans.txt: {e}"),
            ),
        }
        egui::Frame::none()
            .fill(t.bg)
            .rounding(theme::RADIUS)
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt("learn-notes")
                    .max_height(160.0)
                    .show(ui, |ui| {
                        widgets::text(
                            ui,
                            self.system.learn.notes.trim_end(),
                            theme::number(),
                            t.muted,
                        );
                    });
            });
        let (before, _) = self.system.learn.names();
        widgets::text(
            ui,
            format!("To detect the mode later, switch the monitor back to {before}."),
            theme::body(),
            t.text,
        );
        ui.horizontal_wrapped(|ui| {
            let start = Btn::new("3. Start scan").primary().show(ui);
            self.wants_learn_focus(&start);
            if start.clicked() {
                self.start_scan(3);
            }
            if Btn::new("New scan").quiet().show(ui).clicked() {
                self.system.learn.restart();
            }
        });
    }

    fn learn_found(&mut self, ui: &mut Ui, target: &Target) {
        let t = widgets::tokens(ui);
        let (before, after) = self.system.learn.names();
        widgets::text(
            ui,
            self.system.learn.codes_sentence(),
            theme::body(),
            t.text,
        );
        egui::ScrollArea::vertical()
            .id_salt("learn-codes")
            .max_height(180.0)
            .show(ui, |ui| {
                egui::Grid::new("learn-table")
                    .num_columns(3)
                    .spacing([24.0, 4.0])
                    .show(ui, |ui| {
                        for words in ["Code", before.as_str(), after.as_str()] {
                            ui.label(widgets::rich(words, theme::label(), t.muted));
                        }
                        ui.end_row();
                        for diff in &self.system.learn.codes {
                            for value in [
                                modesig::code_key(diff.code),
                                diff.before.to_string(),
                                diff.after.to_string(),
                            ] {
                                ui.label(widgets::rich(value, theme::number(), t.text));
                            }
                            ui.end_row();
                        }
                    });
            });
        widgets::caption(ui, "Brightness and contrast are ignored.");
        let replaces = self
            .cfg
            .monitors
            .iter()
            .any(|m| m.key == target.key && !m.mode_signatures.is_empty());
        if replaces {
            widgets::notice(
                ui,
                icon::INFO,
                t.muted,
                "This replaces the detection saved earlier for this display.",
            );
        }
        ui.horizontal_wrapped(|ui| {
            let save = Btn::new("Save as detection signature")
                .primary()
                .icon(icon::SAVE)
                .show(ui);
            self.wants_learn_focus(&save);
            if save.clicked() {
                self.save_detection();
            }
            if Btn::new("New scan").quiet().show(ui).clicked() {
                self.system.learn.restart();
            }
        });
    }

    fn learn_steps(&mut self, ui: &mut Ui, target: &Target) {
        let t = widgets::tokens(ui);
        let again = |app: &mut App, ui: &mut Ui| {
            if Btn::new("New scan").show(ui).clicked() {
                app.system.learn.restart();
            }
        };
        match self.system.learn.step.clone() {
            Step::Idle => self.learn_idle(ui, target),
            Step::Scanning(_) => {
                ui.horizontal(|ui| {
                    widgets::spinner(ui);
                    widgets::text(
                        ui,
                        "Scanning VCP codes 0x00–0xFF (about 10–20 s)…",
                        theme::body(),
                        t.text,
                    );
                });
                widgets::caption(ui, "Do not change anything on the monitor.");
                if Btn::new("Cancel scan").quiet().show(ui).clicked() {
                    self.scan_cancel
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    self.system.learn.restart();
                }
            }
            Step::WaitChange => self.learn_wait_change(ui),
            Step::WaitReturn => self.learn_wait_return(ui),
            Step::Found => self.learn_found(ui, target),
            Step::Saved => {
                let (before, after) = self.system.learn.names();
                ui.horizontal_top(|ui| {
                    widgets::ring(ui, 16.0, Ring::Closed);
                    widgets::text(
                        ui,
                        format!(
                            "Saved. Colorway now recognizes {before} and {after} on {}.",
                            target.name
                        ),
                        theme::body(),
                        t.text,
                    );
                });
                again(self, ui);
            }
            Step::NoCode => {
                let (before, _) = self.system.learn.names();
                widgets::notice(
                    ui,
                    icon::WARNING,
                    t.warning,
                    "No code tells these modes apart. This display does not report the mode \
                     over DDC/CI, so it cannot be detected.",
                );
                widgets::caption(
                    ui,
                    format!(
                        "Nothing was saved. If the monitor was not back on {before}, repeat \
                         step 3."
                    ),
                );
                ui.horizontal_wrapped(|ui| {
                    if Btn::new("Repeat step 3").show(ui).clicked() {
                        self.start_scan(3);
                    }
                    again(self, ui);
                });
            }
            Step::NoAnswer(step) => {
                widgets::notice(ui, icon::ERROR, t.danger, modesig::NO_ANSWER);
                ui.horizontal_wrapped(|ui| {
                    if Btn::new("Try again").show(ui).clicked() {
                        self.start_scan(step);
                    }
                    if step > 1 {
                        again(self, ui);
                    }
                });
            }
            Step::Gone => {
                widgets::notice(
                    ui,
                    icon::ERROR,
                    t.danger,
                    "The display was disconnected. Start again.",
                );
                again(self, ui);
            }
            Step::SaveFailed(error) => {
                widgets::notice(
                    ui,
                    icon::ERROR,
                    t.danger,
                    format!("Could not save the detection: {error}"),
                );
                ui.horizontal_wrapped(|ui| {
                    if Btn::new("Try again").show(ui).clicked() {
                        self.save_detection();
                    }
                    again(self, ui);
                });
            }
        }
    }

    fn learn_panel(&mut self, ui: &mut Ui) {
        let target = self.learn_target();
        widgets::panel(ui, |ui| {
            widgets::heading(ui, "Monitor learn scan (read-only)");
            widgets::caption(
                ui,
                "Find which codes a setting in the monitor’s menu changes. Nothing is written \
                 to the monitor.",
            );
            let Some(target) = target else {
                let words = if self.loaded {
                    "No display found."
                } else {
                    "Reading the displays…"
                };
                widgets::caption(ui, words);
                return;
            };
            let displays: Vec<Target> = self
                .known()
                .filter_map(|m| target_of(&self.monitors, m))
                .collect();
            let mut chosen = None;
            let busy = self.system.learn.scanning();
            ui.add_enabled_ui(!busy, |ui| {
                let width = ui.available_width().min(320.0);
                widgets::picker(ui, "learn-display", target.name.clone(), width, |ui| {
                    for display in &displays {
                        let on = display.id == target.id;
                        if ui.selectable_label(on, &display.name).clicked() && !on {
                            chosen = Some(display.id.clone());
                        }
                    }
                });
            });
            if let Some(id) = chosen {
                self.choose_learn_display(&id);
                return;
            }
            widgets::caption(ui, format!("Step {} of 3", self.system.learn.number()));
            self.learn_steps(ui, &target);
            if self.focus == Some(Focus::LearnScan) {
                ui.scroll_to_cursor(Some(Align::Center));
                self.focus = None;
            }
            if self.system.removed.is_some() && widgets::undo_line(ui, "Detection removed.") {
                self.restore_detection();
            }
            if let Some(problem) = &self.system.problem {
                widgets::error(ui, problem.clone());
            }
        });
    }

    fn mcp(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        let copied = self.system.copied.map(|c| c.0);
        let label = |what: Copied, words: &'static str| {
            if copied == Some(what) {
                "Copied"
            } else {
                words
            }
        };
        let code = |ui: &mut Ui, words: &str| {
            egui::Frame::none()
                .fill(t.bg)
                .rounding(theme::RADIUS)
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    widgets::text(ui, words, theme::number(), t.text);
                });
        };
        let mut copy = None;
        widgets::panel(ui, |ui| {
            widgets::heading(ui, "Use from an AI assistant (MCP)");
            widgets::text(ui, MCP_TEXT, theme::body(), t.muted);
            code(ui, MCP_COMMAND);
            if Btn::new(label(Copied::Command, "Copy command"))
                .icon(icon::COPY)
                .show(ui)
                .clicked()
            {
                copy = Some(Copied::Command);
            }
            egui::CollapsingHeader::new("Client configuration").show(ui, |ui| {
                code(ui, &model::client_config(&self.system.exe_path));
                if Btn::new(label(Copied::Config, "Copy configuration"))
                    .icon(icon::COPY)
                    .show(ui)
                    .clicked()
                {
                    copy = Some(Copied::Config);
                }
            });
        });
        if let Some(what) = copy {
            let ctx = ui.ctx().clone();
            self.copy_mcp(&ctx, what);
        }
    }

    fn activity(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        widgets::panel(ui, |ui| {
            let mut refresh = false;
            widgets::split_row(
                ui,
                |ui| widgets::heading(ui, "Activity"),
                |ui| {
                    refresh = Btn::new("Refresh")
                        .quiet()
                        .icon(icon::REFRESH)
                        .show(ui)
                        .clicked();
                },
            );
            if refresh {
                self.refresh_log();
            }
            egui::ScrollArea::vertical()
                .id_salt("activity")
                .max_height(240.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if self.system.log.is_empty() {
                        widgets::text(ui, "(no log entries yet)", theme::number(), t.muted);
                    }
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for line in &self.system.log {
                        let (mark, color, text) = match model::log_level(line) {
                            LogLevel::Error => (Some(icon::ERROR), t.danger, t.danger),
                            LogLevel::Warning => (Some(icon::WARNING), t.warning, t.warning),
                            LogLevel::Done => (Some(icon::CHECK), t.text, t.text),
                            LogLevel::Plain => (None, t.muted, t.muted),
                        };
                        ui.horizontal_top(|ui| {
                            match mark {
                                Some(mark) => widgets::glyph(ui, mark, 12.0, color),
                                None => ui.add_space(12.0 + ui.spacing().item_spacing.x),
                            }
                            widgets::text(ui, line.clone(), theme::number(), text);
                        });
                    }
                });
        });
    }

    fn about(&self, ui: &mut Ui) {
        let driver = self.system.driver.as_deref().unwrap_or("?");
        widgets::caption(
            ui,
            format!(
                "Colorway {} · NVIDIA driver {driver}",
                env!("CARGO_PKG_VERSION")
            ),
        );
    }

    pub fn system_view(&mut self, ui: &mut Ui) {
        view_header(ui, "System", |_| {});
        self.startup(ui);
        self.maintenance(ui);
        self.learn_panel(ui);
        self.mcp(ui);
        self.activity(ui);
        widgets::panel(ui, |ui| {
            widgets::heading(ui, "About");
            self.about(ui);
        });
    }
}

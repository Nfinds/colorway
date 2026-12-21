//! The Automation view: the app used last, assigned apps, the general rules, a rule test
//! and Jellyfin.

use eframe::egui::{self, Align, Key, Ui};

use crate::actions::Action;
use crate::assign;
use crate::config::{AppConfig, AutoRule};

use super::app::{App, AssignChange, Event, Focus, Place};
use super::backend::FileKind;
use super::displays::view_header;
use super::model::{self, LastAppPanel};
use super::theme::{self, icon};
use super::widgets::{self, Btn, Ring};

const RESTING: &str = "Encrypted with Windows DPAPI (this user only).";

pub struct Automation {
    exe: String,
    title: String,
    path: String,
    result: String,
    url: String,
    pub(super) key: String,
    /// Under the Jellyfin fields.
    pub message: String,
}

impl Automation {
    pub fn new(cfg: &AppConfig) -> Self {
        Self {
            exe: String::new(),
            title: String::new(),
            path: String::new(),
            result: "Pick an example or enter a program.".into(),
            url: cfg.jellyfin.url.clone(),
            key: String::new(),
            message: RESTING.into(),
        }
    }
}

/// The change that gives `app` a profile, with its undo.
pub fn assign_change(cfg: &AppConfig, app: &str, profile: &str, place: Place) -> AssignChange {
    let back = match assign::assigned_rule(cfg, app) {
        Some(rule) => Action::Assign {
            app: app.to_string(),
            profile: cfg.profile_name(&rule.profile),
        },
        None => Action::Unassign {
            app: app.to_string(),
        },
    };
    AssignChange {
        actions: vec![Action::Assign {
            app: app.to_string(),
            profile: profile.to_string(),
        }],
        undo: Some((format!("{app} now uses {profile}."), vec![back])),
        place,
    }
}

/// The change that removes the assignment of `app`; the undo also restores "Keep while
/// running".
pub fn remove_change(cfg: &AppConfig, app: &str, place: Place) -> AssignChange {
    let undo = assign::assigned_rule(cfg, app).and_then(|rule| {
        // A rule of a profile that no longer exists cannot be put back.
        cfg.find_profile(&rule.profile)?;
        let mut back = vec![Action::Assign {
            app: app.to_string(),
            profile: cfg.profile_name(&rule.profile),
        }];
        if rule.hold {
            back.push(Action::SetHold {
                app: app.to_string(),
                on: true,
            });
        }
        Some((format!("Removed {app}."), back))
    });
    AssignChange {
        actions: vec![Action::Unassign {
            app: app.to_string(),
        }],
        undo,
        place,
    }
}

/// Undo line and error of the place where assignments were changed.
fn assign_feedback(app: &mut App, ui: &mut Ui, place: Place) {
    let t = widgets::tokens(ui);
    let undo = app
        .undo
        .as_ref()
        .filter(|u| u.place == place)
        .map(|u| (u.text.clone(), u.actions.clone()));
    if let Some((text, actions)) = undo {
        if widgets::undo_line(ui, &text) {
            app.change_assignment(AssignChange {
                actions,
                undo: None,
                place,
            });
        }
    }
    let failed = app
        .assign_error
        .as_ref()
        .filter(|(_, c)| c.place == place)
        .cloned();
    if let Some((words, change)) = failed {
        widgets::notice(ui, icon::ERROR, t.danger, words);
        if Btn::new("Try again").show(ui).clicked() {
            app.change_assignment(change);
        }
    }
}

impl App {
    fn last_app(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        let state = model::last_app_panel(&self.cfg, self.snapshot.as_ref());
        let switch = self
            .snapshot
            .as_ref()
            .and_then(|(s, _)| s.live.last_switch.clone());
        let profiles: Vec<String> = self.cfg.profiles.iter().map(|p| p.name.clone()).collect();
        let watched = model::watched_display(&self.cfg);
        widgets::panel(ui, |ui| {
            widgets::heading(ui, "Last app");
            match state {
                LastAppPanel::Reading => {
                    ui.horizontal(|ui| {
                        widgets::spinner(ui);
                        widgets::text(ui, "Reading the last app…", theme::body(), t.muted);
                    });
                }
                LastAppPanel::NoTray => widgets::notice(
                    ui,
                    icon::INFO,
                    t.muted,
                    "The tray app is not running, so apps are not being watched. Start \
                     Colorway and open this window again.",
                ),
                LastAppPanel::NoApp => {
                    widgets::text(
                        ui,
                        "No app seen yet. Switch to the app you want, then come back here.",
                        theme::body(),
                        t.muted,
                    );
                }
                LastAppPanel::App {
                    app,
                    title,
                    blocked,
                    assigned,
                    general,
                } => {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(widgets::rich(&app, theme::strong(), t.text));
                        widgets::cut_label(ui, &title, theme::label(), t.muted);
                    });
                    widgets::text(
                        ui,
                        model::last_switch_line(switch.as_ref()),
                        theme::label(),
                        t.muted,
                    );
                    if let Some(why) = blocked {
                        widgets::notice(ui, icon::INFO, t.muted, why);
                    } else {
                        ui.add_space(4.0);
                        widgets::text(
                            ui,
                            format!("Use this profile for {app}:"),
                            theme::body(),
                            t.text,
                        );
                        let mut chosen = None;
                        ui.horizontal_wrapped(|ui| {
                            for profile in &profiles {
                                let selected = assigned.as_ref() == Some(profile);
                                let chip = widgets::chip(ui, profile, selected);
                                if chip.clicked() && !selected {
                                    chosen = Some(profile.clone());
                                }
                            }
                        });
                        widgets::caption(
                            ui,
                            format!(
                                "Applies while the app is on the watched display ({watched}). \
                                 Local Jellyfin playback takes priority."
                            ),
                        );
                        if let Some((rule, profile)) = general {
                            widgets::caption(
                                ui,
                                format!(
                                    "Rule “{rule}” gives it {profile} today. Your assignment \
                                     goes before that rule."
                                ),
                            );
                        }
                        if let Some(profile) = chosen {
                            let change = assign_change(&self.cfg, &app, &profile, Place::LastApp);
                            self.change_assignment(change);
                        }
                        if assigned.is_some()
                            && Btn::new("Remove assignment").quiet().show(ui).clicked()
                        {
                            let change = remove_change(&self.cfg, &app, Place::LastApp);
                            self.change_assignment(change);
                        }
                    }
                }
            }
            assign_feedback(self, ui, Place::LastApp);
        });
    }

    fn assigned_row(&mut self, ui: &mut Ui, rule: &AutoRule, wrap: bool) {
        let t = widgets::tokens(ui);
        let app = rule.name.clone();
        let current = self.cfg.find_profile(&rule.profile).map(|p| p.name.clone());
        let profiles: Vec<String> = self.cfg.profiles.iter().map(|p| p.name.clone()).collect();
        let holding = self.held_by().is_some_and(|h| h.eq_ignore_ascii_case(&app));
        let remove_label = format!("Remove {app}");
        let remove_words = if theme::has_icons() { "" } else { "Remove" };
        let mut chosen = None;
        let mut hold = None;
        let mut remove = false;

        let name = |ui: &mut Ui| {
            widgets::cut_label(ui, &app, theme::strong(), t.text);
        };
        let mut controls = |ui: &mut Ui, width: f32| {
            let shown = current.clone().unwrap_or_default();
            widgets::picker(ui, ("assigned", &app), shown, width, |ui| {
                for profile in &profiles {
                    let on = current.as_ref() == Some(profile);
                    if ui.selectable_label(on, profile).clicked() && !on {
                        chosen = Some(profile.clone());
                    }
                }
            });
            if widgets::toggle(ui, rule.hold, "Keep while running").clicked() {
                hold = Some(!rule.hold);
            }
        };
        let close = |ui: &mut Ui, remove: &mut bool| {
            *remove = Btn::new(remove_words)
                .quiet()
                .icon(icon::CLOSE)
                .tip(&remove_label)
                .show(ui)
                .clicked();
        };
        if wrap {
            widgets::split_row(
                ui,
                |ui| {
                    name(ui);
                    if holding {
                        widgets::tag(ui, None, "Holding");
                    }
                },
                |ui| close(ui, &mut remove),
            );
            ui.horizontal_wrapped(|ui| {
                let width = (ui.available_width() * 0.45).min(220.0);
                controls(ui, width);
            });
        } else {
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(180.0, 32.0),
                    egui::Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(180.0);
                        name(ui);
                    },
                );
                controls(ui, 180.0);
                if holding {
                    ui.add_space(6.0);
                    widgets::tag(ui, None, "Holding");
                }
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    close(ui, &mut remove);
                });
            });
        }
        if current.is_none() {
            let words = format!(
                "Profile “{}” no longer exists. Choose another.",
                rule.profile
            );
            widgets::notice(ui, icon::WARNING, t.warning, words);
        }

        if let Some(profile) = chosen {
            let mut change = assign_change(&self.cfg, &app, &profile, Place::YourApps);
            if current.is_none() {
                change.undo = None;
            }
            self.change_assignment(change);
        }
        if let Some(on) = hold {
            self.change_assignment(AssignChange {
                actions: vec![Action::SetHold {
                    app: app.clone(),
                    on,
                }],
                undo: None,
                place: Place::YourApps,
            });
        }
        if remove {
            let change = remove_change(&self.cfg, &app, Place::YourApps);
            self.change_assignment(change);
        }
    }

    fn your_apps(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        let rules: Vec<AutoRule> = self
            .cfg
            .auto
            .rules
            .iter()
            .filter(|r| r.assigned)
            .cloned()
            .collect();
        widgets::panel(ui, |ui| {
            widgets::heading(ui, "Your apps");
            widgets::caption(
                ui,
                "Keep while running: no return to the default profile while the app’s window \
                 is open and not minimized. Another matching app in front still switches.",
            );
            if rules.is_empty() {
                widgets::text(
                    ui,
                    "No apps assigned yet. Open an app, then assign it above.",
                    theme::body(),
                    t.muted,
                );
            }
            let wrap = ui.available_width() < 600.0;
            for (i, rule) in rules.iter().enumerate() {
                if i > 0 {
                    widgets::hairline(ui);
                }
                ui.push_id(i, |ui| self.assigned_row(ui, rule, wrap));
            }
            assign_feedback(self, ui, Place::YourApps);
        });
    }

    fn rules(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        let auto = &self.cfg.auto;
        let meta = format!(
            "Watched display: {} · Switch after {} s · Return after {} s · Default profile: {}",
            model::watched_display(&self.cfg),
            auto.switch_delay_seconds,
            auto.return_delay_seconds,
            auto.default_profile
                .as_deref()
                .map_or_else(|| "-".into(), |p| self.cfg.profile_name(p)),
        );
        let rows: Vec<(String, Option<String>, String)> = auto
            .rules
            .iter()
            .filter(|r| !r.assigned)
            .map(|r| {
                (
                    r.name.clone(),
                    model::rule_summary(r),
                    self.cfg.profile_name(&r.profile),
                )
            })
            .collect();
        widgets::panel(ui, |ui| {
            widgets::heading(ui, "Rules");
            widgets::caption(
                ui,
                "Rules apply only to apps on the watched display. Local Jellyfin playback \
                 takes priority over rules.",
            );
            widgets::caption(ui, meta);
            if rows.is_empty() {
                widgets::text(
                    ui,
                    "No rules yet. Add them in the config file.",
                    theme::body(),
                    t.muted,
                );
            }
            for (name, summary, profile) in &rows {
                widgets::hairline(ui);
                ui.horizontal_top(|ui| {
                    let total = ui.available_width();
                    ui.vertical(|ui| {
                        ui.set_width(total * 0.58);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        widgets::text(ui, name.clone(), theme::strong(), t.text);
                        if let Some(summary) = summary {
                            widgets::text(ui, summary.clone(), theme::label(), t.muted);
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(Align::Min), |ui| {
                        widgets::cut_label(ui, &format!("→ {profile}"), theme::body(), t.muted);
                    });
                });
            }
            let edit = Btn::new("Edit rules in config file")
                .quiet()
                .icon(icon::OPEN_FILE)
                .show(ui);
            if edit.clicked() {
                self.backend.open(FileKind::Config);
            }
        });
    }

    pub fn run_rule_test(&mut self) {
        let a = &self.automation;
        self.automation.result = model::rule_test(&self.cfg, &a.exe, &a.path, &a.title);
    }

    fn rule_test(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        widgets::panel(ui, |ui| {
            widgets::heading(ui, "Test a rule");
            widgets::caption(
                ui,
                "Try which profile a program would get. Nothing is switched.",
            );
            let mut run = false;
            ui.horizontal_wrapped(|ui| {
                for (chip, exe, title, path) in model::RULE_EXAMPLES {
                    if widgets::chip(ui, chip, false).clicked() {
                        self.automation.exe = exe.into();
                        self.automation.title = title.into();
                        self.automation.path = path.into();
                        run = true;
                    }
                }
            });
            let wide = ui.available_width() >= 560.0;
            let width = if wide {
                (ui.available_width() - 16.0) / 3.0
            } else {
                ui.available_width()
            };
            let mut fields = |ui: &mut Ui| {
                let a = &mut self.automation;
                let program = widgets::field(ui, "Program", &mut a.exe, width, "game.exe", false);
                if self.focus == Some(Focus::RuleTest) {
                    program.request_focus();
                    program.scroll_to_me(Some(Align::Center));
                    self.focus = None;
                }
                let title = widgets::field(ui, "Window title", &mut a.title, width, "", false);
                let path = widgets::field(ui, "Path", &mut a.path, width, "", false);
                let enter = ui.input(|i| i.key_pressed(Key::Enter));
                [program, title, path]
                    .iter()
                    .any(|r| r.lost_focus() && enter)
            };
            let entered = if wide {
                ui.horizontal(fields).inner
            } else {
                fields(ui)
            };
            if Btn::new("Test").show(ui).clicked() || entered || run {
                self.run_rule_test();
            }
            widgets::text(ui, self.automation.result.clone(), theme::body(), t.text);
        });
    }

    /// Saves URL and key, then tries the connection.
    pub fn save_jellyfin(&mut self) {
        let url = self.automation.url.trim().to_string();
        if let Err(e) = crate::jellyfin::validate_base_url(&url) {
            self.automation.message = e;
            return;
        }
        let mut typed = self.automation.key.trim().to_string();
        let key = if typed.is_empty() {
            Ok(None)
        } else {
            self.backend
                .protect(&typed)
                .map(Some)
                .map_err(|e| format!("Encryption failed: {e}"))
        };
        crate::winutil::zero_string(&mut typed);
        let saved = key.and_then(|key| {
            let has_key = key.is_some();
            self.save(|cfg| {
                cfg.jellyfin.url = url.clone();
                if key.is_some() {
                    cfg.jellyfin.api_key_protected = key.clone();
                }
            })?;
            if has_key {
                self.backend.log("Jellyfin API key saved");
            }
            Ok(())
        });
        match saved {
            Err(e) => {
                crate::winutil::zero_string(&mut self.automation.key);
                self.automation.message = e;
            }
            Ok(()) => {
                crate::winutil::zero_string(&mut self.automation.key);
                self.automation.message = "Testing connection…".into();
                self.spawn(|backend| Event::JellyfinTested(backend.jellyfin_test()));
            }
        }
    }

    fn jellyfin_panel(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        widgets::panel(ui, |ui| {
            widgets::heading(ui, "Jellyfin HDR");
            ui.horizontal(|ui| {
                let (ring, word) = if self.jellyfin.connected {
                    (Ring::Connected, "Online")
                } else {
                    (Ring::Inactive, "Offline")
                };
                widgets::ring(ui, 12.0, ring);
                ui.label(widgets::rich(word, theme::strong(), t.text));
                widgets::cut_label(ui, &self.jellyfin.text, theme::label(), t.muted);
            });
            widgets::caption(ui, "Jellyfin Dashboard → API Keys → +, name it “Colorway”.");
            let wide = ui.available_width() >= 560.0;
            let width = if wide {
                (ui.available_width() - 8.0) / 2.0
            } else {
                ui.available_width()
            };
            let mut fields = |ui: &mut Ui| {
                let a = &mut self.automation;
                widgets::field(ui, "Server URL", &mut a.url, width, "", false);
                widgets::field(
                    ui,
                    "API key (DPAPI protected)",
                    &mut a.key,
                    width,
                    "Leave empty to keep the saved key",
                    true,
                );
            };
            if wide {
                ui.horizontal(fields);
            } else {
                fields(ui);
            }
            if Btn::new("Save & test").primary().show(ui).clicked() {
                self.save_jellyfin();
            }
            widgets::caption(ui, self.automation.message.clone());
        });
    }

    pub fn automation_view(&mut self, ui: &mut Ui) {
        view_header(ui, "Automation", |_| {});
        widgets::caption(
            ui,
            "Reacts to games, video players, streaming tabs and local Jellyfin HDR playback.",
        );
        if !self.auto {
            widgets::caption(
                ui,
                "Auto switch is off. Assignments and rules are saved and apply when you turn \
                 it on.",
            );
        }
        self.last_app(ui);
        self.your_apps(ui);
        self.rules(ui);
        self.rule_test(ui);
        self.jellyfin_panel(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{PROFILE_DESKTOP, PROFILE_VIVID};

    fn config() -> AppConfig {
        AppConfig::default_with_monitors(Vec::new())
    }

    fn assign_to(app: &str, profile: &str) -> Action {
        Action::Assign {
            app: app.into(),
            profile: profile.into(),
        }
    }

    #[test]
    fn an_assignment_can_be_taken_back() {
        let mut cfg = config();
        let change = assign_change(&cfg, "game.exe", PROFILE_VIVID, Place::LastApp);
        assert_eq!(change.actions, [assign_to("game.exe", PROFILE_VIVID)]);
        let (text, undo) = change.undo.unwrap();
        assert_eq!(text, format!("game.exe now uses {PROFILE_VIVID}."));
        assert_eq!(
            undo,
            [Action::Unassign {
                app: "game.exe".into()
            }]
        );
        // With an earlier assignment, the undo brings that one back.
        assign::assign(&mut cfg, "game.exe", PROFILE_DESKTOP).unwrap();
        let change = assign_change(&cfg, "game.exe", PROFILE_VIVID, Place::LastApp);
        let (_, undo) = change.undo.unwrap();
        assert_eq!(undo, [assign_to("game.exe", PROFILE_DESKTOP)]);
    }

    #[test]
    fn undoing_a_removal_also_restores_keep_while_running() {
        let mut cfg = config();
        assign::assign(&mut cfg, "game.exe", PROFILE_VIVID).unwrap();
        assign::set_hold(&mut cfg, "game.exe", true).unwrap();
        let change = remove_change(&cfg, "game.exe", Place::YourApps);
        let (text, undo) = change.undo.unwrap();
        assert_eq!(text, "Removed game.exe.");
        assert_eq!(
            undo,
            [
                assign_to("game.exe", PROFILE_VIVID),
                Action::SetHold {
                    app: "game.exe".into(),
                    on: true
                }
            ]
        );
    }

    #[test]
    fn a_rule_without_its_profile_has_nothing_to_undo_to() {
        let mut cfg = config();
        assign::assign(&mut cfg, "game.exe", PROFILE_VIVID).unwrap();
        cfg.profiles.retain(|p| p.name != PROFILE_VIVID);
        assert!(remove_change(&cfg, "game.exe", Place::YourApps)
            .undo
            .is_none());
    }
}

//! The command palette (Ctrl+K): the actions shared with MCP plus those of the window.

use eframe::egui::{
    self, Key, Modifiers, Order, Rect, Rounding, Sense, Stroke, UiBuilder, Vec2, ViewportCommand,
    WidgetInfo, WidgetType,
};

use crate::actions::{self, Action, Snapshot};

use super::app::{App, AssignChange, Event, Focus, Place};
use super::automation::{assign_change, remove_change};
use super::backend::FileKind;
use super::color_lab::Pending;
use super::model;
use super::shell::{AUTO_HOTKEY, VIEWS};
use super::system::Copied;
use super::theme::{self, icon, Tokens, RADIUS, RADIUS_PANEL};
use super::widgets;
use super::DashboardTab;

const ROW: f32 = 34.0;
const VISIBLE_ROWS: f32 = 8.0;
const NO_DISPLAY: &str = "No display found";

#[derive(Default)]
pub struct Palette {
    pub open: bool,
    pub query: String,
    selected: usize,
    /// The keyboard moved the selection, so the list follows it.
    follow: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Run {
    Shared(Action),
    Reapply,
    CheckDisplays,
    FixDifferences,
    TestRule,
    TestJellyfin,
    OpenInLab(String),
    TestPattern(String),
    Brightness(String),
    Preset(String),
    SavePreset,
    SaveAs,
    Rename,
    Delete,
    Reset,
    Compare,
    Go(DashboardTab),
    Autostart(bool),
    Reload,
    Open(FileKind),
    RefreshLog,
    LearnScan,
    CopyMcp,
    PauseAuto(u64),
    CycleTheme,
    SafeReset,
    Close,
}

struct Item {
    label: String,
    icon: char,
    /// The shortcut or the current state.
    right: String,
    /// `Err`: why it is not possible now.
    run: Result<Run, &'static str>,
}

struct Shown {
    id: String,
    name: String,
    gdi_name: String,
    brightness: bool,
}

/// What the list is built from.
struct Facts<'a> {
    snapshot: &'a Snapshot,
    tray: bool,
    applying: bool,
    differences: usize,
    displays: Vec<Shown>,
    presets: Vec<String>,
    /// The preset in the Color Lab, if that view is open.
    preset: Option<String>,
    unsaved: bool,
    autostart: bool,
    hotkeys: Vec<(String, String)>,
}

fn item(icon: char, label: impl Into<String>, right: impl Into<String>, run: Run) -> Item {
    Item {
        label: label.into(),
        icon,
        right: right.into(),
        run: Ok(run),
    }
}

impl Item {
    fn blocked_if(mut self, blocked: bool, reason: &'static str) -> Self {
        if blocked && self.run.is_ok() {
            self.run = Err(reason);
        }
        self
    }
}

/// All actions in the order of the palette.
fn items(f: &Facts) -> Vec<Item> {
    let shared = actions::palette(f.snapshot, f.tray);
    let (profiles, automation): (Vec<_>, Vec<_>) = shared
        .into_iter()
        .partition(|e| matches!(e.run, Ok(Action::Apply { .. })));
    let from_shared = |entry: actions::Entry, icon: char, right: String| Item {
        label: entry.label,
        icon,
        right,
        run: entry.run.map(Run::Shared),
    };
    let mut list = Vec::new();

    for entry in profiles {
        let name = match &entry.run {
            Ok(Action::Apply { profile }) => profile.clone(),
            _ => String::new(),
        };
        let right = if f.snapshot.active_profile.as_deref() == Some(name.as_str()) {
            "Active".to_string()
        } else {
            f.hotkeys
                .iter()
                .find(|(profile, _)| *profile == name)
                .map(|(_, key)| key.clone())
                .unwrap_or_default()
        };
        list.push(from_shared(entry, icon::BRIGHTNESS, right).blocked_if(f.applying, "Applying…"));
    }
    list.push(
        item(icon::REFRESH, "Re-apply active profile", "", Run::Reapply)
            .blocked_if(f.applying, "Applying…"),
    );
    list.push(item(
        icon::REFRESH,
        "Check displays",
        "F5",
        Run::CheckDisplays,
    ));
    list.push(
        item(icon::CHECK, "Fix differences now", "", Run::FixDifferences)
            .blocked_if(f.differences == 0, "No differences")
            .blocked_if(f.applying, "Applying…"),
    );

    for entry in automation {
        let right = match entry.run {
            Ok(Action::SetAuto { .. }) => AUTO_HOTKEY.to_string(),
            _ => String::new(),
        };
        list.push(from_shared(entry, icon::BOLT, right));
    }
    list.push(
        item(
            icon::BOLT,
            "Pause auto switch (30m)",
            "",
            Run::PauseAuto(30),
        )
        .blocked_if(!f.tray, "Tray not running")
        .blocked_if(!f.snapshot.auto_switch, "Auto switch is off"),
    );
    list.push(
        item(
            icon::BOLT,
            "Pause auto switch (2h)",
            "",
            Run::PauseAuto(120),
        )
        .blocked_if(!f.tray, "Tray not running")
        .blocked_if(!f.snapshot.auto_switch, "Auto switch is off"),
    );
    list.push(
        item(icon::BOLT, "Resume auto switch", "", Run::PauseAuto(0))
            .blocked_if(!f.tray, "Tray not running"),
    );
    list.push(item(icon::BOLT, "Test a rule", "", Run::TestRule));
    list.push(item(
        icon::BOLT,
        "Test Jellyfin connection",
        "",
        Run::TestJellyfin,
    ));

    for d in &f.displays {
        list.push(item(
            icon::PALETTE,
            format!("Open {} in Color Lab", d.name),
            "",
            Run::OpenInLab(d.id.clone()),
        ));
        list.push(item(
            icon::EXPAND,
            format!("Show test pattern on {}", d.name),
            "",
            Run::TestPattern(d.gdi_name.clone()),
        ));
        list.push(
            item(
                icon::BRIGHTNESS,
                format!("Adjust brightness of {}", d.name),
                "",
                Run::Brightness(d.id.clone()),
            )
            .blocked_if(!d.brightness, "No DDC/CI brightness"),
        );
    }

    let none = f.displays.is_empty();
    for preset in &f.presets {
        let right = if f.preset.as_ref() == Some(preset) {
            "Current"
        } else {
            ""
        };
        list.push(
            item(
                icon::PALETTE,
                format!("Use preset {preset}"),
                right,
                Run::Preset(preset.clone()),
            )
            .blocked_if(none, NO_DISPLAY),
        );
    }
    list.push(
        item(icon::SAVE, "Save preset", "Ctrl+S", Run::SavePreset)
            .blocked_if(!f.unsaved, "Nothing to save"),
    );
    for (icon, label, key, run) in [
        (icon::ADD, "Save preset as…", "Ctrl+Shift+S", Run::SaveAs),
        (icon::RENAME, "Rename preset…", "F2", Run::Rename),
        (icon::DELETE, "Delete preset…", "", Run::Delete),
        (icon::REFRESH, "Reset preset to sRGB", "", Run::Reset),
        (icon::PALETTE, "Compare with sRGB", "Hold B", Run::Compare),
    ] {
        list.push(item(icon, label, key, run).blocked_if(none, NO_DISPLAY));
    }

    for (n, (view, name, icon)) in VIEWS.iter().enumerate() {
        list.push(item(
            *icon,
            format!("Go to {name}"),
            format!("Ctrl+{}", n + 1),
            Run::Go(*view),
        ));
    }

    let (word, state) = if f.autostart {
        ("off", "On")
    } else {
        ("on", "Off")
    };
    list.push(item(
        icon::GEAR,
        format!("Turn start with Windows {word}"),
        state,
        Run::Autostart(!f.autostart),
    ));
    list.push(item(icon::REFRESH, "Reload configuration", "", Run::Reload));
    for (label, file) in [
        ("Open config file", FileKind::Config),
        ("Open log file", FileKind::Log),
        ("Open scan notes", FileKind::ScanNotes),
    ] {
        list.push(item(icon::OPEN_FILE, label, "", Run::Open(file)));
    }
    list.push(item(icon::REFRESH, "Refresh activity", "", Run::RefreshLog));
    list.push(
        item(icon::SEARCH, "Start monitor learn scan", "", Run::LearnScan)
            .blocked_if(none, NO_DISPLAY),
    );
    list.push(item(icon::COPY, "Copy MCP command", "", Run::CopyMcp));
    list.push(item(
        icon::BRIGHTNESS,
        "Switch theme (Dark / Light / Auto)",
        "",
        Run::CycleTheme,
    ));
    list.push(
        item(
            icon::WARNING,
            "Safe reset (turn GPU color off)",
            "",
            Run::SafeReset,
        )
        .blocked_if(f.applying, "Applying…"),
    );
    list.push(item(icon::CLOSE, "Close window", "Ctrl+W", Run::Close));
    list
}

/// Every typed word has to occur in the name.
fn matches(label: &str, query: &str) -> bool {
    let label = label.to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| label.contains(word))
}

impl App {
    pub fn toggle_palette(&mut self) {
        let open = !self.palette.open;
        self.palette = Palette {
            open,
            ..Palette::default()
        };
        if open {
            self.refresh_snapshot();
        }
    }

    /// The actions that match what is typed.
    fn palette_items(&self) -> Vec<Item> {
        let Some((snapshot, tray)) = &self.snapshot else {
            return Vec::new();
        };
        let facts = Facts {
            snapshot,
            tray: *tray,
            applying: self.applying.is_some(),
            differences: self.differences.len(),
            displays: self
                .known()
                .map(|m| Shown {
                    id: m.id.clone(),
                    name: model::display_label(&self.monitors, m),
                    gdi_name: m.gdi_name.clone(),
                    brightness: m.brightness.is_some(),
                })
                .collect(),
            presets: self
                .cfg
                .color_presets
                .iter()
                .map(|p| p.name.clone())
                .collect(),
            preset: (self.view == DashboardTab::Lab).then(|| self.lab.work.name.clone()),
            unsaved: self.view == DashboardTab::Lab && self.lab.dirty,
            autostart: self.autostart,
            hotkeys: self
                .cfg
                .profiles
                .iter()
                .filter_map(|p| Some((p.name.clone(), p.hotkey.clone()?)))
                .collect(),
        };
        let mut list = items(&facts);
        list.retain(|i| matches(&i.label, &self.palette.query));
        list
    }

    /// Escape, arrows and Enter, taken before the search field sees them.
    pub fn palette_keys(&mut self, ctx: &egui::Context) {
        let press = |key: Key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key));
        if press(Key::Escape) {
            self.toggle_palette();
            return;
        }
        let list = self.palette_items();
        let last = list.len().saturating_sub(1);
        if press(Key::ArrowDown) {
            self.palette.selected = (self.palette.selected + 1).min(last);
            self.palette.follow = true;
        }
        if press(Key::ArrowUp) {
            self.palette.selected = self.palette.selected.min(last).saturating_sub(1);
            self.palette.follow = true;
        }
        if press(Key::Enter) {
            if let Some(Ok(run)) = list.get(self.palette.selected).map(|i| i.run.clone()) {
                self.run(ctx, run);
            }
        }
    }

    /// Closes the palette and does what was chosen. The result shows where the same action
    /// reports it in a view.
    pub fn run(&mut self, ctx: &egui::Context, run: Run) {
        self.palette = Palette::default();
        match run {
            Run::Shared(Action::Apply { profile }) => self.choose_profile(&profile),
            Run::Shared(Action::SetAuto { on }) => self.set_auto(on),
            Run::Shared(action) => {
                self.go(DashboardTab::Auto);
                if self.view != DashboardTab::Auto {
                    return;
                }
                let change = match action {
                    Action::Assign { app, profile } => {
                        assign_change(&self.cfg, &app, &profile, Place::LastApp)
                    }
                    Action::Unassign { app } => remove_change(&self.cfg, &app, Place::LastApp),
                    other => AssignChange {
                        actions: vec![other],
                        undo: None,
                        place: Place::YourApps,
                    },
                };
                self.change_assignment(change);
            }
            Run::Reapply => {
                if self.unsaved() {
                    self.ask(Pending::Reapply("window"));
                } else {
                    if !matches!(self.view, DashboardTab::Overview | DashboardTab::Tools) {
                        self.go(DashboardTab::Overview);
                    }
                    self.reapply_active("window");
                }
            }
            Run::CheckDisplays => {
                self.go(DashboardTab::Overview);
                if self.view == DashboardTab::Overview {
                    self.check_again();
                }
            }
            Run::FixDifferences => {
                if self.unsaved() {
                    self.ask(Pending::Reapply("window fix"));
                } else {
                    self.go(DashboardTab::Overview);
                    self.reapply_active("window fix");
                }
            }
            Run::TestRule => self.go_and_focus(DashboardTab::Auto, Focus::RuleTest),
            Run::PauseAuto(mins) => self.pause_auto(mins),
            Run::CycleTheme => self.cycle_theme(),
            Run::SafeReset => {
                if self.unsaved() {
                    self.ask(Pending::SafeReset);
                } else {
                    self.go(DashboardTab::Tools);
                    self.safe_reset();
                }
            }
            Run::TestJellyfin => {
                self.go(DashboardTab::Auto);
                if self.view == DashboardTab::Auto {
                    self.automation.message = "Testing connection…".into();
                    self.spawn(|backend| Event::JellyfinTested(backend.jellyfin_test()));
                }
            }
            Run::OpenInLab(id) => self.open_in_lab(&id),
            Run::TestPattern(gdi_name) => self.backend.test_pattern(&gdi_name),
            Run::Brightness(id) => {
                self.go_and_focus(DashboardTab::Overview, Focus::Brightness(id));
            }
            Run::Preset(name) => {
                self.go(DashboardTab::Lab);
                self.use_preset(&name);
            }
            Run::SavePreset => {
                let name = self.lab.work.name.clone();
                self.save_preset(&name);
            }
            Run::SaveAs => {
                self.go(DashboardTab::Lab);
                self.open_save_as();
            }
            Run::Rename => {
                self.go(DashboardTab::Lab);
                self.open_rename();
            }
            Run::Delete => {
                self.go(DashboardTab::Lab);
                self.open_delete();
            }
            Run::Reset => {
                self.go(DashboardTab::Lab);
                if self.view == DashboardTab::Lab && !self.lab.dirty {
                    self.reset_preset();
                } else if self.lab.dirty {
                    self.lab.status = super::model::LabStatus::note(
                        "Save or discard edits before resetting the preset.",
                    );
                }
            }
            Run::Compare => self.go_and_focus(DashboardTab::Lab, Focus::Compare),
            Run::Go(view) => self.go(view),
            Run::Autostart(on) => {
                self.go(DashboardTab::Tools);
                if self.view == DashboardTab::Tools {
                    self.set_autostart(on);
                }
            }
            Run::Reload => self.reload_configuration(),
            Run::Open(file) => self.backend.open(file),
            Run::RefreshLog => {
                self.go(DashboardTab::Tools);
                if self.view == DashboardTab::Tools {
                    self.refresh_log();
                }
            }
            Run::LearnScan => self.go_and_focus(DashboardTab::Tools, Focus::LearnScan),
            Run::CopyMcp => {
                self.go(DashboardTab::Tools);
                if self.view == DashboardTab::Tools {
                    self.copy_mcp(ctx, Copied::Command);
                }
            }
            Run::Close => ctx.send_viewport_cmd(ViewportCommand::Close),
        }
    }

    fn go_and_focus(&mut self, view: DashboardTab, focus: Focus) {
        self.go(view);
        // Unsaved changes of the Color Lab keep the view; then there is nothing to focus.
        if self.view == view {
            self.focus = Some(focus);
        }
    }

    pub fn palette_overlay(&mut self, ctx: &egui::Context) {
        if !self.palette.open {
            return;
        }
        let t = Tokens::of(ctx);
        let screen = ctx.screen_rect();
        let width = (screen.width() - 32.0).min(560.0);
        let list = self.palette_items();
        self.palette.selected = self.palette.selected.min(list.len().saturating_sub(1));
        let follow = std::mem::take(&mut self.palette.follow);
        let mut chosen = None;
        let mut close = false;

        egui::Area::new(egui::Id::new("palette"))
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, scrim) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter()
                    .rect_filled(rect, 0.0, t.bg.gamma_multiply(0.7));
                let top = egui::pos2(screen.center().x - width / 2.0, screen.top() + 72.0);
                let space =
                    Rect::from_min_size(top, Vec2::new(width, (screen.height() - 80.0).max(0.0)));
                let boxed = ui
                    .allocate_new_ui(UiBuilder::new().max_rect(space), |ui| {
                        egui::Frame::none()
                            .fill(t.surface_1)
                            .stroke(Stroke::new(1.0_f32, t.edge_strong))
                            .rounding(Rounding::same(RADIUS_PANEL))
                            .inner_margin(8.0)
                            .show(ui, |ui| {
                                ui.set_width(width - 18.0);
                                ui.spacing_mut().item_spacing.y = 4.0;
                                let search = egui::TextEdit::singleline(&mut self.palette.query)
                                    .hint_text(widgets::rich(
                                        "Search actions…",
                                        theme::body(),
                                        t.faint,
                                    ))
                                    .frame(false)
                                    .margin(egui::Margin::symmetric(8.0, 6.0))
                                    .desired_width(f32::INFINITY);
                                let search = ui.add(search);
                                search.request_focus();
                                if search.changed() {
                                    self.palette.selected = 0;
                                }
                                widgets::hairline(ui);
                                self.palette_list(ui, &list, follow, &mut chosen);
                                widgets::hairline(ui);
                                widgets::text(
                                    ui,
                                    "↑↓ to choose · Enter to run · Esc to close",
                                    theme::label(),
                                    t.muted,
                                );
                            })
                            .response
                            .rect
                    })
                    .inner;
                let outside = scrim
                    .interact_pointer_pos()
                    .is_some_and(|p| !boxed.contains(p));
                close = scrim.clicked() && outside;
            });

        if let Some(run) = chosen {
            self.run(ctx, run);
        } else if close {
            self.toggle_palette();
        }
    }

    fn palette_list(
        &mut self,
        ui: &mut egui::Ui,
        list: &[Item],
        follow: bool,
        chosen: &mut Option<Run>,
    ) {
        let t = widgets::tokens(ui);
        if list.is_empty() {
            let words = if self.snapshot.is_none() {
                "Reading…".to_string()
            } else {
                format!("No action matches “{}”.", self.palette.query)
            };
            widgets::text(ui, words, theme::body(), t.muted);
            return;
        }
        let height = (ui.ctx().screen_rect().height() - 190.0).clamp(ROW, ROW * VISIBLE_ROWS);
        let moved = ui.input(|i| i.pointer.delta() != Vec2::ZERO);
        egui::ScrollArea::vertical()
            .id_salt("palette-list")
            .max_height(height)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (n, item) in list.iter().enumerate() {
                    let size = Vec2::new(ui.available_width(), ROW);
                    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
                    if moved && response.hovered() {
                        self.palette.selected = n;
                    }
                    let selected = n == self.palette.selected;
                    if selected {
                        ui.painter()
                            .rect_filled(rect, Rounding::same(RADIUS), t.surface_3);
                        if follow {
                            response.scroll_to_me(None);
                        }
                    }
                    let possible = item.run.is_ok();
                    let color = if possible { t.text } else { t.faint };
                    let mut left = rect.left() + 10.0;
                    if theme::has_icons() {
                        let center = egui::pos2(left + 8.0, rect.center().y);
                        widgets::paint_glyph(ui.painter(), center, item.icon, 16.0, color);
                        left += 26.0;
                    }
                    let right = match &item.run {
                        Ok(_) => item.right.as_str(),
                        Err(reason) => reason,
                    };
                    let right =
                        widgets::elided(ui, right, theme::label(), t.muted, rect.width() * 0.4);
                    let room = rect.right() - 22.0 - right.size().x - left;
                    let label = widgets::elided(ui, &item.label, theme::body(), color, room);
                    let at = |galley_height: f32| rect.center().y - galley_height / 2.0;
                    let right_pos =
                        egui::pos2(rect.right() - 10.0 - right.size().x, at(right.size().y));
                    let label_pos = egui::pos2(left, at(label.size().y));
                    ui.painter().galley(label_pos, label, color);
                    ui.painter().galley(right_pos, right, t.muted);
                    response.widget_info(|| {
                        WidgetInfo::labeled(WidgetType::Button, possible, &item.label)
                    });
                    if response.clicked() {
                        if let Ok(run) = &item.run {
                            *chosen = Some(run.clone());
                        }
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::Live;
    use crate::config::AppConfig;

    fn facts(snapshot: &Snapshot) -> Facts<'_> {
        Facts {
            snapshot,
            tray: false,
            applying: false,
            differences: 0,
            displays: vec![Shown {
                id: "1".into(),
                name: "Demo A".into(),
                gdi_name: "demo".into(),
                brightness: true,
            }],
            presets: vec!["Natural".into()],
            preset: None,
            unsaved: false,
            autostart: false,
            hotkeys: Vec::new(),
        }
    }

    fn snapshot() -> Snapshot {
        let cfg = AppConfig::default_with_monitors(Vec::new());
        let active = cfg.profiles.first().map(|p| p.name.clone());
        actions::snapshot(&cfg, active, true, Live::default())
    }

    fn find<'a>(list: &'a [Item], label: &str) -> &'a Item {
        list.iter()
            .find(|i| i.label == label)
            .unwrap_or_else(|| panic!("{label} is missing"))
    }

    #[test]
    fn the_list_keeps_the_order_of_its_groups() {
        let snapshot = snapshot();
        let list = items(&facts(&snapshot));
        let first = format!("Switch to {}", snapshot.profiles[0].name);
        let at = |label: &str| list.iter().position(|i| i.label == label).unwrap();
        let order = [
            first.as_str(),
            "Re-apply active profile",
            "Turn auto switch off",
            "Test a rule",
            "Open Demo A in Color Lab",
            "Use preset Natural",
            "Go to Displays",
            "Turn start with Windows on",
            "Close window",
        ];
        for pair in order.windows(2) {
            assert!(at(pair[0]) < at(pair[1]), "{} before {}", pair[0], pair[1]);
        }
        assert_eq!(at(&first), 0);
        assert_eq!(list.last().unwrap().label, "Close window");
    }

    #[test]
    fn what_is_not_possible_stays_listed_with_its_reason() {
        let snapshot = snapshot();
        let mut f = facts(&snapshot);
        f.displays[0].brightness = false;
        let list = items(&f);
        assert_eq!(find(&list, "Save preset").run, Err("Nothing to save"));
        assert_eq!(
            find(&list, "Fix differences now").run,
            Err("No differences")
        );
        assert_eq!(
            find(&list, "Assign app to a profile").run,
            Err("Tray not running")
        );
        assert!(find(&list, "Adjust brightness of Demo A").run.is_err());
        f.unsaved = true;
        f.differences = 1;
        let list = items(&f);
        assert_eq!(find(&list, "Save preset").run, Ok(Run::SavePreset));
        assert_eq!(
            find(&list, "Fix differences now").run,
            Ok(Run::FixDifferences)
        );
        f.displays.clear();
        let list = items(&f);
        assert_eq!(find(&list, "Use preset Natural").run, Err(NO_DISPLAY));
        assert_eq!(find(&list, "Start monitor learn scan").run, Err(NO_DISPLAY));
    }

    #[test]
    fn every_typed_word_has_to_occur_in_the_name() {
        assert!(matches("Open Demo A in Color Lab", "color demo"));
        assert!(matches("Close window", ""));
        assert!(!matches("Close window", "close tab"));
    }
}

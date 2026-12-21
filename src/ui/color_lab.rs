//! The Color Lab: presets, sliders with a live preview on the display, and which profile
//! uses which preset.

use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, Key, Layout, Modifiers, Pos2, Rect, Rounding, Sense, Stroke, Ui, Vec2,
};

use crate::color_math::{build_matrix, ColorAdjust};
use crate::config::{ColorPreset, PRESET_NATURAL};

use super::app::{App, Focus};
use super::backend::MonitorSnap;
use super::displays::view_header;
use super::model::{self, Control, LabStatus};
use super::theme::{self, icon, Tokens, RADIUS};
use super::widgets::{self, Btn, Range};
use super::DashboardTab;

/// The six colours of the preview; content, not theme.
const SWATCHES: [[u8; 3]; 6] = [
    [194, 150, 130],
    [98, 122, 157],
    [87, 108, 67],
    [210, 62, 68],
    [22, 168, 118],
    [68, 118, 224],
];
const AXES: [&str; 6] = ["Red", "Yellow", "Green", "Cyan", "Blue", "Magenta"];
const LABEL: f32 = 190.0;
const PREVIEW: f32 = 260.0;
/// The neutral raw value of a six-axis control.
const NEUTRAL_AXIS: i32 = 127;

/// The inline row that is open under the preset actions.
#[derive(Default)]
pub enum Editor {
    #[default]
    Closed,
    SaveAs(String),
    Rename(String),
    Delete,
}

/// What waits for the answer to "Discard unsaved changes?".
#[derive(Debug, Clone, PartialEq)]
pub enum Pending {
    Profile(String),
    Preset(String),
    Display(String),
    View(DashboardTab),
    /// "Re-apply active profile" and "Fix differences now", with the reason for the log.
    Reapply(&'static str),
    SafeReset,
    Close,
}

pub struct Lab {
    /// The selected display by `MonitorSnap::id`: two of one model share their key.
    pub display: Option<String>,
    pub work: ColorPreset,
    pub dirty: bool,
    pub status: LabStatus,
    /// When the changed preset goes to the display.
    pub live_at: Option<Instant>,
    comparing: bool,
    pub editor: Editor,
    /// The editor was just opened, so its field takes the keyboard.
    fresh_editor: bool,
    pub pending: Option<Pending>,
    /// The question was just asked, so the view scrolls to it.
    pub fresh_question: bool,
}

impl Lab {
    pub fn new() -> Self {
        Self {
            display: None,
            work: model::neutral_preset(PRESET_NATURAL),
            dirty: false,
            status: LabStatus::default(),
            live_at: None,
            comparing: false,
            editor: Editor::Closed,
            fresh_editor: false,
            pending: None,
            fresh_question: false,
        }
    }

    /// What leaving the view forgets.
    pub fn close(&mut self) {
        self.dirty = false;
        self.live_at = None;
        self.comparing = false;
        self.editor = Editor::Closed;
        self.pending = None;
    }

    fn open(&mut self, editor: Editor) {
        self.editor = editor;
        self.fresh_editor = true;
    }
}

impl App {
    pub fn lab_monitor(&self) -> Option<&MonitorSnap> {
        self.known()
            .find(|m| Some(&m.id) == self.lab.display.as_ref())
    }

    /// Loads the preset of the active profile for the selected display into the controls,
    /// without applying it. Unsaved changes are never replaced.
    pub fn sync_lab(&mut self) {
        if self.lab.dirty {
            return;
        }
        if self.lab_monitor().is_none() {
            let first = self.known().next().map(|m| m.id.clone());
            if first.is_none() {
                return;
            }
            self.lab.display = first;
        }
        let Some(key) = self.lab_monitor().and_then(|m| m.key.clone()) else {
            return;
        };
        self.lab.work = model::lab_preset_for(&self.cfg, self.active.as_ref(), &key);
        self.lab.close();
        self.show_device_status();
    }

    /// What the selected display shows now.
    pub fn show_device_status(&mut self) {
        let Some(m) = self.lab_monitor() else { return };
        let status = if m.hdr_on {
            model::hdr_message(&m.name)
        } else {
            format!("{}: {}", m.name, m.gpu)
        };
        self.lab.status = LabStatus::note(status);
    }

    pub fn show_live(&self) {
        if let Some(m) = self.lab_monitor() {
            let gen = self.current_preview_gen();
            let _ = self
                .preview
                .send((gen, m.id.clone(), self.lab.work.clone()));
        }
    }

    pub fn changed(&mut self) {
        self.lab.dirty = true;
        self.lab.live_at = Some(Instant::now() + Duration::from_millis(120));
    }

    pub fn select_lab_display(&mut self, id: &str) {
        if self.lab.display.as_deref() == Some(id) {
            return;
        }
        if self.lab.dirty {
            self.ask(Pending::Display(id.to_string()));
            return;
        }
        self.bump_preview_gen();
        self.lab.display = Some(id.to_string());
        self.sync_lab();
    }

    /// Loads a preset and shows it on the display.
    pub fn use_preset(&mut self, name: &str) {
        if self.lab.dirty {
            self.ask(Pending::Preset(name.to_string()));
            return;
        }
        self.lab.work = self
            .cfg
            .find_preset(name)
            .cloned()
            .unwrap_or_else(|| model::neutral_preset(name));
        self.lab.editor = Editor::Closed;
        self.lab.live_at = None;
        self.show_live();
    }

    pub fn save_preset(&mut self, name: &str) {
        let name = name.trim().to_string();
        if name.is_empty() {
            self.lab.status = LabStatus::note("Enter a preset name first.");
            return;
        }
        let mut copy = self.lab.work.clone();
        copy.name = name.clone();
        let saved = self.save(|cfg| {
            let existing = cfg
                .color_presets
                .iter_mut()
                .find(|p| p.name.eq_ignore_ascii_case(&name));
            match existing {
                Some(p) => *p = copy.clone(),
                None => cfg.color_presets.push(copy.clone()),
            }
        });
        if let Err(e) = saved {
            self.lab.status = LabStatus::note(e);
            return;
        }
        self.backend
            .log(&format!("Color Lab: preset \"{name}\" saved"));
        self.lab.work = copy;
        self.lab.dirty = false;
        self.lab.live_at = None;
        self.lab.pending = None;
        self.lab.editor = Editor::Closed;
        self.lab.status = LabStatus::note(format!("Saved preset “{name}”."));
    }

    pub fn rename_preset(&mut self, new_name: &str) {
        let new_name = new_name.trim().to_string();
        let old = self.lab.work.name.clone();
        self.lab.editor = Editor::Closed;
        if new_name.is_empty() {
            self.lab.status = LabStatus::note("Enter a new preset name.");
            return;
        }
        if new_name == old {
            return;
        }
        let collision =
            self.cfg.color_presets.iter().any(|p| {
                p.name.eq_ignore_ascii_case(&new_name) && !p.name.eq_ignore_ascii_case(&old)
            });
        if collision {
            self.lab.status =
                LabStatus::note(format!("A preset named “{new_name}” already exists."));
            return;
        }
        let stored = self
            .cfg
            .color_presets
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&old));
        if !stored {
            self.lab.status = LabStatus::note("Save the preset before renaming it.");
            return;
        }
        let saved = self.save(|cfg| {
            if let Some(p) = cfg
                .color_presets
                .iter_mut()
                .find(|p| p.name.eq_ignore_ascii_case(&old))
            {
                p.name = new_name.clone();
            }
            for profile in &mut cfg.profiles {
                for s in profile.settings.values_mut() {
                    if s.color_preset
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case(&old))
                    {
                        s.color_preset = Some(new_name.clone());
                    }
                }
            }
        });
        self.lab.status = LabStatus::note(match saved {
            Ok(()) => {
                self.lab.work.name = new_name.clone();
                format!("Renamed to “{new_name}”.")
            }
            Err(e) => e,
        });
    }

    fn delete_preset(&mut self) {
        let name = self.lab.work.name.clone();
        self.lab.editor = Editor::Closed;
        if model::preset_in_use(&self.cfg, &name) {
            return;
        }
        if let Err(e) = self.save(|cfg| {
            cfg.color_presets
                .retain(|p| !p.name.eq_ignore_ascii_case(&name));
        }) {
            self.lab.status = LabStatus::note(e);
            return;
        }
        let fallback = self
            .cfg
            .color_presets
            .first()
            .map_or_else(|| PRESET_NATURAL.to_string(), |p| p.name.clone());
        self.lab.dirty = false;
        self.lab.live_at = None;
        self.lab.pending = None;
        self.use_preset(&fallback);
        self.lab.status = LabStatus::note(format!("Deleted preset “{name}”."));
    }

    pub fn open_save_as(&mut self) {
        let name = format!("{} 2", self.lab.work.name);
        self.lab.open(Editor::SaveAs(name));
    }

    pub fn open_rename(&mut self) {
        let name = self.lab.work.name.clone();
        self.lab.open(Editor::Rename(name));
    }

    pub fn open_delete(&mut self) {
        self.lab.open(Editor::Delete);
    }

    pub fn reset_preset(&mut self) {
        self.lab.work.adjust = ColorAdjust::default();
        self.lab.work.six_axis = Some(ColorPreset::neutral6());
        self.changed();
    }

    /// "Discard changes": do what was asked for.
    pub fn discard(&mut self) {
        let Some(pending) = self.lab.pending.take() else {
            return;
        };
        self.lab.dirty = false;
        match pending {
            Pending::Profile(name) => self.choose_profile(&name),
            Pending::Preset(name) => self.use_preset(&name),
            Pending::Display(id) => self.select_lab_display(&id),
            Pending::View(view) => self.enter(view),
            Pending::Reapply(reason) => {
                // The Displays view shows how it went.
                self.enter(DashboardTab::Overview);
                self.reapply_active(reason);
            }
            Pending::SafeReset => {
                self.enter(DashboardTab::Tools);
                self.safe_reset();
            }
            Pending::Close => self.close_now(),
        }
    }

    /// The shortcuts of the Color Lab.
    pub fn lab_keys(&mut self, ctx: &egui::Context) {
        let press =
            |modifiers: Modifiers, key: Key| ctx.input_mut(|i| i.consume_key(modifiers, key));
        // With Shift first: the plain shortcut would match it too.
        if press(Modifiers::COMMAND | Modifiers::SHIFT, Key::S) {
            self.open_save_as();
        }
        if press(Modifiers::COMMAND, Key::S) && self.lab.dirty {
            let name = self.lab.work.name.clone();
            self.save_preset(&name);
        }
        if press(Modifiers::NONE, Key::F2) {
            self.open_rename();
        }
        let open = self.lab.pending.is_some() || !matches!(self.lab.editor, Editor::Closed);
        if open && press(Modifiers::NONE, Key::Escape) {
            self.lab.pending = None;
            self.lab.editor = Editor::Closed;
        }
        if !App::typing(ctx) && press(Modifiers::NONE, Key::T) {
            if let Some(m) = self.lab_monitor() {
                self.backend.test_pattern(&m.gdi_name);
            }
        }
    }

    /// The known displays as a row of buttons. `reversed`: in a right to left layout.
    fn display_segments(&mut self, ui: &mut Ui, reversed: bool) {
        let t = widgets::tokens(ui);
        let mut displays: Vec<(String, String)> = self
            .known()
            .map(|m| (m.id.clone(), model::display_label(&self.monitors, m)))
            .collect();
        if reversed {
            displays.reverse();
        }
        let mut chosen = None;
        for (id, name) in &displays {
            let selected = self.lab.display.as_ref() == Some(id);
            let style = if selected {
                theme::strong()
            } else {
                theme::body()
            };
            let button = egui::Button::new(widgets::rich(name, style, t.text))
                .fill(if selected { t.surface_3 } else { t.surface_1 })
                .stroke(Stroke::new(1.0_f32, t.edge))
                .min_size(Vec2::new(0.0, 32.0));
            let response = ui.add(button);
            widgets::focus_ring(ui, &response, RADIUS);
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, name)
            });
            if response.clicked() {
                chosen = Some(id.clone());
            }
        }
        if let Some(id) = chosen {
            self.select_lab_display(&id);
        }
    }

    fn discard_question(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        if self.lab.pending.is_none() {
            return;
        }
        let words = format!("Discard unsaved changes to {}?", self.lab.work.name);
        if std::mem::take(&mut self.lab.fresh_question) {
            // Asked from anywhere in the view, also from far below.
            ui.scroll_to_cursor(Some(Align::TOP));
        }
        widgets::panel(ui, |ui| {
            widgets::notice(ui, icon::WARNING, t.warning, words);
            ui.horizontal_wrapped(|ui| {
                if Btn::new("Discard changes").show(ui).clicked() {
                    self.discard();
                }
                if Btn::new("Keep editing").quiet().show(ui).clicked() {
                    self.lab.pending = None;
                }
            });
        });
    }

    fn preset_panel(&mut self, ui: &mut Ui) {
        let names: Vec<String> = self
            .cfg
            .color_presets
            .iter()
            .map(|p| p.name.clone())
            .collect();
        widgets::panel(ui, |ui| {
            let mut chosen = None;
            ui.horizontal_wrapped(|ui| {
                for name in &names {
                    if widgets::chip(ui, name, *name == self.lab.work.name).clicked() {
                        chosen = Some(name.clone());
                    }
                }
            });
            if let Some(name) = chosen {
                self.use_preset(&name);
            }
            ui.horizontal_wrapped(|ui| {
                let save = Btn::new("Save")
                    .icon(icon::SAVE)
                    .primary_if(self.lab.dirty)
                    .tip("Save preset (Ctrl+S)");
                if save.show(ui).clicked() {
                    let name = self.lab.work.name.clone();
                    self.save_preset(&name);
                }
                let save_as = Btn::new("Save as…")
                    .icon(icon::ADD)
                    .tip("Save preset as (Ctrl+Shift+S)");
                if save_as.show(ui).clicked() {
                    self.open_save_as();
                }
                let rename = Btn::new("Rename…")
                    .icon(icon::RENAME)
                    .tip("Rename preset (F2)");
                if rename.show(ui).clicked() {
                    self.open_rename();
                }
                if Btn::new("Delete").icon(icon::DELETE).show(ui).clicked() {
                    self.open_delete();
                }
                if Btn::new("Reset to sRGB").quiet().show(ui).clicked() {
                    self.reset_preset();
                }
            });
            self.preset_editor(ui);
        });
    }

    fn preset_editor(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        let fresh = std::mem::take(&mut self.lab.fresh_editor);
        let mut confirmed: Option<String> = None;
        let mut cancel = false;
        let mut delete = false;
        match &mut self.lab.editor {
            Editor::Closed => return,
            Editor::Delete => {
                widgets::hairline(ui);
                let name = &self.lab.work.name;
                if model::preset_in_use(&self.cfg, name) {
                    let words = format!(
                        "“{name}” is still used by a profile. Change that assignment first."
                    );
                    widgets::notice(ui, icon::INFO, t.muted, words);
                    cancel = Btn::new("Cancel").quiet().show(ui).clicked();
                } else {
                    let words = format!("Delete the preset “{name}”?");
                    widgets::notice(ui, icon::WARNING, t.warning, words);
                    ui.horizontal_wrapped(|ui| {
                        delete = Btn::new("Delete").show(ui).clicked();
                        cancel = Btn::new("Cancel").quiet().show(ui).clicked();
                    });
                }
            }
            editor @ (Editor::SaveAs(_) | Editor::Rename(_)) => {
                let verb = if matches!(editor, Editor::Rename(_)) {
                    "Rename"
                } else {
                    "Save"
                };
                let (Editor::SaveAs(name) | Editor::Rename(name)) = editor else {
                    return;
                };
                widgets::hairline(ui);
                ui.horizontal_wrapped(|ui| {
                    let field = widgets::field(ui, "Name", name, 220.0, "", false);
                    if fresh {
                        field.request_focus();
                    }
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    ui.vertical(|ui| {
                        ui.add_space(19.0);
                        ui.horizontal(|ui| {
                            if Btn::new(verb).show(ui).clicked() || enter {
                                confirmed = Some(name.clone());
                            }
                            cancel = Btn::new("Cancel").quiet().show(ui).clicked();
                        });
                    });
                });
            }
        }
        if let Some(name) = confirmed {
            if matches!(self.lab.editor, Editor::Rename(_)) {
                self.rename_preset(&name);
            } else {
                self.save_preset(&name);
            }
        }
        if delete {
            self.delete_preset();
        }
        if cancel {
            self.lab.editor = Editor::Closed;
        }
    }

    /// One slider bound to the preset; a double click on its value resets it.
    fn control(&mut self, ui: &mut Ui, c: &Control) {
        let range = Range {
            min: c.min,
            max: c.max,
            step: c.step,
        };
        let mut value = (c.get)(&self.lab.work.adjust);
        let row = widgets::slider_row(ui, c.label, LABEL, &mut value, &range, c.shown);
        if row.reset {
            value = (c.get)(&ColorAdjust::default());
        }
        if row.changed || row.reset {
            (c.set)(&mut self.lab.work.adjust, value);
            self.changed();
        }
    }

    fn controls_panel(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        let six_axis = self.lab_monitor().is_some_and(|m| m.six_axis);
        widgets::panel(ui, |ui| {
            for c in &model::BASIC {
                self.control(ui, c);
            }
            let set = self.lab.work.brightness_percent.is_some();
            if widgets::toggle(ui, set, "Set brightness with preset").clicked() {
                self.lab.work.brightness_percent = (!set).then_some(50);
                self.changed();
            }
            if let Some(percent) = self.lab.work.brightness_percent {
                let range = Range {
                    min: 0.0,
                    max: 100.0,
                    step: 1.0,
                };
                let mut value = f64::from(percent);
                let row =
                    widgets::slider_row(ui, "Monitor brightness", LABEL, &mut value, &range, |v| {
                        format!("{v:.0} %")
                    });
                if row.reset {
                    value = 50.0;
                }
                if row.changed || row.reset {
                    self.lab.work.brightness_percent = Some(value.round() as i32);
                    self.changed();
                }
            }
            egui::CollapsingHeader::new(widgets::rich("Advanced", theme::strong(), t.text))
                .id_salt("lab-advanced")
                .show_unindented(ui, |ui| {
                    for c in &model::ADVANCED {
                        self.control(ui, c);
                    }
                    if six_axis {
                        self.six_axis(ui);
                    }
                });
        });
    }

    fn six_axis(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        ui.add_space(8.0);
        widgets::text(
            ui,
            "Six-axis saturation (monitor DDC)",
            theme::strong(),
            t.text,
        );
        let range = Range {
            min: 0.0,
            max: 255.0,
            step: 1.0,
        };
        let mut axes = self.lab.work.six_axis.unwrap_or(ColorPreset::neutral6());
        let mut moved = false;
        for (name, axis) in AXES.iter().zip(&mut axes) {
            let mut value = f64::from(*axis);
            let row = widgets::slider_row(ui, name, LABEL, &mut value, &range, |v| {
                format!("{:+}", v.round() as i32 - NEUTRAL_AXIS)
            });
            if row.reset {
                value = f64::from(NEUTRAL_AXIS);
            }
            if row.changed || row.reset {
                *axis = value.round() as i32;
                moved = true;
            }
        }
        if moved {
            self.lab.work.six_axis = Some(axes);
            self.changed();
        }
    }

    fn preview_panel(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        let adjust = self.lab.work.adjust.clone();
        let monitor = self
            .lab_monitor()
            .map(|m| (m.primaries, m.gdi_name.clone()));
        widgets::panel(ui, |ui| {
            widgets::split_row(
                ui,
                |ui| widgets::heading(ui, "Preview"),
                |ui| {
                    let kind = if adjust.needs_lut() {
                        "V2 · LUT"
                    } else {
                        "V1 · Matrix"
                    };
                    widgets::tag(ui, None, kind);
                },
            );
            swatches(ui, &adjust);
            ui.add_space(4.0);
            widgets::caption(ui, "Tone curve");
            tone_curve(ui, &t, &adjust);
            if let Some((primaries, _)) = &monitor {
                let matrix = build_matrix(&adjust, *primaries);
                let rows: Vec<String> = matrix
                    .iter()
                    .map(|r| format!("{:+.4}  {:+.4}  {:+.4}", r[0], r[1], r[2]))
                    .collect();
                widgets::text(ui, rows.join("\n"), theme::number(), t.muted);
            }
            self.compare_button(ui);
            let pattern = Btn::new("Open test pattern")
                .quiet()
                .icon(icon::EXPAND)
                .tip("Open test pattern (T)")
                .show(ui);
            if pattern.clicked() {
                if let Some((_, gdi)) = &monitor {
                    self.backend.test_pattern(gdi);
                }
            }
        });
    }

    /// While it is held, or `B`, the display shows plain sRGB.
    fn compare_button(&mut self, ui: &mut Ui) {
        let button = Btn::new("Hold to compare with sRGB")
            .primary_if(self.lab.comparing && !self.lab.dirty)
            .tip("Hold B")
            .show(ui);
        if self.focus == Some(Focus::Compare) {
            button.request_focus();
            button.scroll_to_me(Some(Align::Center));
            self.focus = None;
        }
        let typing = App::typing(ui.ctx());
        // Asked before `input`: both lock the context.
        let focused = button.has_focus();
        let held = button.is_pointer_button_down_on()
            || ui.input(|i| {
                (focused && i.key_down(Key::Space))
                    || (!typing && !self.palette.open && i.key_down(Key::B))
            });
        if held == self.lab.comparing {
            return;
        }
        self.lab.comparing = held;
        if held {
            self.lab.live_at = None;
            let mut neutral = model::neutral_preset("sRGB comparison");
            neutral.brightness_percent = None;
            if let Some(m) = self.lab_monitor() {
                let _ = self
                    .preview
                    .send((self.current_preview_gen(), m.id.clone(), neutral));
            }
        } else {
            self.show_live();
        }
    }

    fn use_in_profiles(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        let Some(key) = self.lab_monitor().and_then(|m| m.key.clone()) else {
            return;
        };
        let rows: Vec<(String, Option<String>)> = self
            .cfg
            .profiles
            .iter()
            .filter_map(|p| {
                let s = p.settings.get(&key)?;
                (s.hdr != Some(true)).then(|| (p.name.clone(), s.color_preset.clone()))
            })
            .collect();
        if rows.is_empty() {
            return;
        }
        let presets: Vec<String> = self
            .cfg
            .color_presets
            .iter()
            .map(|p| p.name.clone())
            .collect();
        let mut changed: Option<(String, Option<String>)> = None;
        widgets::panel(ui, |ui| {
            widgets::heading(ui, "Use in profiles");
            for (profile, current) in &rows {
                widgets::split_row(
                    ui,
                    |ui| {
                        widgets::cut_label(ui, profile, theme::body(), t.text);
                    },
                    |ui| {
                        let shown = current.clone().unwrap_or_else(|| "Off".into());
                        let width = (ui.available_width() * 0.5).min(220.0);
                        widgets::picker(ui, ("use", profile), shown, width, |ui| {
                            if ui.selectable_label(current.is_none(), "Off").clicked() {
                                changed = Some((profile.clone(), None));
                            }
                            for preset in &presets {
                                let on = current.as_ref() == Some(preset);
                                if ui.selectable_label(on, preset).clicked() {
                                    changed = Some((profile.clone(), Some(preset.clone())));
                                }
                            }
                        });
                    },
                );
            }
        });
        let Some((profile, preset)) = changed else {
            return;
        };
        let saved = self.save(|cfg| {
            if let Some(s) = cfg
                .profiles
                .iter_mut()
                .find(|p| p.name == profile)
                .and_then(|p| p.settings.get_mut(&key))
            {
                s.color_preset = preset.clone();
            }
        });
        let shown = preset.unwrap_or_else(|| "Off".into());
        self.lab.status = LabStatus::note(match saved {
            Ok(()) => format!("Saved: {profile} → {shown}."),
            Err(e) => e,
        });
    }

    pub fn color_lab_view(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        let beside = ui.available_width() >= 520.0;
        view_header(ui, "Color Lab", |ui| {
            if beside {
                self.display_segments(ui, true);
            }
        });
        if !beside {
            ui.horizontal_wrapped(|ui| self.display_segments(ui, false));
        }
        self.discard_question(ui);
        if !self.loaded {
            ui.horizontal(|ui| {
                widgets::spinner(ui);
                widgets::text(ui, "Reading displays…", theme::body(), t.muted);
            });
            return;
        }
        if self.lab_monitor().is_none() {
            // With unsaved changes the selection is not moved to another display.
            let words = if self.known().next().is_some() {
                "The selected display is not connected."
            } else {
                "No known displays found."
            };
            widgets::panel(ui, |ui| {
                widgets::text(ui, words, theme::body(), t.text);
            });
            return;
        }
        let status = self.lab.status.shown(self.lab.dirty);
        if !status.is_empty() {
            widgets::notice(ui, icon::INFO, t.muted, status);
        }
        self.preset_panel(ui);
        let width = ui.available_width();
        if width >= 640.0 {
            ui.horizontal_top(|ui| {
                let controls = width - PREVIEW - ui.spacing().item_spacing.x;
                for (width, preview) in [(controls, false), (PREVIEW, true)] {
                    ui.allocate_ui_with_layout(
                        Vec2::new(width, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(width);
                            if preview {
                                self.preview_panel(ui);
                            } else {
                                self.controls_panel(ui);
                            }
                        },
                    );
                }
            });
        } else {
            self.controls_panel(ui);
            self.preview_panel(ui);
        }
        self.use_in_profiles(ui);
    }
}

fn swatches(ui: &mut Ui, adjust: &ColorAdjust) {
    let t = widgets::tokens(ui);
    widgets::caption(ui, "sRGB");
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 48.0), Sense::hover());
    let gap = 4.0;
    let cell = (width - gap * (SWATCHES.len() as f32 - 1.0)) / SWATCHES.len() as f32;
    let color = |c: [u8; 3]| Color32::from_rgb(c[0], c[1], c[2]);
    for (i, &rgb) in SWATCHES.iter().enumerate() {
        let left = rect.left() + i as f32 * (cell + gap);
        let all = Rect::from_min_size(Pos2::new(left, rect.top()), Vec2::new(cell, 48.0));
        let top = Rect::from_min_max(all.min, Pos2::new(all.right(), all.center().y));
        let bottom = Rect::from_min_max(Pos2::new(left, all.center().y), all.max);
        let round = |top: f32, bottom: f32| Rounding {
            nw: top,
            ne: top,
            sw: bottom,
            se: bottom,
        };
        ui.painter()
            .rect_filled(top, round(RADIUS, 0.0), color(rgb));
        let preset = color(model::transformed(adjust, rgb));
        ui.painter().rect_filled(bottom, round(0.0, RADIUS), preset);
        ui.painter()
            .rect_stroke(all, Rounding::same(RADIUS), Stroke::new(1.0_f32, t.edge));
    }
    widgets::caption(ui, "Preset");
}

fn tone_curve(ui: &mut Ui, t: &Tokens, adjust: &ColorAdjust) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 96.0), Sense::hover());
    ui.painter().rect(
        rect,
        Rounding::same(RADIUS),
        t.bg,
        Stroke::new(1.0_f32, t.edge),
    );
    let inner = rect.shrink(8.0);
    ui.painter().line_segment(
        [inner.left_bottom(), inner.right_top()],
        Stroke::new(1.0_f32, t.edge_strong),
    );
    let points = model::tone_curve(adjust)
        .into_iter()
        .map(|(x, y)| {
            Pos2::new(
                inner.left() + x * inner.width(),
                inner.bottom() - y * inner.height(),
            )
        })
        .collect();
    ui.painter()
        .add(egui::Shape::line(points, Stroke::new(1.5_f32, t.text)));
}

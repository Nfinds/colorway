//! The start view: one state strip and one panel per display.

use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Layout, Stroke, Ui};

use super::app::{App, Focus};
use super::backend::MonitorSnap;
use super::model::{self, Strip, StripFacts};
use super::theme::{self, icon, Tokens, RADIUS_PANEL};
use super::widgets::{self, Btn, Range, Ring};
use super::DashboardTab;

const PERCENT: Range = Range {
    min: 0.0,
    max: 100.0,
    step: 1.0,
};

/// The title of a view with an optional control at the right.
pub fn view_header(ui: &mut Ui, title: &str, right: impl FnOnce(&mut Ui)) {
    let t = widgets::tokens(ui);
    widgets::split_row(
        ui,
        |ui| {
            ui.label(widgets::rich(title, theme::display(), t.text));
        },
        right,
    );
}

fn strip_frame(t: &Tokens) -> egui::Frame {
    egui::Frame::none()
        .stroke(Stroke::new(1.0_f32, t.edge))
        .rounding(RADIUS_PANEL)
        .inner_margin(egui::Margin::symmetric(14.0, 8.0))
}

/// The icon or ring of the strip, then the sentence; `right` sits at the end, or below in a
/// narrow window.
fn strip_row(
    ui: &mut Ui,
    left: impl FnOnce(&mut Ui),
    lines: &[(String, bool)],
    right: impl FnOnce(&mut Ui),
) {
    let t = widgets::tokens(ui);
    let below = ui.available_width() < 460.0;
    let sentences = |ui: &mut Ui| {
        ui.vertical(|ui| {
            ui.add_space(5.0);
            ui.spacing_mut().item_spacing.y = 4.0;
            for (words, secondary) in lines {
                let (style, color) = if *secondary {
                    (theme::label(), t.muted)
                } else {
                    (theme::body(), t.text)
                };
                widgets::text(ui, words.clone(), style, color);
            }
        });
    };
    let marker = |ui: &mut Ui| {
        ui.vertical(|ui| {
            ui.set_width(18.0);
            ui.add_space(6.0);
            left(ui);
        });
    };
    if below {
        ui.horizontal_top(|ui| {
            marker(ui);
            sentences(ui);
        });
        ui.horizontal(|ui| {
            ui.add_space(26.0);
            right(ui);
        });
    } else {
        ui.horizontal_top(|ui| {
            marker(ui);
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                right(ui);
                ui.with_layout(Layout::left_to_right(Align::Min), sentences);
            });
        });
    }
}

impl App {
    fn state_strip(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        let state = model::strip(&StripFacts {
            applying: self.applying.as_deref(),
            failed: &self.apply_errors,
            result: self.apply_result.as_ref().map(|r| r.0.as_str()),
            checking: self.checking,
            differences: &self.differences,
            displays: self.monitors.len(),
            profile: self.active_name(),
            checked_at: &self.checked_at,
            held_by: self.held_by(),
        });
        let mut retry = false;
        let mut fix = false;
        strip_frame(&t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(28.0);
            match state {
                Strip::Applying(words) => strip_row(
                    ui,
                    |ui| widgets::ring(ui, 18.0, Ring::Busy),
                    &[(words, false)],
                    |_| {},
                ),
                Strip::Failed(errors) => {
                    let lines: Vec<_> = errors.into_iter().map(|l| (l, false)).collect();
                    strip_row(
                        ui,
                        |ui| widgets::glyph(ui, icon::ERROR, 18.0, t.danger),
                        &lines,
                        |ui| retry = Btn::new("Try again").show(ui).clicked(),
                    );
                }
                Strip::Result(words) => strip_row(
                    ui,
                    |ui| widgets::ring(ui, 18.0, Ring::Closed),
                    &[(words, false)],
                    |_| {},
                ),
                Strip::Checking => strip_row(
                    ui,
                    widgets::spinner,
                    &[("Checking displays…".into(), false)],
                    |_| {},
                ),
                Strip::Differences { title, lines } => {
                    let mut all = vec![(title, false)];
                    all.extend(lines.into_iter().map(|l| (l, true)));
                    strip_row(
                        ui,
                        |ui| widgets::glyph(ui, icon::WARNING, 18.0, t.warning),
                        &all,
                        |ui| fix = Btn::new("Fix now").primary().show(ui).clicked(),
                    );
                }
                Strip::InSync { text, note } => strip_row(
                    ui,
                    |ui| widgets::ring(ui, 18.0, Ring::Active),
                    &[(text, false)],
                    |ui| {
                        // Only as wide as the note: a wrapping label would take the whole row.
                        let room = ui.available_width() * 0.5;
                        let note = widgets::elided(ui, &note, theme::label(), t.muted, room);
                        let size = note.size() + egui::vec2(0.0, 12.0);
                        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                        ui.painter()
                            .galley(rect.min + egui::vec2(0.0, 6.0), note, t.muted);
                    },
                ),
            }
        });
        if retry || fix {
            self.reapply_active("window fix");
        }
    }

    fn display_panel(&mut self, ui: &mut Ui, index: usize) {
        let t = widgets::tokens(ui);
        let Some(m) = self.monitors.get(index).cloned() else {
            return;
        };
        let narrow = ui.available_width() < 560.0;
        widgets::panel(ui, |ui| {
            widgets::split_row(
                ui,
                |ui| {
                    widgets::glyph(ui, icon::MONITOR, 20.0, t.text);
                    let gdi = m.gdi_name.trim_start_matches(r"\\.\");
                    let ids = format!("{gdi} · {}", m.target_id);
                    // The name leaves room for the numbers, but keeps most of the row.
                    let numbers =
                        widgets::elided(ui, &ids, theme::number(), t.faint, f32::INFINITY);
                    let all = ui.available_width();
                    let room = all - numbers.size().x - ui.spacing().item_spacing.x;
                    let room = room.max(all * 0.7);
                    widgets::cut_label_within(ui, &m.name, theme::title(), t.text, room);
                    widgets::cut_label(ui, &ids, theme::number(), t.faint);
                },
                |ui| {
                    let hdr = (m.mode == "HDR").then_some(icon::BRIGHTNESS);
                    widgets::tag(ui, hdr, &model::mode_tag(m.mode_ok, m.mode, m.bits));
                },
            );
            self.brightness_row(ui, index, &m);
            widgets::hairline(ui);
            self.facts(ui, &m, narrow);
            ui.add_space(4.0);
            self.display_actions(ui, &m, narrow);
        });
    }

    fn brightness_row(&mut self, ui: &mut Ui, index: usize, m: &MonitorSnap) {
        let shown = m.brightness.and_then(model::percent);
        let (Some(mut value), Some((raw, max))) = (shown, m.brightness) else {
            widgets::caption(
                ui,
                if m.hdr_on {
                    "The monitor locks brightness in HDR."
                } else {
                    "This display does not report brightness over DDC/CI."
                },
            );
            return;
        };
        let row = widgets::slider_row(ui, "Brightness", 72.0, &mut value, &PERCENT, |v| {
            format!("{v:.0} %")
        });
        if self.focus == Some(Focus::Brightness(m.id.clone())) {
            row.response.request_focus();
            row.response.scroll_to_me(Some(Align::Center));
            self.focus = None;
        }
        row.response.on_hover_text(format!("{raw}/{max}"));
        if row.changed {
            let percent = value.round() as i32;
            let want = (f64::from(max) * value / 100.0).round() as u32;
            if let Some(snap) = self.monitors.get_mut(index) {
                snap.brightness = Some((want, max));
            }
            // Written after a short pause, so dragging does not flood the monitor.
            let due = Instant::now() + Duration::from_millis(150);
            self.brightness.insert(m.id.clone(), (percent, due));
        }
    }

    fn facts(&mut self, ui: &mut Ui, m: &MonitorSnap, narrow: bool) {
        let t = widgets::tokens(ui);
        let (gpu, why) = model::gpu_fact(&m.gpu);
        let acm = if m.acm_on { "On" } else { "Off" };
        let contrast = m
            .contrast
            .map_or_else(|| "—".into(), |(c, max)| format!("{c} / {max}"));
        let mut facts = vec![
            ("GPU color", gpu),
            ("Auto color (ACM)", acm.to_string()),
            ("Contrast", contrast),
            ("ICC profile", m.app_profile.clone()),
        ];
        let has_signature = m.key.as_ref().is_some_and(|key| {
            let def = self.cfg.monitors.iter().find(|d| &d.key == key);
            def.is_some_and(|d| !d.mode_signatures.is_empty())
        });
        if has_signature {
            let mode = m.detected_mode.clone();
            let mode = mode.filter(|m| m != "unknown");
            facts.push(("Monitor mode", mode.unwrap_or_else(|| "Unknown".into())));
        }
        let columns = if narrow { 2 } else { facts.len().min(5) };
        let gap = 12.0;
        let width = (ui.available_width() - gap * (columns as f32 - 1.0)) / columns as f32;
        for row in facts.chunks(columns) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (name, value) in row {
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        widgets::cut_label(ui, name, theme::label(), t.faint);
                        let style = if *name == "Contrast" {
                            // The mono font sits higher than the text font.
                            ui.add_space(2.0);
                            theme::number()
                        } else {
                            theme::body()
                        };
                        widgets::cut_label(ui, value, style, t.text);
                    });
                }
            });
        }
        if let Some(why) = why {
            widgets::caption(ui, format!("GPU color is not readable: {why}"));
        }
    }

    fn display_actions(&mut self, ui: &mut Ui, m: &MonitorSnap, narrow: bool) {
        let t = widgets::tokens(ui);
        let Some(key) = m.key.clone() else {
            widgets::caption(ui, "Not part of any profile.");
            return;
        };
        let sets = self
            .active
            .as_ref()
            .and_then(|p| model::profile_sets(p, &key));
        let mut open = false;
        let mut pattern = false;
        let mut buttons = |ui: &mut Ui| {
            open = Btn::new("Open in Color Lab")
                .icon(icon::PALETTE)
                .show(ui)
                .clicked();
            pattern = Btn::new("Open test pattern")
                .quiet()
                .icon(icon::EXPAND)
                .show(ui)
                .clicked();
        };
        if narrow {
            ui.horizontal_wrapped(buttons);
            if let Some(words) = sets {
                widgets::caption(ui, words);
            }
        } else {
            ui.horizontal(|ui| {
                buttons(ui);
                if let Some(words) = sets {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        widgets::cut_label(ui, &words, theme::label(), t.muted);
                    });
                }
            });
        }
        if open {
            self.open_in_lab(&m.id);
        }
        if pattern {
            self.backend.test_pattern(&m.gdi_name);
        }
    }

    /// Selects the display by its id: an index would be wrong when an unknown display comes
    /// first, and the key is the same for two of one model.
    pub fn open_in_lab(&mut self, id: &str) {
        if self.view == DashboardTab::Lab {
            self.select_lab_display(id);
        } else {
            self.lab.display = Some(id.to_string());
            self.go(DashboardTab::Lab);
        }
    }

    pub fn displays_view(&mut self, ui: &mut Ui) {
        let t = widgets::tokens(ui);
        view_header(ui, "Displays", |ui| {
            let again = Btn::new("Check again")
                .quiet()
                .icon(icon::REFRESH)
                .tip("Check again (F5)")
                .show(ui);
            if again.clicked() {
                self.check_again();
            }
        });
        if !self.loaded {
            ui.horizontal(|ui| {
                widgets::spinner(ui);
                widgets::text(ui, "Reading displays…", theme::body(), t.muted);
            });
            return;
        }
        if self.monitors.is_empty() {
            widgets::panel(ui, |ui| {
                widgets::text(ui, "No displays found.", theme::strong(), t.text);
                widgets::caption(ui, "Connect a display, then choose Check again.");
            });
            return;
        }
        self.state_strip(ui);
        if self
            .monitors
            .iter()
            .all(|m| matches!(m.gpu, crate::engine::GpuColor::Unreadable(_)))
        {
            ui.add_space(6.0);
            widgets::caption(
                ui,
                "GPU color (NVAPI) is unavailable on these displays. HDR, ACM, ICC profiles and DDC/CI brightness still work.",
            );
        }
        for index in 0..self.monitors.len() {
            ui.add_space(8.0);
            self.display_panel(ui, index);
        }
    }
}

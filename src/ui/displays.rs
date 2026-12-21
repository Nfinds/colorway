//! Command Desk Overview: 5-second Hero Profile Band, Auto + Pause cluster, contextual
//! drift strip and spatial 2-column Display Deck with 6-cell hairline matrix, neutral
//! brightness sliders and expandable anonymized EDID 1.4 / CTA-861.3 + opt-in 0x60 details.

use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Layout, Rounding, Sense, Stroke, Ui, Vec2, WidgetInfo, WidgetType,
};

use crate::config::ProfileDef;
use crate::display::ALLOWED_INPUT_SOURCES;

use super::app::{App, Focus};
use super::backend::MonitorSnap;
use super::model::{self, Strip, StripFacts};
use super::shell::AUTO_HOTKEY;
use super::theme::{self, icon, RADIUS, RADIUS_PANEL};
use super::widgets::{self, Btn, Range, Ring};
use super::DashboardTab;

/// The title of a secondary view with an optional control at the right.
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

fn mode_pill(ui: &mut Ui, text: &str, accent: bool, warn: bool) {
    let t = widgets::tokens(ui);
    let border = if warn {
        t.warning
    } else if accent {
        t.accent
    } else {
        t.edge_strong
    };
    let fg = if warn {
        t.warning
    } else if accent {
        t.text
    } else {
        t.muted
    };
    egui::Frame::none()
        .fill(t.surface_2)
        .stroke(Stroke::new(1.0_f32, border))
        .rounding(Rounding::same(4.0))
        .inner_margin(egui::Margin::symmetric(6.0, 2.0))
        .show(ui, |ui| {
            ui.label(widgets::rich(text, theme::key(), fg));
        });
}

fn profile_mode(p: &ProfileDef) -> &'static str {
    if p.uses_hdr() {
        "HDR"
    } else if p.settings.values().any(|s| s.wcg == Some(true)) {
        "ACM"
    } else {
        "SDR"
    }
}

fn profile_summary(p: &ProfileDef) -> String {
    if p.uses_hdr() {
        let count = p.settings.values().filter(|s| s.hdr == Some(true)).count();
        return if count == 1 {
            "HDR on · 1 display".into()
        } else {
            format!("HDR on · {count} displays")
        };
    }
    let preset = p
        .settings
        .values()
        .find_map(|s| s.color_preset.as_deref())
        .filter(|s| !s.is_empty());
    match preset {
        Some(name) => format!("sRGB · {name}"),
        None => "Standard SDR".into(),
    }
}

fn matrix_cell(ui: &mut Ui, width: f32, key: &str, value: &str, color: egui::Color32) {
    let t = widgets::tokens(ui);
    ui.vertical(|ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 1.0;
        widgets::cut_label(ui, key, theme::key(), t.faint);
        widgets::cut_label(ui, value, theme::number(), color);
    });
}

fn format_eotfs(e: &crate::edid::HdrEotfs) -> String {
    let mut parts = Vec::new();
    if e.sdr {
        parts.push("SDR");
    }
    if e.st2084_pq {
        parts.push("PQ");
    }
    if e.hlg {
        parts.push("HLG");
    }
    if e.traditional_hdr {
        parts.push("TradHDR");
    }
    if parts.is_empty() {
        "None".into()
    } else {
        parts.join(" · ")
    }
}

impl App {
    fn profile_card_height(&self, ui: &Ui, profile: &ProfileDef, width: f32) -> f32 {
        let active = self.active_name() == profile.name;
        let name_w = (width - 92.0).max(54.0);
        let galley = widgets::wrapped(
            ui,
            &profile.name,
            if active {
                theme::strong()
            } else {
                theme::body()
            },
            widgets::tokens(ui).text,
            name_w,
            2,
        );
        (galley.size().y + 44.0).max(66.0)
    }

    fn profile_card(&mut self, ui: &mut Ui, profile: &ProfileDef, width: f32, row_h: f32) {
        let t = widgets::tokens(ui);
        let active = self.active_name() == profile.name;
        let queued = self.queued.as_ref() == Some(&profile.name);
        let ring = self.profile_ring(ui, &profile.name);
        let mode = profile_mode(profile);
        let summary = if queued {
            "Up next".to_string()
        } else {
            profile_summary(profile)
        };
        let hotkey = profile.hotkey.as_deref().unwrap_or("");

        let (name_w, badge_w) = ((width - 92.0).max(54.0), 40.0);
        let name_galley = widgets::wrapped(
            ui,
            &profile.name,
            if active {
                theme::strong()
            } else {
                theme::body()
            },
            t.text,
            name_w,
            2,
        );
        let card_h = row_h.max(name_galley.size().y + 44.0);
        let (rect, response) = ui.allocate_exact_size(Vec2::new(width, card_h), Sense::click());
        let fill = if active {
            t.bg
        } else if response.hovered() {
            t.surface_2
        } else {
            t.surface_1
        };
        let stroke = if active {
            Stroke::new(1.5_f32, t.accent)
        } else if response.hovered() {
            Stroke::new(1.0_f32, t.edge_strong)
        } else {
            Stroke::new(1.0_f32, t.edge)
        };
        let draw_rect = if response.is_pointer_button_down_on() {
            rect.shrink(1.0)
        } else {
            rect
        };
        ui.painter()
            .rect(draw_rect, Rounding::same(RADIUS_PANEL), fill, stroke);

        // Ring-only active indicator (never a filled dot!).
        let ring_center = egui::pos2(draw_rect.left() + 18.0, draw_rect.top() + 21.0);
        widgets::paint_ring(ui, ring_center, 12.0, ring);

        let name_pos = egui::pos2(draw_rect.left() + 31.0, draw_rect.top() + 12.0);
        ui.painter().galley(name_pos, name_galley, t.text);

        // Mode pill (HDR / ACM / SDR) top-right
        let pill_rect = egui::Rect::from_min_size(
            egui::pos2(draw_rect.right() - badge_w - 8.0, draw_rect.top() + 11.0),
            Vec2::new(38.0, 19.0),
        );
        ui.painter().rect(
            pill_rect,
            Rounding::same(4.0),
            t.surface_2,
            Stroke::new(1.0_f32, if active { t.accent } else { t.edge_strong }),
        );
        let mg = ui.fonts(|f| {
            f.layout_no_wrap(
                mode.to_owned(),
                theme::key().resolve(ui.style()),
                if active { t.text } else { t.muted },
            )
        });
        ui.painter().galley(
            egui::pos2(
                pill_rect.center().x - mg.size().x / 2.0,
                pill_rect.center().y - mg.size().y / 2.0,
            ),
            mg,
            t.text,
        );

        // Bottom row: summary + hotkey chip (elided so long hotkeys never overflow card)
        let bottom_y = draw_rect.bottom() - 22.0;
        let hk_galley = widgets::elided(
            ui,
            hotkey,
            theme::key(),
            t.faint,
            (draw_rect.width() * 0.45).max(40.0),
        );
        let hk_reserve = if hotkey.is_empty() {
            0.0
        } else {
            hk_galley.size().x + 14.0
        };
        let sum_g = widgets::elided(
            ui,
            &summary,
            theme::label(),
            t.muted,
            (draw_rect.width() - 28.0 - hk_reserve).max(40.0),
        );
        ui.painter().galley(
            egui::pos2(draw_rect.left() + 14.0, bottom_y),
            sum_g,
            t.muted,
        );
        if !hotkey.is_empty() {
            ui.painter().galley(
                egui::pos2(
                    draw_rect.right() - 12.0 - hk_galley.size().x,
                    bottom_y + 1.0,
                ),
                hk_galley,
                t.faint,
            );
        }

        widgets::focus_ring(ui, &response, RADIUS_PANEL);
        response.widget_info(|| {
            WidgetInfo::selected(WidgetType::RadioButton, true, active, &profile.name)
        });
        let tip = format!(
            "{}\n{}",
            profile.name,
            model::profile_lines(&self.cfg, profile)
        );
        if response.on_hover_text(tip).clicked() {
            self.choose_profile(&profile.name);
        }
    }

    fn auto_pause_cluster(&mut self, ui: &mut Ui, width: f32) {
        let t = widgets::tokens(ui);
        let paused_secs = self.paused_remaining_secs();
        let paused_mins = paused_secs.div_ceil(60);
        let tray = self.tray_running();

        ui.allocate_ui_with_layout(Vec2::new(width, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            egui::Frame::none()
                .fill(t.surface_1)
                .stroke(Stroke::new(
                    1.0_f32,
                    if paused_mins > 0 { t.warning } else { t.edge },
                ))
                .rounding(RADIUS_PANEL)
                .inner_margin(egui::Margin::symmetric(12.0, 8.0))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        let inner_w = (width - 24.0).max(120.0);
                        ui.set_width(inner_w);
                        ui.spacing_mut().item_spacing.y = 5.0;
                        if widgets::toggle_row(ui, self.auto, "Auto switch", AUTO_HOTKEY, inner_w)
                            .clicked()
                        {
                            self.set_auto(!self.auto);
                        }
                        let (sub, col) = if paused_mins > 0 {
                            (format!("Paused ({paused_mins}m left)"), t.warning)
                        } else if self.auto {
                            ("Watching foreground & Jellyfin".into(), t.muted)
                        } else {
                            ("Off — manual switching only".into(), t.faint)
                        };
                        widgets::cut_label_within(ui, &sub, theme::label(), col, inner_w);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            widgets::text(ui, "PAUSE", theme::key(), t.faint);
                            ui.add_space(2.0);
                            for (lbl, mins) in [("30m", 30u64), ("2h", 120u64)] {
                                let btn = Btn::new(lbl)
                                    .quiet()
                                    .enabled_if(
                                        tray && self.auto,
                                        if !tray {
                                            "Tray not running"
                                        } else {
                                            "Auto switch is off"
                                        },
                                    )
                                    .tip("Pause automatic switching temporarily")
                                    .show(ui);
                                if btn.clicked() {
                                    self.pause_auto(mins);
                                }
                            }
                            if paused_mins > 0 {
                                let clr = Btn::new("Resume")
                                    .quiet()
                                    .enabled_if(tray, "Tray not running")
                                    .show(ui);
                                if clr.clicked() {
                                    self.pause_auto(0);
                                }
                            }
                        });
                    });
                });
        });
    }

    fn hero_band(&mut self, ui: &mut Ui) {
        let profiles = self.cfg.profiles.clone();
        let avail = ui.available_width();
        let side_by_side = avail >= 840.0;
        let cluster_w = 228.0;
        let gap = 12.0;

        let draw_profiles = |this: &mut Self, ui: &mut Ui, w: f32| {
            let cols = if w >= 620.0 {
                3
            } else if w >= 360.0 {
                2
            } else {
                1
            };
            let card_gap = 10.0;
            let card_w = (w - card_gap * (cols as f32 - 1.0)) / cols as f32;
            for chunk in profiles.chunks(cols) {
                let row_h = chunk
                    .iter()
                    .map(|p| this.profile_card_height(ui, p, card_w))
                    .fold(66.0_f32, f32::max);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = card_gap;
                    for p in chunk {
                        this.profile_card(ui, p, card_w, row_h);
                    }
                });
            }
        };

        if side_by_side {
            let cards_w = avail - cluster_w - gap;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.vertical(|ui| {
                    ui.set_width(cards_w);
                    draw_profiles(self, ui, cards_w);
                });
                self.auto_pause_cluster(ui, cluster_w);
            });
        } else {
            draw_profiles(self, ui, avail);
            ui.add_space(4.0);
            self.auto_pause_cluster(ui, avail);
        }
    }

    fn drift_strip(&mut self, ui: &mut Ui) {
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
        // Command Desk hides the banner when cleanly In Sync (0 bloat — status lives in 36px footer).
        if matches!(state, Strip::InSync { .. }) {
            return;
        }
        let mut retry = false;
        let mut fix = false;
        let border = match state {
            Strip::Failed(_) => t.danger,
            Strip::Differences { .. } => t.warning,
            _ => t.edge_strong,
        };
        egui::Frame::none()
            .fill(t.surface_1)
            .stroke(Stroke::new(1.0_f32, border))
            .rounding(RADIUS)
            .inner_margin(egui::Margin::symmetric(12.0, 8.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                match state {
                    Strip::Applying(words) => {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            widgets::ring(ui, 16.0, Ring::Busy);
                            widgets::text(ui, words, theme::body(), t.text);
                        });
                    }
                    Strip::Checking => {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            widgets::spinner(ui);
                            widgets::text(ui, "Checking displays…", theme::body(), t.muted);
                        });
                    }
                    Strip::Result(words) => {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            widgets::ring(ui, 16.0, Ring::Closed);
                            widgets::text(ui, words, theme::body(), t.text);
                        });
                    }
                    Strip::Failed(errors) => {
                        widgets::split_row(
                            ui,
                            |ui| {
                                ui.vertical(|ui| {
                                    for line in errors {
                                        widgets::text(ui, line, theme::body(), t.danger);
                                    }
                                });
                            },
                            |ui| retry = Btn::new("Try again").show(ui).clicked(),
                        );
                    }
                    Strip::Differences { title, lines } => {
                        widgets::split_row(
                            ui,
                            |ui| {
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    widgets::glyph(ui, icon::WARNING, 15.0, t.warning);
                                    ui.vertical(|ui| {
                                        widgets::text(ui, title, theme::strong(), t.text);
                                        for l in lines {
                                            widgets::caption(ui, l);
                                        }
                                    });
                                });
                            },
                            |ui| fix = Btn::new("Fix now").primary().show(ui).clicked(),
                        );
                    }
                    Strip::InSync { .. } => {}
                }
            });
        if retry || fix {
            self.reapply_active("window fix");
        }
    }

    fn display_card(&mut self, ui: &mut Ui, index: usize, width: f32) {
        let t = widgets::tokens(ui);
        let Some(m) = self.monitors.get(index).cloned() else {
            return;
        };
        let drift_prefix = format!("{}:", m.name);
        let has_drift = self
            .differences
            .iter()
            .any(|d| d.starts_with(&drift_prefix));
        let expanded = self.expanded_displays.contains(&m.id);

        ui.allocate_ui_with_layout(Vec2::new(width, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            egui::Frame::none()
                .fill(t.surface_1)
                .stroke(Stroke::new(
                    1.0_f32,
                    if has_drift { t.warning } else { t.edge },
                ))
                .rounding(RADIUS_PANEL)
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing.y = 0.0;

                        // Card header (`t.bg` surface)
                        let mut open_lab = false;
                        let mut open_pattern = false;
                        egui::Frame::none()
                            .fill(t.bg)
                            .rounding(Rounding {
                                nw: RADIUS_PANEL,
                                ne: RADIUS_PANEL,
                                sw: 0.0,
                                se: 0.0,
                            })
                            .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                            .show(ui, |ui| {
                                ui.set_width((width - 28.0).max(120.0));
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    widgets::glyph(ui, icon::MONITOR, 18.0, t.text);
                                    let gdi = m.gdi_name.trim_start_matches(r"\\.\");
                                    let ids = format!("{gdi} · {}", m.target_id);
                                    let actions_reserve = 160.0;
                                    let title_room =
                                        (ui.available_width() - actions_reserve).max(80.0);
                                    ui.vertical(|ui| {
                                        ui.set_width(title_room);
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        widgets::cut_label_within(
                                            ui,
                                            &m.name,
                                            theme::strong(),
                                            t.text,
                                            title_room,
                                        );
                                        widgets::cut_label_within(
                                            ui,
                                            &ids,
                                            theme::key(),
                                            t.faint,
                                            title_room,
                                        );
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        open_pattern = Btn::new("Pattern")
                                            .quiet()
                                            .tip("Open full-screen test pattern")
                                            .show(ui)
                                            .clicked();
                                        open_lab = Btn::new("Tune")
                                            .icon(icon::PALETTE)
                                            .tip("Open in Color Lab")
                                            .show(ui)
                                            .clicked();
                                    });
                                });
                            });
                        widgets::hairline(ui);

                        // 6-cell hairline status matrix (3 × 2)
                        let (gpu, _why) = model::gpu_fact(&m.gpu);
                        let mode_val = if !m.mode_ok {
                            "Unknown"
                        } else if m.hdr_on {
                            "HDR"
                        } else if m.acm_on {
                            "ACM/WCG"
                        } else {
                            "SDR"
                        };
                        let mode_col = if !m.mode_ok || m.policy_limited {
                            t.warning
                        } else if m.hdr_on {
                            t.accent
                        } else {
                            t.text
                        };
                        let bits_val = if m.bits > 0 {
                            format!("{}-bit", m.bits)
                        } else {
                            "—".into()
                        };
                        let hdr_cap = if m.hdr_on {
                            "Active"
                        } else if m.policy_limited {
                            "Policy block"
                        } else if m.hdr_supported {
                            "Ready"
                        } else {
                            "Unsupported"
                        };
                        let hdr_cap_col = if m.policy_limited {
                            t.warning
                        } else if m.hdr_on {
                            t.accent
                        } else {
                            t.muted
                        };
                        let osd_or_input = m
                            .detected_mode
                            .as_deref()
                            .filter(|s| *s != "unknown")
                            .map(String::from)
                            .unwrap_or_else(|| {
                                if m.allow_input_switch {
                                    "0x60 opt-in".into()
                                } else {
                                    "0x60 off".into()
                                }
                            });
                        let cell_w = ((width - 28.0 - 24.0) / 3.0).max(60.0);
                        egui::Frame::none()
                            .inner_margin(egui::Margin::symmetric(14.0, 9.0))
                            .show(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.set_width((width - 28.0).max(120.0));
                                    ui.spacing_mut().item_spacing.y = 8.0;
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 12.0;
                                        matrix_cell(ui, cell_w, "MODE", mode_val, mode_col);
                                        matrix_cell(ui, cell_w, "DEPTH", &bits_val, t.text);
                                        matrix_cell(ui, cell_w, "HDR CAP", hdr_cap, hdr_cap_col);
                                    });
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 12.0;
                                        matrix_cell(ui, cell_w, "ICC", &m.app_profile, t.text);
                                        matrix_cell(ui, cell_w, "GPU COLOR", &gpu, t.text);
                                        matrix_cell(
                                            ui,
                                            cell_w,
                                            "OSD / INPUT",
                                            &osd_or_input,
                                            t.muted,
                                        );
                                    });
                                });
                            });
                        widgets::hairline(ui);

                        // Neutral brightness slider + expandable EDID / 0x60 drawer
                        egui::Frame::none()
                            .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                            .show(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.set_width((width - 28.0).max(120.0));
                                    ui.spacing_mut().item_spacing.y = 8.0;
                                    self.brightness_row(ui, index, &m);
                                    ui.horizontal(|ui| {
                                        let toggle_lbl = if expanded {
                                            "Hide EDID & Input 0x60"
                                        } else {
                                            "EDID & Input 0x60"
                                        };
                                        if Btn::new(toggle_lbl).quiet().show(ui).clicked() {
                                            if expanded {
                                                self.expanded_displays.remove(&m.id);
                                            } else {
                                                self.expanded_displays.insert(m.id.clone());
                                            }
                                        }
                                        if let Some(nits) =
                                            m.edid.hdr.as_ref().and_then(|h| h.max_luminance_nits)
                                        {
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    mode_pill(
                                                        ui,
                                                        &format!("{nits:.0} nits peak"),
                                                        m.hdr_on,
                                                        false,
                                                    );
                                                },
                                            );
                                        }
                                    });
                                    if expanded {
                                        widgets::hairline(ui);
                                        self.display_details(ui, &m);
                                    }
                                });
                            });

                        if open_lab {
                            self.open_in_lab(&m.id);
                        }
                        if open_pattern {
                            self.backend.test_pattern(&m.gdi_name);
                        }
                    });
                });
        });
    }

    fn display_details(&mut self, ui: &mut Ui, m: &MonitorSnap) {
        let t = widgets::tokens(ui);
        let contrast_txt = m
            .contrast
            .map_or_else(|| "—".into(), |(c, max)| format!("{c}/{max}"));
        let profile_target = m
            .key
            .as_deref()
            .and_then(|k| self.active.as_ref().and_then(|p| model::profile_sets(p, k)))
            .unwrap_or_else(|| "Not in active profile".into());
        let mhc2_txt = match m.mhc2_supported {
            Some(true) => "yes",
            Some(false) => "no",
            None => "unknown",
        };
        widgets::text(
            ui,
            format!(
                "{} · Contrast {contrast_txt} · ACM: {} · MHC2: {mhc2_txt} · {profile_target}",
                model::mode_tag(m.mode_ok, m.mode, m.bits),
                if m.wcg_supported { "yes" } else { "no" },
            ),
            theme::label(),
            t.muted,
        );
        let ver = m.edid.edid_version.as_deref().unwrap_or("-");
        let ck = if m.edid.checksum_ok {
            "OK"
        } else {
            m.edid.status
        };
        widgets::text(
            ui,
            format!(
                "EDID {ver} · {} blocks · checksum {ck} (no serials exposed)",
                m.edid.blocks
            ),
            theme::number(),
            t.muted,
        );
        if let Some(hdr) = &m.edid.hdr {
            let peak = hdr
                .max_luminance_nits
                .map_or("—".into(), |n| format!("{n:.0} cd/m²"));
            let avg = hdr
                .max_frame_avg_nits
                .map_or("—".into(), |n| format!("{n:.0} cd/m²"));
            widgets::text(
                ui,
                format!(
                    "CTA-861.3: {} · Peak {peak} · Frame avg {avg}",
                    format_eotfs(&hdr.eotfs)
                ),
                theme::label(),
                t.muted,
            );
        }
        if let Some(warn) = m.edid.srgb_warning {
            widgets::text(ui, warn, theme::label(), t.warning);
        }
        if m.hdr_user_enabled && !m.hdr_on {
            widgets::text(
                ui,
                "Note: Windows HDR user flag is set, but active color mode is SDR.",
                theme::label(),
                t.warning,
            );
        }
        widgets::hairline(ui);
        if m.allow_input_switch {
            widgets::caption(
                ui,
                "Input source (VCP 0x60 opt-in · 0xD6 power-off blocked):",
            );
            let mut chosen = None;
            let applying = self.applying.is_some();
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (code, label) in ALLOWED_INPUT_SOURCES {
                    if Btn::new(label)
                        .quiet()
                        .enabled_if(!applying, "Profile switch in progress")
                        .show(ui)
                        .clicked()
                    {
                        chosen = Some(*code);
                    }
                }
            });
            if let Some(code) = chosen {
                self.switch_input(m.id.clone(), code);
            }
        } else {
            widgets::caption(
                ui,
                "Input switch (VCP 0x60): disabled by default. Set \"AllowInputSwitch\": true in \
                 config.json to opt in. Power-off (0xD6) is always blocked.",
            );
        }
    }

    fn brightness_row(&mut self, ui: &mut Ui, index: usize, m: &MonitorSnap) {
        let shown = m.brightness.and_then(model::percent);
        let (Some(mut value), Some((raw, max))) = (shown, m.brightness) else {
            widgets::caption(
                ui,
                if m.hdr_on {
                    "The monitor locks brightness over DDC/CI in HDR."
                } else {
                    "This display does not report brightness over DDC/CI."
                },
            );
            return;
        };
        let (lo_raw, hi_raw) = m.brightness_bounds;
        let lo = lo_raw.clamp(0, 100);
        let hi = hi_raw.clamp(0, 100);
        let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        let range = Range {
            min: f64::from(lo),
            max: f64::from(hi),
            step: 1.0,
        };
        value = value.clamp(range.min, range.max);
        let row = widgets::slider_row(ui, "Brightness", 72.0, &mut value, &range, |v| {
            format!("{v:.0} %")
        });
        if self.focus == Some(Focus::Brightness(m.id.clone())) {
            row.response.request_focus();
            row.response.scroll_to_me(Some(Align::Center));
            self.focus = None;
        }
        row.response
            .on_hover_text(format!("{raw}/{max} (bounds {lo}–{hi} %)"));
        if row.changed {
            let percent = value.round() as i32;
            let want = (f64::from(max) * value / 100.0).round() as u32;
            if let Some(snap) = self.monitors.get_mut(index) {
                snap.brightness = Some((want, max));
            }
            let due = Instant::now() + Duration::from_millis(150);
            self.brightness.insert(m.id.clone(), (percent, due));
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
        self.hero_band(ui);
        ui.add_space(4.0);
        if !self.loaded {
            ui.horizontal(|ui| {
                widgets::spinner(ui);
                widgets::text(ui, "Reading displays…", theme::body(), t.muted);
            });
            return;
        }
        self.drift_strip(ui);
        if self.monitors.is_empty() {
            widgets::panel(ui, |ui| {
                widgets::text(ui, "No displays found.", theme::strong(), t.text);
                widgets::caption(ui, "Connect a display, then choose Check (F5).");
            });
            return;
        }
        ui.add_space(4.0);
        let driver = self.system.driver.as_deref().unwrap_or("n/a");
        widgets::split_row(
            ui,
            |ui| {
                widgets::text(ui, "DISPLAYS", theme::key(), t.faint);
            },
            |ui| {
                widgets::text(
                    ui,
                    format!(
                        "{} connected · Driver {driver} · {}",
                        self.monitors.len(),
                        model::differences_label(self.differences.len())
                    ),
                    theme::key(),
                    t.faint,
                );
            },
        );
        if self
            .monitors
            .iter()
            .all(|m| matches!(m.gpu, crate::engine::GpuColor::Unreadable(_)))
        {
            widgets::caption(
                ui,
                "GPU color (NVAPI) is unavailable on these displays. HDR, ACM, ICC profiles and \
                 DDC/CI brightness still work.",
            );
        }
        let unconfigured: Vec<String> = self
            .monitors
            .iter()
            .filter(|m| m.key.is_none())
            .map(|m| m.name.clone())
            .collect();
        if !unconfigured.is_empty() {
            let mut open_scan = false;
            widgets::panel(ui, |ui| {
                let msg = format!(
                    "Unconfigured display detected ({}). Run Scan displays to inspect and add it in one click.",
                    unconfigured.join(", ")
                );
                let draw_msg = |ui: &mut Ui| {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        widgets::glyph(ui, icon::INFO, 13.0, t.accent);
                        widgets::text(ui, msg.clone(), theme::label(), t.text);
                    });
                };
                let avail = ui.available_width();
                if avail >= 640.0 {
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui(Vec2::new((avail - 165.0).max(200.0), 0.0), draw_msg);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if Btn::new("Scan displays")
                                .icon(icon::REFRESH)
                                .show(ui)
                                .clicked()
                            {
                                open_scan = true;
                            }
                        });
                    });
                } else {
                    draw_msg(ui);
                    ui.add_space(6.0);
                    if Btn::new("Scan displays")
                        .icon(icon::REFRESH)
                        .show(ui)
                        .clicked()
                    {
                        open_scan = true;
                    }
                }
            });
            ui.add_space(4.0);
            if open_scan {
                self.go(DashboardTab::Tools);
                self.start_display_probe();
            }
        }
        let avail = ui.available_width();
        let cols = if avail >= 860.0 && self.monitors.len() >= 2 {
            2
        } else {
            1
        };
        let gap = 14.0;
        let card_w = (avail - gap * (cols as f32 - 1.0)) / cols as f32;
        for row in (0..self.monitors.len()).collect::<Vec<_>>().chunks(cols) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for &idx in row {
                    self.display_card(ui, idx, card_w);
                }
            });
            ui.add_space(6.0);
        }
    }
}

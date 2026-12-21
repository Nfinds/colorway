//! Command Desk shell: permanent top command bar (`Ctrl+K`), compact view tabs,
//! instant 3-state theme toggle and fixed 36 px status footer framed at 1120 px.

use eframe::egui::{
    self, Align, Layout, Response, Rounding, Sense, Stroke, Ui, Vec2, WidgetInfo, WidgetType,
};

use super::app::App;
use super::model;
use super::theme::{self, icon, Tokens, RADIUS};
use super::widgets::{self, Btn, Ring};
use super::DashboardTab;

pub const DESK_MAX: f32 = 1120.0;

pub const VIEWS: [(DashboardTab, &str, char); 4] = [
    (DashboardTab::Overview, "Displays", icon::MONITOR),
    (DashboardTab::Lab, "Color Lab", icon::PALETTE),
    (DashboardTab::Auto, "Automation", icon::BOLT),
    (DashboardTab::Tools, "System", icon::GEAR),
];

pub const AUTO_HOTKEY: &str = "Ctrl+Alt+F12";

/// The program icon, scaled once for the screen.
pub fn brand_icon(ui: &mut Ui) {
    const SIZE: f32 = 24.0;
    let side = (SIZE * ui.ctx().pixels_per_point()).round().max(16.0) as u32;
    let id = egui::Id::new(("brand-icon", side));
    let known = ui.ctx().data(|d| d.get_temp::<egui::TextureHandle>(id));
    let texture = known.or_else(|| {
        let bytes = include_bytes!("../../assets/icon-256.png");
        let image = image::load_from_memory(bytes).ok()?.to_rgba8();
        let small =
            image::imageops::resize(&image, side, side, image::imageops::FilterType::Lanczos3);
        let color = egui::ColorImage::from_rgba_unmultiplied(
            [side as usize, side as usize],
            small.as_raw(),
        );
        let texture = ui.ctx().load_texture(
            format!("brand-icon-{side}"),
            color,
            egui::TextureOptions::LINEAR,
        );
        ui.ctx().data_mut(|d| d.insert_temp(id, texture.clone()));
        Some(texture)
    });
    if let Some(texture) = texture {
        ui.add(egui::Image::new((texture.id(), Vec2::splat(SIZE))));
    }
}

fn nav_pill(ui: &mut Ui, words: &str, glyph: Option<char>, selected: bool) -> Response {
    let t = widgets::tokens(ui);
    let style = if selected {
        theme::strong()
    } else {
        theme::body()
    };
    let text_color = if selected { t.text } else { t.muted };
    let galley =
        ui.fonts(|f| f.layout_no_wrap(words.to_owned(), style.resolve(ui.style()), text_color));
    let icon_w = if glyph.is_some() && theme::has_icons() {
        18.0
    } else {
        0.0
    };
    let width = galley.size().x + icon_w + 18.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::click());
    let fill = if selected {
        t.surface_3
    } else if response.hovered() {
        t.surface_2
    } else {
        egui::Color32::TRANSPARENT
    };
    let stroke = if selected {
        Stroke::new(1.0_f32, t.edge_strong)
    } else {
        Stroke::NONE
    };
    ui.painter()
        .rect(rect, Rounding::same(RADIUS), fill, stroke);
    let mut x = rect.left() + 9.0;
    if let (Some(c), true) = (glyph, theme::has_icons()) {
        widgets::paint_glyph(
            ui.painter(),
            egui::pos2(x + 6.0, rect.center().y),
            c,
            13.0,
            text_color,
        );
        x += icon_w;
    }
    ui.painter().galley(
        egui::pos2(x, rect.center().y - galley.size().y / 2.0),
        galley,
        text_color,
    );
    widgets::focus_ring(ui, &response, RADIUS);
    response
        .widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, words));
    response
}

fn command_trigger(ui: &mut Ui, width: f32) -> Response {
    let t = widgets::tokens(ui);
    let width = width.max(120.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::click());
    let fill = if response.hovered() {
        t.surface_2
    } else {
        t.surface_1
    };
    let border = if response.hovered() || response.has_focus() {
        t.edge_strong
    } else {
        t.edge
    };
    ui.painter().rect(
        rect,
        Rounding::same(RADIUS),
        fill,
        Stroke::new(1.0_f32, border),
    );
    let mut left_x = rect.left() + 10.0;
    if theme::has_icons() {
        widgets::paint_glyph(
            ui.painter(),
            egui::pos2(left_x + 6.0, rect.center().y),
            icon::SEARCH,
            13.0,
            t.faint,
        );
        left_x += 20.0;
    }
    let kbd = ui.fonts(|f| {
        f.layout_no_wrap(
            "Ctrl+K".to_owned(),
            theme::key().resolve(ui.style()),
            t.muted,
        )
    });
    let show_kbd = width >= 170.0;
    let kbd_reserve = if show_kbd { kbd.size().x + 22.0 } else { 10.0 };
    let hint = widgets::elided(
        ui,
        "Search profiles, displays, actions…",
        theme::label(),
        t.faint,
        (rect.right() - left_x - kbd_reserve).max(20.0),
    );
    ui.painter().galley(
        egui::pos2(left_x, rect.center().y - hint.size().y / 2.0),
        hint,
        t.faint,
    );
    if show_kbd {
        let chip_w = kbd.size().x + 10.0;
        let chip_rect = egui::Rect::from_min_size(
            egui::pos2(rect.right() - chip_w - 6.0, rect.center().y - 10.0),
            Vec2::new(chip_w, 20.0),
        );
        ui.painter().rect(
            chip_rect,
            Rounding::same(4.0),
            t.surface_2,
            Stroke::new(1.0_f32, t.edge),
        );
        ui.painter().galley(
            egui::pos2(
                chip_rect.center().x - kbd.size().x / 2.0,
                chip_rect.center().y - kbd.size().y / 2.0,
            ),
            kbd,
            t.muted,
        );
    }
    widgets::focus_ring(ui, &response, RADIUS);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, "Search actions"));
    response.on_hover_text("Open command palette (Ctrl+K)")
}

impl App {
    /// The ring of a profile: busy while it is applied, closing right after, else on or off.
    pub fn profile_ring(&self, ui: &Ui, name: &str) -> Ring {
        if self.applying.as_deref() == Some(name) {
            return Ring::Busy;
        }
        if self.applying.is_none() && self.active_name() == name {
            return match self.applied_at {
                Some(at) if ui.input(|i| i.time) - at < widgets::RING_CLOSE => Ring::Closing(at),
                _ => Ring::Active,
            };
        }
        Ring::Inactive
    }

    pub fn command_bar(&mut self, ctx: &egui::Context, narrow: bool) {
        let t = Tokens::of(ctx);
        let top = egui::TopBottomPanel::top("command-bar")
            .show_separator_line(false)
            .frame(
                egui::Frame::none()
                    .fill(t.bg)
                    .inner_margin(egui::Margin::symmetric(0.0, 0.0)),
            )
            .show(ctx, |ui| {
                let avail = ui.available_width();
                let frame_w = avail.min(DESK_MAX);
                let pad = ((avail - frame_w) / 2.0).max(0.0);
                let h_pad = if narrow { 14.0 } else { 22.0 };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    if pad > 0.0 {
                        ui.add_space(pad);
                    }
                    ui.allocate_ui_with_layout(
                        Vec2::new(frame_w, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(frame_w);
                            egui::Frame::none()
                                .inner_margin(egui::Margin::symmetric(h_pad, 9.0))
                                .show(ui, |ui| {
                                    if narrow {
                                        self.command_bar_narrow(ui, &t);
                                    } else {
                                        self.command_bar_wide(ui, &t);
                                    }
                                });
                        },
                    );
                });
            });
        let p = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::new("cmd-bar-edge"),
        ));
        let stroke = Stroke::new(1.0_f32, t.edge);
        p.hline(
            ctx.screen_rect().x_range(),
            top.response.rect.bottom(),
            stroke,
        );
        if ctx.screen_rect().width() > DESK_MAX + 2.0 {
            let left = ctx.screen_rect().center().x - DESK_MAX / 2.0;
            let right = left + DESK_MAX;
            p.vline(left, top.response.rect.y_range(), stroke);
            p.vline(right, top.response.rect.y_range(), stroke);
        }
    }

    fn command_bar_wide(&mut self, ui: &mut Ui, t: &Tokens) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            brand_icon(ui);
            ui.label(
                egui::RichText::new("Colorway")
                    .font(egui::FontId::new(14.5, theme::semibold_family()))
                    .color(t.text),
            );
            let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
            egui::Frame::none()
                .fill(t.surface_1)
                .stroke(Stroke::new(1.0_f32, t.edge))
                .rounding(Rounding::same(4.0))
                .inner_margin(egui::Margin::symmetric(5.0, 1.0))
                .show(ui, |ui| {
                    ui.label(widgets::rich(ver, theme::key(), t.faint));
                });
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let theme_btn = Btn::new(self.theme_label())
                    .quiet()
                    .tip("Switch theme instantly (Dark / Light / Auto)")
                    .show(ui);
                if theme_btn.clicked() {
                    self.cycle_theme();
                }
                ui.add_space(4.0);
                for (view, label, glyph) in VIEWS.iter().rev() {
                    let short = if *view == DashboardTab::Auto {
                        "Auto"
                    } else {
                        label
                    };
                    if nav_pill(ui, short, Some(*glyph), self.view == *view).clicked() {
                        self.go(*view);
                    }
                }
                ui.add_space(8.0);
                let cmd_w = ui.available_width().clamp(120.0, 440.0);
                if command_trigger(ui, cmd_w).clicked() {
                    self.toggle_palette();
                }
            });
        });
    }

    fn command_bar_narrow(&mut self, ui: &mut Ui, t: &Tokens) {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            brand_icon(ui);
            ui.label(
                egui::RichText::new("Colorway")
                    .font(egui::FontId::new(14.0, theme::semibold_family()))
                    .color(t.text),
            );
            ui.add_space(2.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if Btn::new(self.theme_label())
                    .quiet()
                    .tip("Switch theme instantly")
                    .show(ui)
                    .clicked()
                {
                    self.cycle_theme();
                }
                let cmd_w = (ui.available_width() - 4.0).max(110.0);
                if command_trigger(ui, cmd_w).clicked() {
                    self.toggle_palette();
                }
            });
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (view, label, _) in VIEWS {
                let short = if view == DashboardTab::Auto {
                    "Auto"
                } else {
                    label
                };
                if nav_pill(ui, short, None, self.view == view).clicked() {
                    self.go(view);
                }
            }
        });
    }

    /// Compact 36 px Command Desk footer (deliberately omits Safe Reset to prevent misclicks).
    pub fn status_footer(&mut self, ctx: &egui::Context, narrow: bool) {
        let t = Tokens::of(ctx);
        let bottom = egui::TopBottomPanel::bottom("status-footer")
            .show_separator_line(false)
            .exact_height(36.0)
            .frame(egui::Frame::none().fill(t.surface_1))
            .show(ctx, |ui| {
                let avail = ui.available_width();
                let frame_w = avail.min(DESK_MAX);
                let pad = ((avail - frame_w) / 2.0).max(0.0);
                let h_pad = if narrow { 14.0 } else { 22.0 };
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    if pad > 0.0 {
                        ui.add_space(pad);
                    }
                    ui.allocate_ui_with_layout(
                        Vec2::new(frame_w, 36.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_width(frame_w);
                            ui.add_space(h_pad);
                            let count = self.differences.len();
                            let sync_ring = match (self.loaded, count, self.applying.is_some()) {
                                (_, _, true) => Ring::Busy,
                                (false, _, _) => Ring::Inactive,
                                (true, 0, _) => Ring::Active,
                                _ => Ring::Inactive,
                            };
                            if !self.loaded || count == 0 || self.applying.is_some() {
                                widgets::ring(ui, 11.0, sync_ring);
                            } else {
                                widgets::glyph(ui, icon::WARNING, 12.0, t.warning);
                            }
                            ui.add_space(6.0);
                            let paused_mins = self.paused_remaining_secs().div_ceil(60);
                            let status_txt = if let Some(name) = &self.applying {
                                format!("Applying {name}…")
                            } else if !self.loaded {
                                "Checking displays…".into()
                            } else if paused_mins > 0 {
                                format!(
                                    "{} · Auto paused ({paused_mins}m)",
                                    model::differences_label(count)
                                )
                            } else if let Some(app) = self.held_by() {
                                format!("{} · Held by {app}", model::differences_label(count))
                            } else {
                                format!(
                                    "{} · {}",
                                    self.active_name(),
                                    model::differences_label(count)
                                )
                            };
                            widgets::cut_label_within(
                                ui,
                                &status_txt,
                                theme::label(),
                                t.muted,
                                (ui.available_width() - if narrow { 110.0 } else { 280.0 })
                                    .max(80.0),
                            );
                            if !narrow {
                                ui.add_space(14.0);
                                let jf_ring = if self.jellyfin.connected {
                                    Ring::Connected
                                } else {
                                    Ring::Inactive
                                };
                                widgets::ring(ui, 10.0, jf_ring);
                                ui.add_space(5.0);
                                widgets::cut_label_within(
                                    ui,
                                    if self.jellyfin.connected {
                                        "Jellyfin connected"
                                    } else {
                                        "Jellyfin offline"
                                    },
                                    theme::label(),
                                    t.faint,
                                    130.0,
                                );
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.add_space(h_pad);
                                if Btn::new("System")
                                    .quiet()
                                    .tip("Maintenance, Learn Scan, MCP and Safe reset")
                                    .show(ui)
                                    .clicked()
                                {
                                    self.go(DashboardTab::Tools);
                                }
                                if Btn::new(if narrow { "F5" } else { "Check (F5)" })
                                    .quiet()
                                    .icon(icon::REFRESH)
                                    .show(ui)
                                    .clicked()
                                {
                                    self.check_again();
                                }
                            });
                        },
                    );
                });
            });
        let p = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::new("footer-edge"),
        ));
        let stroke = Stroke::new(1.0_f32, t.edge);
        p.hline(
            ctx.screen_rect().x_range(),
            bottom.response.rect.top(),
            stroke,
        );
        if ctx.screen_rect().width() > DESK_MAX + 2.0 {
            let left = ctx.screen_rect().center().x - DESK_MAX / 2.0;
            let right = left + DESK_MAX;
            p.vline(left, bottom.response.rect.y_range(), stroke);
            p.vline(right, bottom.response.rect.y_range(), stroke);
        }
    }
}

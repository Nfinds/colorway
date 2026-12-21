//! The rail with profiles, views and status, and the top bar of the narrow window.

use eframe::egui::{
    self, Align, Layout, Response, Rounding, Sense, Stroke, Ui, Vec2, WidgetInfo, WidgetType,
};

use crate::config::ProfileDef;

use super::app::App;
use super::model;
use super::theme::{self, icon, Tokens, RADIUS};
use super::widgets::{self, Btn, Ring};
use super::DashboardTab;

pub const VIEWS: [(DashboardTab, &str, char); 4] = [
    (DashboardTab::Overview, "Displays", icon::MONITOR),
    (DashboardTab::Lab, "Color Lab", icon::PALETTE),
    (DashboardTab::Auto, "Automation", icon::BOLT),
    (DashboardTab::Tools, "System", icon::GEAR),
];

pub const AUTO_HOTKEY: &str = "Ctrl+Alt+F12";
const RAIL: f32 = 224.0;
const PROFILE_ROW: f32 = 48.0;
const VIEW_ROW: f32 = 34.0;
const STATUS_ROW: f32 = 28.0;
/// Everything of the rail below the profiles: views, auto switch and status lines.
const BELOW_PROFILES: f32 = 4.0 * (VIEW_ROW + 2.0) + 40.0 + 2.0 * STATUS_ROW + 44.0;

/// The program icon, scaled once for the screen.
fn brand_icon(ui: &mut Ui) {
    const SIZE: f32 = 26.0;
    let id = egui::Id::new("brand-icon");
    let known = ui.ctx().data(|d| d.get_temp::<egui::TextureHandle>(id));
    let texture = known.or_else(|| {
        let bytes = include_bytes!("../../assets/icon-256.png");
        let image = image::load_from_memory(bytes).ok()?.to_rgba8();
        let side = (SIZE * ui.ctx().pixels_per_point()).round() as u32;
        let small =
            image::imageops::resize(&image, side, side, image::imageops::FilterType::Lanczos3);
        let color = egui::ColorImage::from_rgba_unmultiplied(
            [side as usize, side as usize],
            small.as_raw(),
        );
        let texture = ui
            .ctx()
            .load_texture("brand-icon", color, egui::TextureOptions::LINEAR);
        ui.ctx().data_mut(|d| d.insert_temp(id, texture.clone()));
        Some(texture)
    });
    if let Some(texture) = texture {
        ui.add(egui::Image::new((texture.id(), Vec2::splat(SIZE))));
    }
}

fn row_background(ui: &Ui, response: &Response, selected: bool) {
    let t = widgets::tokens(ui);
    let fill = if selected {
        t.surface_3
    } else if response.hovered() {
        t.surface_2
    } else {
        egui::Color32::TRANSPARENT
    };
    let rect = if response.is_pointer_button_down_on() {
        response.rect.shrink(1.0)
    } else {
        response.rect
    };
    ui.painter().rect_filled(rect, Rounding::same(RADIUS), fill);
}

/// A view in the rail or the top bar.
fn view_item(
    ui: &mut Ui,
    words: &str,
    glyph: Option<char>,
    selected: bool,
    width: f32,
    centred: bool,
) -> Response {
    let t = widgets::tokens(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, VIEW_ROW), Sense::click());
    row_background(ui, &response, selected);
    let color = if selected { t.text } else { t.muted };
    let style = if selected {
        theme::strong()
    } else {
        theme::body()
    };
    let glyph = glyph.filter(|_| theme::has_icons());
    let icon_width = if glyph.is_some() { 16.0 + 8.0 } else { 0.0 };
    let galley = widgets::elided(ui, words, style, color, width - icon_width - 12.0);
    let mut x = if centred {
        rect.center().x - (icon_width + galley.size().x) / 2.0
    } else {
        rect.left() + 8.0
    };
    if let Some(c) = glyph {
        let center = egui::pos2(x + 8.0, rect.center().y);
        widgets::paint_glyph(ui.painter(), center, c, 16.0, color);
        x += if centred { icon_width } else { 28.0 };
    }
    let y = rect.center().y - galley.size().y / 2.0;
    ui.painter().galley(egui::pos2(x, y), galley, color);
    widgets::focus_ring(ui, &response, RADIUS);
    response
        .widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, words));
    response
}

/// A status line of the rail; clicking it opens the view with the details.
fn status_line(ui: &mut Ui, words: &str, ring: Option<Ring>) -> Response {
    let t = widgets::tokens(ui);
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, STATUS_ROW), Sense::click());
    row_background(ui, &response, false);
    let center = egui::pos2(rect.left() + 15.0, rect.center().y);
    match ring {
        Some(ring) => widgets::paint_ring(ui, center, 10.0, ring),
        None => widgets::paint_glyph(ui.painter(), center, icon::WARNING, 12.0, t.warning),
    }
    let galley = widgets::elided(ui, words, theme::label(), t.muted, width - 36.0);
    let y = rect.center().y - galley.size().y / 2.0;
    ui.painter()
        .galley(egui::pos2(rect.left() + 30.0, y), galley, t.muted);
    widgets::focus_ring(ui, &response, RADIUS);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, words));
    response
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

    fn profile_item(&mut self, ui: &mut Ui, profile: &ProfileDef) {
        let t = widgets::tokens(ui);
        let width = ui.available_width();
        let active = self.active_name() == profile.name;
        let style = if active {
            theme::strong()
        } else {
            theme::body()
        };
        let room = width - 40.0;
        // A long name takes a second line, and the row grows with it.
        let name = widgets::wrapped(ui, &profile.name, style, t.text, room, 2);
        let below_name = if self.queued.as_ref() == Some(&profile.name) {
            "Up next"
        } else {
            profile.hotkey.as_deref().unwrap_or_default()
        };
        let hotkey = widgets::elided(ui, below_name, theme::key(), t.faint, room);
        let height = name.size().y + hotkey.size().y;
        let row = (height + 10.0).max(PROFILE_ROW);
        let (rect, response) = ui.allocate_exact_size(Vec2::new(width, row), Sense::click());
        row_background(ui, &response, active);
        let ring = self.profile_ring(ui, &profile.name);
        let center = egui::pos2(rect.left() + 15.0, rect.center().y);
        widgets::paint_ring(ui, center, 14.0, ring);
        let left = rect.left() + 32.0;
        let top = rect.center().y - height / 2.0;
        let below = top + name.size().y;
        ui.painter().galley(egui::pos2(left, top), name, t.text);
        ui.painter()
            .galley(egui::pos2(left, below), hotkey, t.faint);
        widgets::focus_ring(ui, &response, RADIUS);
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

    pub fn rail(&mut self, ctx: &egui::Context) {
        let t = Tokens::of(ctx);
        let frame = egui::Frame::none()
            .fill(t.surface_1)
            .inner_margin(egui::Margin::symmetric(8.0, 12.0));
        let side = egui::SidePanel::left("rail")
            .exact_width(RAIL)
            .resizable(false)
            .show_separator_line(false)
            .frame(frame)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    brand_icon(ui);
                    ui.label(
                        egui::RichText::new("Colorway")
                            .font(egui::FontId::new(15.0, theme::semibold_family()))
                            .color(t.text),
                    );
                });
                ui.add_space(10.0);
                let search = Btn::new("Search actions")
                    .icon(icon::SEARCH)
                    .trailing("Ctrl+K")
                    .width(ui.available_width())
                    .show(ui);
                if search.clicked() {
                    self.toggle_palette();
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    widgets::text(ui, "Profiles", theme::label(), t.faint);
                });
                let room = (ui.available_height() - BELOW_PROFILES).max(PROFILE_ROW);
                let profiles = self.cfg.profiles.clone();
                egui::ScrollArea::vertical()
                    .id_salt("rail-profiles")
                    .max_height(room)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for profile in &profiles {
                            self.profile_item(ui, profile);
                        }
                    });
                ui.add_space(6.0);
                widgets::hairline(ui);
                ui.add_space(6.0);
                for (view, words, glyph) in VIEWS {
                    let width = ui.available_width();
                    let selected = self.view == view;
                    if view_item(ui, words, Some(glyph), selected, width, false).clicked() {
                        self.go(view);
                    }
                }
                let footer = 40.0 + 2.0 * STATUS_ROW + 13.0;
                ui.add_space((ui.available_height() - footer).max(4.0));
                widgets::hairline(ui);
                ui.add_space(4.0);
                let width = ui.available_width();
                let auto = widgets::toggle_row(ui, self.auto, "Auto switch", AUTO_HOTKEY, width);
                if auto.clicked() {
                    self.set_auto(!self.auto);
                }
                let count = self.differences.len();
                let words = if self.loaded {
                    model::differences_label(count)
                } else {
                    "Checking…".into()
                };
                let ring = match (self.loaded, count) {
                    (false, _) => Some(Ring::Inactive),
                    (true, 0) => Some(Ring::Active),
                    _ => None,
                };
                if status_line(ui, &words, ring).clicked() {
                    self.go(DashboardTab::Overview);
                }
                let (words, ring) = if self.jellyfin.connected {
                    ("Jellyfin connected", Ring::Connected)
                } else {
                    ("Jellyfin not connected", Ring::Inactive)
                };
                if status_line(ui, words, Some(ring)).clicked() {
                    self.go(DashboardTab::Auto);
                }
            });
        ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::new("rail-edge"),
        ))
        .vline(
            side.response.rect.right(),
            ctx.screen_rect().y_range(),
            Stroke::new(1.0_f32, t.edge),
        );
    }

    fn profile_picker(&mut self, ui: &mut Ui, width: f32) {
        // A profile that is about to follow is shown already.
        let (shown, ring) = match &self.queued {
            Some(next) => (next.as_str(), Ring::Busy),
            None => (
                self.active_name(),
                self.profile_ring(ui, self.active_name()),
            ),
        };
        let profiles = self.cfg.profiles.clone();
        let active = self.active_name().to_string();
        let mut chosen = None;
        let response = ui
            .horizontal(|ui| {
                let (ring_rect, _) = ui.allocate_exact_size(Vec2::new(16.0, 24.0), Sense::hover());
                widgets::paint_ring(ui, ring_rect.center(), 14.0, ring);
                ui.add_space(4.0);
                let picker_w = (width - 20.0).max(80.0);
                widgets::picker(ui, "profile-picker", shown, picker_w, |ui| {
                    for p in &profiles {
                        let hotkey = p.hotkey.as_deref().unwrap_or_default();
                        let words = if hotkey.is_empty() {
                            p.name.clone()
                        } else {
                            format!("{}    {hotkey}", p.name)
                        };
                        let entry = ui
                            .selectable_label(p.name == active, words)
                            .on_hover_text(model::profile_lines(&self.cfg, p));
                        if entry.clicked() {
                            chosen = Some(p.name.clone());
                        }
                    }
                })
            })
            .inner;
        if let Some(p) = &self.active {
            response.on_hover_text(model::profile_lines(&self.cfg, p));
        }
        if let Some(name) = chosen {
            self.choose_profile(&name);
        }
    }

    pub fn top_bar(&mut self, ctx: &egui::Context) {
        let t = Tokens::of(ctx);
        let frame = egui::Frame::none()
            .fill(t.surface_1)
            .inner_margin(egui::Margin::symmetric(12.0, 8.0));
        egui::TopBottomPanel::top("top-bar")
            .frame(frame)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    brand_icon(ui);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let auto = widgets::toggle_row(ui, self.auto, "Auto switch", "", 128.0)
                            .on_hover_text(AUTO_HOTKEY);
                        if auto.clicked() {
                            self.set_auto(!self.auto);
                        }
                        let words = if theme::has_icons() { "" } else { "Search" };
                        let search = Btn::new(words)
                            .icon(icon::SEARCH)
                            .tip("Search actions (Ctrl+K)")
                            .show(ui);
                        if search.clicked() {
                            self.toggle_palette();
                        }
                        let width = ui.available_width() - 4.0;
                        self.profile_picker(ui, width);
                    });
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let width = (ui.available_width() - 12.0) / 4.0;
                    let icons = ui.ctx().screen_rect().width() >= 520.0;
                    for (view, words, glyph) in VIEWS {
                        let glyph = icons.then_some(glyph);
                        if view_item(ui, words, glyph, self.view == view, width, true).clicked() {
                            self.go(view);
                        }
                    }
                });
            });
    }
}

//! The components of SPEC section 4, built once and used by every view.

use std::sync::Arc;

use eframe::egui::{
    self, Align, Align2, Color32, FontId, Galley, Key, Layout, Rect, Response, RichText, Rounding,
    Sense, Stroke, TextStyle, Ui, Vec2, WidgetInfo, WidgetType,
};

use super::theme::{self, icon, Tokens, CONTROL, RADIUS, RADIUS_PANEL};

/// Time of one turn of the ring while a profile is applied.
const RING_TURN: f64 = 0.9;
/// Time in which the arc closes after that.
pub const RING_CLOSE: f64 = 0.28;

pub fn tokens(ui: &Ui) -> Tokens {
    Tokens::of(ui.ctx())
}

pub fn rich(text: impl Into<String>, style: TextStyle, color: Color32) -> RichText {
    RichText::new(text).text_style(style).color(color)
}

/// A wrapping label.
pub fn text(ui: &mut Ui, text: impl Into<String>, style: TextStyle, color: Color32) -> Response {
    ui.add(egui::Label::new(rich(text, style, color)).wrap())
}

pub fn heading(ui: &mut Ui, title: &str) {
    let t = tokens(ui);
    text(ui, title, theme::title(), t.text);
}

pub fn caption(ui: &mut Ui, words: impl Into<String>) {
    let t = tokens(ui);
    text(ui, words, theme::label(), t.muted);
}

/// One line, cut with `…` if it does not fit.
pub fn elided(
    ui: &Ui,
    words: &str,
    style: TextStyle,
    color: Color32,
    max_width: f32,
) -> Arc<Galley> {
    let font = style.resolve(ui.style());
    let mut job = egui::text::LayoutJob::single_section(
        words.to_owned(),
        egui::TextFormat::simple(font, color),
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_width.max(0.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    ui.fonts(|f| f.layout_job(job))
}

/// Up to `rows` lines, wrapped between words and cut with `…` after the last.
pub fn wrapped(
    ui: &Ui,
    words: &str,
    style: TextStyle,
    color: Color32,
    max_width: f32,
    rows: usize,
) -> Arc<Galley> {
    let font = style.resolve(ui.style());
    let mut job = egui::text::LayoutJob::single_section(
        words.to_owned(),
        egui::TextFormat::simple(font, color),
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_width.max(0.0),
        max_rows: rows,
        break_anywhere: false,
        overflow_character: Some('…'),
    };
    ui.fonts(|f| f.layout_job(job))
}

/// A label that is cut instead of wrapped; the full text is the tooltip.
pub fn cut_label(ui: &mut Ui, words: &str, style: TextStyle, color: Color32) -> Response {
    let width = ui.available_width();
    cut_label_within(ui, words, style, color, width)
}

/// `cut_label` that takes at most `max_width`.
pub fn cut_label_within(
    ui: &mut Ui,
    words: &str,
    style: TextStyle,
    color: Color32,
    max_width: f32,
) -> Response {
    let galley = elided(ui, words, style, color, max_width);
    let cut = galley.elided;
    let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, color);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, words));
    if cut {
        response.on_hover_text(words)
    } else {
        response
    }
}

pub fn paint_glyph(
    painter: &egui::Painter,
    center: egui::Pos2,
    c: char,
    size: f32,
    color: Color32,
) {
    if theme::has_icons() {
        painter.text(
            center,
            Align2::CENTER_CENTER,
            c,
            FontId::new(size, theme::icon_family()),
            color,
        );
    }
}

/// An icon in a square of its size; nothing without the icon font.
pub fn glyph(ui: &mut Ui, c: char, size: f32, color: Color32) {
    if theme::has_icons() {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
        paint_glyph(ui.painter(), rect.center(), c, size, color);
    }
}

pub fn focus_ring(ui: &Ui, response: &Response, rounding: f32) {
    if response.has_focus() {
        let t = tokens(ui);
        ui.painter().rect_stroke(
            response.rect.expand(2.0),
            Rounding::same(rounding + 2.0),
            Stroke::new(2.0_f32, t.accent),
        );
    }
}

fn faded(color: Color32, enabled: bool) -> Color32 {
    if enabled {
        color
    } else {
        color.gamma_multiply(0.5)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Secondary,
    Quiet,
    Primary,
}

#[must_use]
pub struct Btn<'a> {
    words: &'a str,
    look: Look,
    icon: Option<char>,
    trailing: Option<&'a str>,
    tip: Option<&'a str>,
    disabled: Option<&'a str>,
    width: Option<f32>,
}

impl<'a> Btn<'a> {
    pub fn new(words: &'a str) -> Self {
        Self {
            words,
            look: Look::Secondary,
            icon: None,
            trailing: None,
            tip: None,
            disabled: None,
            width: None,
        }
    }

    pub fn primary(mut self) -> Self {
        self.look = Look::Primary;
        self
    }

    /// Primary only if `wanted`.
    pub fn primary_if(mut self, wanted: bool) -> Self {
        if wanted {
            self.look = Look::Primary;
        }
        self
    }

    pub fn quiet(mut self) -> Self {
        self.look = Look::Quiet;
        self
    }

    pub fn icon(mut self, c: char) -> Self {
        self.icon = Some(c);
        self
    }

    /// Small text at the right end, for a shortcut.
    #[allow(dead_code)]
    pub fn trailing(mut self, words: &'a str) -> Self {
        self.trailing = Some(words);
        self
    }

    pub fn tip(mut self, words: &'a str) -> Self {
        self.tip = Some(words);
        self
    }

    /// A button that is not possible now says why.
    pub fn enabled_if(mut self, enabled: bool, reason: &'a str) -> Self {
        if !enabled {
            self.disabled = Some(reason);
        }
        self
    }

    #[allow(dead_code)]
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        let t = tokens(ui);
        let enabled = self.disabled.is_none() && ui.is_enabled();
        let text_color = match self.look {
            Look::Primary => t.on_action,
            _ => t.text,
        };
        let style = match self.look {
            Look::Primary => theme::strong(),
            _ => theme::body(),
        };
        let words = ui.fonts(|f| {
            f.layout_no_wrap(
                self.words.to_owned(),
                style.resolve(ui.style()),
                faded(text_color, enabled),
            )
        });
        let trailing = self.trailing.map(|s| {
            ui.fonts(|f| {
                f.layout_no_wrap(
                    s.to_owned(),
                    theme::key().resolve(ui.style()),
                    faded(t.faint, enabled),
                )
            })
        });
        let icon_width = match self.icon {
            Some(_) if theme::has_icons() => 16.0 + if self.words.is_empty() { 0.0 } else { 8.0 },
            _ => 0.0,
        };
        let content = icon_width + words.size().x;
        let natural = content + 24.0 + trailing.as_ref().map_or(0.0, |g| g.size().x + 12.0);
        let size = Vec2::new(self.width.unwrap_or(natural.max(CONTROL)), CONTROL);
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, response) = ui.allocate_exact_size(size, sense);
        let down = enabled && response.is_pointer_button_down_on();
        let hover = enabled && response.hovered();
        let fill = match self.look {
            Look::Primary if down => t.action_pressed,
            Look::Primary if hover => t.action_hover,
            Look::Primary => t.action,
            _ if hover => t.surface_3,
            Look::Secondary => t.surface_2,
            Look::Quiet => Color32::TRANSPARENT,
        };
        let edge = match self.look {
            Look::Secondary => Stroke::new(1.0_f32, faded(t.edge_strong, enabled)),
            _ => Stroke::NONE,
        };
        let painted = if down { rect.shrink(1.0) } else { rect };
        let painter = ui.painter();
        painter.rect(painted, Rounding::same(RADIUS), faded(fill, enabled), edge);
        // With a trailing text the content starts at the left, else it is centred.
        let mut x = if trailing.is_some() {
            rect.left() + 10.0
        } else {
            rect.center().x - content / 2.0
        };
        if let (Some(c), true) = (self.icon, theme::has_icons()) {
            let center = egui::pos2(x + 8.0, rect.center().y);
            paint_glyph(painter, center, c, 16.0, faded(text_color, enabled));
            x += icon_width;
        }
        let y = rect.center().y - words.size().y / 2.0;
        painter.galley(egui::pos2(x, y), words, text_color);
        if let Some(g) = trailing {
            let pos = egui::pos2(
                rect.right() - 10.0 - g.size().x,
                rect.center().y - g.size().y / 2.0,
            );
            painter.galley(pos, g, t.faint);
        }
        focus_ring(ui, &response, RADIUS);
        let name = match (self.words.is_empty(), self.tip) {
            (true, Some(tip)) => tip,
            _ => self.words,
        };
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, name));
        match (self.disabled, self.tip) {
            (Some(reason), _) => response.on_hover_text(reason),
            (None, Some(tip)) => response.on_hover_text(tip),
            (None, None) => response,
        }
    }
}

fn paint_toggle(ui: &Ui, rect: Rect, response: &Response, on: bool) {
    let t = tokens(ui);
    let time = if theme::motion() { 0.16 } else { 0.0 };
    let how_far = ui.ctx().animate_bool_with_time(response.id, on, time);
    let (track, edge, knob) = if on {
        (t.action, Stroke::NONE, t.on_action)
    } else {
        (t.surface_2, Stroke::new(1.0_f32, t.edge_strong), t.muted)
    };
    let enabled = ui.is_enabled();
    ui.painter()
        .rect(rect, Rounding::same(10.0), faded(track, enabled), edge);
    let x = egui::lerp(rect.left() + 10.0..=rect.right() - 10.0, how_far);
    ui.painter()
        .circle_filled(egui::pos2(x, rect.center().y), 7.0, faded(knob, enabled));
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            Rounding::same(12.0),
            Stroke::new(2.0_f32, t.accent),
        );
    }
}

/// The size of the switch itself.
pub const TOGGLE: Vec2 = Vec2::new(36.0, 20.0);

/// A switch followed by its label; both are clickable.
pub fn toggle(ui: &mut Ui, on: bool, words: &str) -> Response {
    let t = tokens(ui);
    let galley =
        ui.fonts(|f| f.layout_no_wrap(words.to_owned(), theme::body().resolve(ui.style()), t.text));
    let size = Vec2::new(TOGGLE.x + 8.0 + galley.size().x, CONTROL);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let track = Rect::from_min_size(
        egui::pos2(rect.left(), rect.center().y - TOGGLE.y / 2.0),
        TOGGLE,
    );
    paint_toggle(ui, track, &response, on);
    let pos = egui::pos2(track.right() + 8.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(pos, galley, t.text);
    response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), on, words));
    response
}

/// A row that is clickable as a whole: label (and a line under it) left, switch right.
pub fn toggle_row(ui: &mut Ui, on: bool, words: &str, below: &str, width: f32) -> Response {
    let t = tokens(ui);
    let height = if below.is_empty() { CONTROL } else { 40.0 };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let room = width - TOGGLE.x - 12.0;
    let first = elided(ui, words, theme::body(), t.text, room);
    let second = elided(ui, below, theme::key(), t.faint, room);
    let lines = first.size().y
        + if below.is_empty() {
            0.0
        } else {
            second.size().y
        };
    let top = rect.center().y - lines / 2.0;
    let left = rect.left() + 8.0;
    ui.painter()
        .galley(egui::pos2(left, top), first.clone(), t.text);
    if !below.is_empty() {
        ui.painter()
            .galley(egui::pos2(left, top + first.size().y), second, t.faint);
    }
    let track = Rect::from_min_size(
        egui::pos2(
            rect.right() - TOGGLE.x - 4.0,
            rect.center().y - TOGGLE.y / 2.0,
        ),
        TOGGLE,
    );
    paint_toggle(ui, track, &response, on);
    response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), on, words));
    response
}

/// Rounds to the step and keeps the value in the range.
pub fn snap(value: f64, min: f64, max: f64, step: f64) -> f64 {
    let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
    if !value.is_finite() || !lo.is_finite() || !hi.is_finite() {
        return lo;
    }
    if !step.is_finite() || step <= 0.0 || (hi - lo) <= 0.0 {
        return value.clamp(lo, hi);
    }
    let steps = ((value - lo) / step).round();
    let snapped = lo + steps * step;
    // Away with the noise of binary fractions.
    ((snapped * 1000.0).round() / 1000.0).clamp(lo, hi)
}

pub struct Range {
    pub min: f64,
    pub max: f64,
    pub step: f64,
}

/// The slider of the design. `changed()` of the response says if the value moved.
pub fn slider(
    ui: &mut Ui,
    value: &mut f64,
    range: &Range,
    words: &str,
    width: f32,
    enabled: bool,
) -> Response {
    let t = tokens(ui);
    let enabled = enabled && ui.is_enabled();
    let sense = if enabled {
        Sense::click_and_drag()
    } else {
        Sense::hover()
    };
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(width.max(48.0), CONTROL), sense);
    let old = *value;
    let span = range.max - range.min;
    let movable = enabled && span.is_finite() && span > 0.0;
    let (left, right) = (rect.left() + 8.0, rect.right() - 8.0);
    if movable {
        if response.drag_started() || response.clicked() {
            response.request_focus();
        }
        if response.is_pointer_button_down_on() || response.clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                let track_w = (right - left).max(1.0);
                let at = f64::from(((pos.x - left) / track_w).clamp(0.0, 1.0));
                *value = snap(range.min + at * span, range.min, range.max, range.step);
            }
        }
        if response.has_focus() {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    response.id,
                    egui::EventFilter {
                        horizontal_arrows: true,
                        ..Default::default()
                    },
                );
            });
            let (steps, home, end) = ui.input(|i| {
                let times = if i.modifiers.shift { 10.0 } else { 1.0 };
                let steps =
                    i.num_presses(Key::ArrowRight) as f64 - i.num_presses(Key::ArrowLeft) as f64;
                (
                    steps * times,
                    i.key_pressed(Key::Home),
                    i.key_pressed(Key::End),
                )
            });
            if steps != 0.0 {
                let moved = *value + steps * range.step;
                *value = snap(moved, range.min, range.max, range.step);
            }
            if home {
                *value = range.min;
            }
            if end {
                *value = range.max;
            }
        }
    }
    if *value != old {
        response.mark_changed();
    }

    let at = if span.is_finite() && span > 0.0 && value.is_finite() {
        ((*value - range.min) / span).clamp(0.0, 1.0) as f32
    } else {
        0.5
    };
    let x = egui::lerp(left..=right, at);
    let y = rect.center().y;
    let painter = ui.painter();
    let track = Rect::from_min_max(egui::pos2(left, y - 2.0), egui::pos2(right, y + 2.0));
    painter.rect_filled(track, Rounding::same(2.0), faded(t.edge_strong, movable));
    let filled = Rect::from_min_max(track.min, egui::pos2(x, y + 2.0));
    painter.rect_filled(filled, Rounding::same(2.0), faded(t.text, movable));
    painter.circle_filled(egui::pos2(x, y), 8.0, t.bg);
    painter.circle_filled(egui::pos2(x, y), 5.0, faded(t.text, movable));
    if response.has_focus() {
        painter.circle_stroke(egui::pos2(x, y), 10.0, Stroke::new(2.0_f32, t.accent));
    }
    let shown = *value;
    response.widget_info(|| WidgetInfo::slider(movable, shown, words));
    response
}

pub struct SliderRow {
    pub changed: bool,
    /// The value was double-clicked: back to neutral.
    pub reset: bool,
    pub response: Response,
}

/// Label, slider and value in one line; the value column is right aligned.
pub fn slider_row(
    ui: &mut Ui,
    words: &str,
    label_width: f32,
    value: &mut f64,
    range: &Range,
    shown: impl Fn(f64) -> String,
) -> SliderRow {
    const VALUE: f32 = 76.0;
    let t = tokens(ui);
    // In a narrow column the label gets its own line, so the slider stays usable.
    let stacked = ui.available_width() < label_width + VALUE + 140.0;
    if stacked {
        self::text(ui, words, theme::body(), t.text);
    }
    ui.horizontal(|ui| {
        if !stacked {
            let (rect, label) =
                ui.allocate_exact_size(Vec2::new(label_width, CONTROL), Sense::hover());
            let galley = elided(ui, words, theme::body(), t.text, label_width);
            let cut = galley.elided;
            let pos = egui::pos2(rect.left(), rect.center().y - galley.size().y / 2.0);
            ui.painter().galley(pos, galley, t.text);
            if cut {
                label.on_hover_text(words);
            }
        }
        let width = ui.available_width() - VALUE - ui.spacing().item_spacing.x;
        let response = slider(ui, value, range, words, width, true);
        let changed = response.changed();
        let sense = Sense {
            click: true,
            drag: false,
            focusable: false,
        };
        let (rect, number) = ui.allocate_exact_size(Vec2::new(VALUE, CONTROL), sense);
        ui.painter().text(
            rect.right_center(),
            Align2::RIGHT_CENTER,
            shown(*value),
            theme::number().resolve(ui.style()),
            t.muted,
        );
        let reset = number
            .on_hover_text("Double-click to reset")
            .double_clicked()
            || (response.has_focus()
                && ui.input(|i| {
                    i.key_pressed(egui::Key::Backspace) || i.key_pressed(egui::Key::Delete)
                }));
        SliderRow {
            changed,
            reset,
            response,
        }
    })
    .inner
}

#[derive(Clone, Copy, PartialEq)]
pub enum Ring {
    /// The active choice.
    Active,
    Inactive,
    /// A connection that stands, without being the active choice.
    Connected,
    /// A profile is being applied.
    Busy,
    /// Applying is done: the arc closes. The time is the one it finished at.
    Closing(f64),
    /// Done.
    Closed,
}

pub fn paint_ring(ui: &Ui, center: egui::Pos2, diameter: f32, ring: Ring) {
    let t = tokens(ui);
    let painter = ui.painter();
    let circle = |width: f32, color: Color32| {
        painter.circle_stroke(center, (diameter - width) / 2.0, Stroke::new(width, color));
    };
    let arc = |start: f64, sweep: f64| {
        let radius = f64::from(diameter / 2.0 - 1.0);
        let points = (0..=32)
            .map(|i| {
                let angle = start + sweep * f64::from(i) / 32.0;
                center + Vec2::new((radius * angle.cos()) as f32, (radius * angle.sin()) as f32)
            })
            .collect();
        painter.add(egui::Shape::line(points, Stroke::new(2.0_f32, t.accent)));
    };
    let width = (diameter * 0.28).min(4.0);
    match ring {
        Ring::Active => circle(width, t.accent),
        Ring::Inactive => circle(1.5, t.edge_strong),
        Ring::Connected => circle(width, t.muted),
        Ring::Closed => circle(2.0, t.accent),
        Ring::Busy => {
            let turns = if theme::motion() {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(16));
                ui.input(|i| i.time) / RING_TURN
            } else {
                0.0
            };
            let tau = std::f64::consts::TAU;
            arc(turns.fract() * tau, 0.75 * tau);
        }
        Ring::Closing(since) => {
            let done = ((ui.input(|i| i.time) - since) / RING_CLOSE).clamp(0.0, 1.0);
            if done >= 1.0 || !theme::motion() {
                circle(width, t.accent);
            } else {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(16));
                let tau = std::f64::consts::TAU;
                arc(-tau / 4.0, (0.75 + 0.25 * done) * tau);
            }
        }
    }
}

pub fn ring(ui: &mut Ui, diameter: f32, ring: Ring) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::hover());
    paint_ring(ui, rect.center(), diameter, ring);
}

pub fn spinner(ui: &mut Ui) {
    if theme::motion() {
        let t = tokens(ui);
        ui.add(egui::Spinner::new().size(16.0).color(t.muted));
    } else {
        ring(ui, 16.0, Ring::Busy);
    }
}

/// The one surface of the design; never nested.
pub fn panel<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let t = tokens(ui);
    egui::Frame::none()
        .fill(t.surface_1)
        .stroke(Stroke::new(1.0_f32, t.edge))
        .rounding(Rounding::same(RADIUS_PANEL))
        .inner_margin(egui::Margin::same(16.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

pub fn hairline(ui: &mut Ui) {
    let t = tokens(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0_f32, t.edge),
    );
}

pub fn tag(ui: &mut Ui, icon: Option<char>, words: &str) -> Response {
    let t = tokens(ui);
    let galley = ui.fonts(|f| {
        f.layout_no_wrap(
            words.to_owned(),
            theme::label().resolve(ui.style()),
            t.muted,
        )
    });
    let icon = icon.filter(|_| theme::has_icons());
    let icon_width = if icon.is_some() { 18.0 } else { 0.0 };
    let size = galley.size() + Vec2::new(20.0 + icon_width, 4.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_stroke(
        rect,
        Rounding::same(rect.height() / 2.0),
        Stroke::new(1.0_f32, t.edge_strong),
    );
    if let Some(c) = icon {
        let center = egui::pos2(rect.left() + 16.0, rect.center().y);
        paint_glyph(ui.painter(), center, c, 12.0, t.muted);
    }
    ui.painter().galley(
        egui::pos2(rect.left() + 10.0 + icon_width, rect.top() + 2.0),
        galley,
        t.muted,
    );
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, words));
    response
}

/// A round button of a row of choices.
pub fn chip(ui: &mut Ui, words: &str, selected: bool) -> Response {
    let t = tokens(ui);
    let enabled = ui.is_enabled();
    let color = faded(t.text, enabled);
    let style = if selected {
        theme::strong()
    } else {
        theme::body()
    };
    let ring_width = if selected { 20.0 } else { 0.0 };
    let max = (ui.available_width().max(ui.max_rect().width()) - 24.0 - ring_width).max(40.0);
    let galley = elided(ui, words, style, color, max);
    let cut = galley.elided;
    let size = Vec2::new(galley.size().x + 24.0 + ring_width, CONTROL);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let fill = if selected || (enabled && response.hovered()) {
        t.surface_3
    } else {
        t.surface_2
    };
    let down = enabled && response.is_pointer_button_down_on();
    let painted = if down { rect.shrink(1.0) } else { rect };
    ui.painter().rect(
        painted,
        Rounding::same(CONTROL / 2.0),
        faded(fill, enabled),
        Stroke::new(1.0_f32, faded(t.edge_strong, enabled)),
    );
    if selected {
        let center = egui::pos2(rect.left() + 17.0, rect.center().y);
        paint_ring(ui, center, 12.0, Ring::Active);
    }
    let pos = egui::pos2(
        rect.left() + 12.0 + ring_width,
        rect.center().y - galley.size().y / 2.0,
    );
    ui.painter().galley(pos, galley, color);
    focus_ring(ui, &response, CONTROL / 2.0);
    response
        .widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, enabled, selected, words));
    if cut {
        response.on_hover_text(words)
    } else {
        response
    }
}

/// An icon (or a spinner) and a sentence that wraps beside it.
pub fn notice(ui: &mut Ui, c: char, color: Color32, words: impl Into<String>) {
    let t = tokens(ui);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        glyph(ui, c, 16.0, color);
        text(ui, words, theme::body(), t.text);
    });
}

/// An error below a field or in a panel.
pub fn error(ui: &mut Ui, words: impl Into<String>) {
    let t = tokens(ui);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        glyph(ui, icon::ERROR, 14.0, t.danger);
        text(ui, words, theme::label(), t.danger);
    });
}

/// A text field with its label above.
pub fn field(
    ui: &mut Ui,
    words: &str,
    value: &mut String,
    width: f32,
    hint: &str,
    password: bool,
) -> Response {
    let t = tokens(ui);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        let label = ui.add(egui::Label::new(rich(words, theme::label(), t.muted)));
        let edit = egui::TextEdit::singleline(value)
            .desired_width(width - 16.0)
            .margin(egui::Margin::symmetric(8.0, 7.0))
            .hint_text(rich(hint, theme::body(), t.faint))
            .password(password);
        let response = ui.add(edit).labelled_by(label.id);
        focus_ring(ui, &response, RADIUS);
        response
    })
    .inner
}

/// A `ComboBox` with the focus ring of the design.
pub fn picker<R>(
    ui: &mut Ui,
    id: impl std::hash::Hash,
    selected: impl Into<egui::WidgetText>,
    width: f32,
    entries: impl FnOnce(&mut Ui) -> R,
) -> Response {
    let shown = egui::ComboBox::from_id_salt(id)
        .selected_text(selected)
        .width(width)
        .truncate()
        .show_ui(ui, entries);
    focus_ring(ui, &shown.response, RADIUS);
    shown.response
}

/// A sentence with `Undo`, at the place of the change. Returns `true` on `Undo`.
pub fn undo_line(ui: &mut Ui, words: &str) -> bool {
    let t = tokens(ui);
    ui.horizontal_wrapped(|ui| {
        glyph(ui, icon::CHECK, 14.0, t.text);
        text(ui, words, theme::body(), t.text);
        Btn::new("Undo").quiet().show(ui).clicked()
    })
    .inner
}

/// A row that puts `right` at the right end of `left`.
pub fn split_row(ui: &mut Ui, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), CONTROL),
        Layout::right_to_left(Align::Center),
        |ui| {
            right(ui);
            ui.with_layout(Layout::left_to_right(Align::Center), left);
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slider_value_stays_on_its_steps_and_in_its_range() {
        assert_eq!(snap(2.2000000000000006, 1.8, 2.8, 0.01), 2.2);
        assert_eq!(snap(0.34, 0.0, 10.0, 0.1), 0.3);
        assert_eq!(snap(-200.0, -100.0, 100.0, 1.0), -100.0);
        assert_eq!(snap(200.0, -100.0, 100.0, 1.0), 100.0);
        assert_eq!(snap(49.6, 0.0, 100.0, 1.0), 50.0);
    }
}

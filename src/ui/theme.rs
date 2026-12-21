//! The design tokens of `DESIGN.md`, the fonts of Windows and the egui style built from them.
//!
//! This is the only place of the window with colour values; the swatches of the Color Lab and
//! the test pattern are content.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui::{
    self, epaint::Shadow, Color32, FontData, FontDefinitions, FontFamily, FontId, Rounding, Stroke,
    TextStyle, Theme, ThemePreference, Visuals,
};
use windows::Win32::Foundation::BOOL;
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

#[derive(Debug, Clone, Copy)]
pub struct Tokens {
    pub bg: Color32,
    pub surface_1: Color32,
    pub surface_2: Color32,
    pub surface_3: Color32,
    pub edge: Color32,
    pub edge_strong: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub faint: Color32,
    /// Emerald: only as a ring (active, focus).
    pub accent: Color32,
    pub action: Color32,
    pub action_hover: Color32,
    pub action_pressed: Color32,
    pub on_action: Color32,
    pub warning: Color32,
    pub danger: Color32,
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

impl Tokens {
    pub const fn dark() -> Self {
        Self {
            bg: hex(0x0B0B0C),
            surface_1: hex(0x131315),
            surface_2: hex(0x1A1A1D),
            surface_3: hex(0x242428),
            edge: hex(0x28282B),
            edge_strong: hex(0x66666C),
            text: hex(0xF4F4F5),
            muted: hex(0xB0B0B6),
            faint: hex(0x8E8E95),
            accent: hex(0x10936B),
            action: hex(0xF4F4F5),
            action_hover: hex(0xDCDCDF),
            action_pressed: hex(0xC6C6CA),
            on_action: hex(0x0B0B0C),
            warning: hex(0xE5AD4A),
            danger: hex(0xF0707A),
        }
    }

    pub const fn light() -> Self {
        Self {
            bg: hex(0xFFFFFF),
            surface_1: hex(0xF6F6F7),
            surface_2: hex(0xEFEFF1),
            surface_3: hex(0xE5E5E8),
            edge: hex(0xE2E2E5),
            edge_strong: hex(0x86868E),
            text: hex(0x0B0B0C),
            muted: hex(0x48484E),
            faint: hex(0x606067),
            accent: hex(0x0A7A58),
            action: hex(0x0B0B0C),
            action_hover: hex(0x2A2A2E),
            action_pressed: hex(0x3C3C3D),
            on_action: hex(0xFFFFFF),
            warning: hex(0x835400),
            danger: hex(0xB3202F),
        }
    }

    pub fn of(ctx: &egui::Context) -> Self {
        match ctx.theme() {
            Theme::Dark => Self::dark(),
            Theme::Light => Self::light(),
        }
    }
}

/// Corner radius of controls.
pub const RADIUS: f32 = 6.0;
/// Corner radius of panels and menus.
pub const RADIUS_PANEL: f32 = 10.0;
/// Height of controls.
pub const CONTROL: f32 = 32.0;

pub fn display() -> TextStyle {
    TextStyle::Name("display".into())
}
pub fn title() -> TextStyle {
    TextStyle::Name("title".into())
}
pub fn body() -> TextStyle {
    TextStyle::Body
}
pub fn strong() -> TextStyle {
    TextStyle::Name("strong".into())
}
pub fn label() -> TextStyle {
    TextStyle::Name("label".into())
}
pub fn number() -> TextStyle {
    TextStyle::Name("number".into())
}
pub fn key() -> TextStyle {
    TextStyle::Name("key".into())
}

pub fn semibold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}
pub fn icon_family() -> FontFamily {
    FontFamily::Name("icons".into())
}

/// Segoe Fluent Icons.
pub mod icon {
    pub const MONITOR: char = '\u{E7F4}';
    pub const PALETTE: char = '\u{E790}';
    pub const BOLT: char = '\u{E945}';
    pub const GEAR: char = '\u{E713}';
    pub const CHECK: char = '\u{E73E}';
    pub const WARNING: char = '\u{E7BA}';
    pub const ERROR: char = '\u{E783}';
    pub const REFRESH: char = '\u{E72C}';
    pub const EXPAND: char = '\u{E740}';
    pub const BRIGHTNESS: char = '\u{E706}';
    pub const CLOSE: char = '\u{E711}';
    pub const INFO: char = '\u{E946}';
    pub const DELETE: char = '\u{E74D}';
    pub const SAVE: char = '\u{E74E}';
    pub const ADD: char = '\u{E710}';
    pub const RENAME: char = '\u{E8AC}';
    pub const OPEN_FILE: char = '\u{E8E5}';
    pub const SEARCH: char = '\u{E721}';
    pub const COPY: char = '\u{E8C8}';
}

static ICONS: AtomicBool = AtomicBool::new(false);
static MOTION: AtomicBool = AtomicBool::new(true);

/// Without the icon font the window shows words only.
pub fn has_icons() -> bool {
    ICONS.load(Ordering::Relaxed)
}

/// `false` if animations are turned off in Windows.
pub fn motion() -> bool {
    MOTION.load(Ordering::Relaxed)
}

fn windows_animations() -> bool {
    let mut on = BOOL(1);
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut on as *mut BOOL).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    asked.is_err() || on.as_bool()
}

/// Adds the fonts of Windows in front of egui's own, which stay as fallback.
fn fonts() -> (FontDefinitions, bool) {
    let dir = std::env::var_os("WINDIR").map(|w| PathBuf::from(w).join("Fonts"));
    let read = |names: &[&str]| {
        let dir = dir.as_ref()?;
        names.iter().find_map(|n| std::fs::read(dir.join(n)).ok())
    };
    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, data: Option<Vec<u8>>, family: FontFamily, base: FontFamily| {
        let mut list = fonts.families.get(&base).cloned().unwrap_or_default();
        let found = data.is_some();
        if let Some(data) = data {
            fonts
                .font_data
                .insert(name.to_string(), FontData::from_owned(data));
            list.insert(0, name.to_string());
        }
        fonts.families.insert(family, list);
        found
    };
    let ui = FontFamily::Proportional;
    let mono = FontFamily::Monospace;
    add("segoe", read(&["segoeui.ttf"]), ui.clone(), ui.clone());
    add(
        "segoe-semibold",
        read(&["seguisb.ttf", "segoeui.ttf"]),
        semibold_family(),
        ui.clone(),
    );
    add(
        "cascadia",
        read(&["CascadiaMono.ttf", "consola.ttf"]),
        mono.clone(),
        mono,
    );
    let icons = add(
        "fluent-icons",
        read(&["SegoeIcons.ttf", "segmdl2.ttf"]),
        icon_family(),
        ui,
    );
    (fonts, icons)
}

fn visuals(t: Tokens, dark: bool) -> Visuals {
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.window_fill = t.surface_1;
    v.panel_fill = t.bg;
    v.extreme_bg_color = t.bg;
    v.faint_bg_color = t.surface_1;
    v.code_bg_color = t.surface_2;
    v.window_shadow = Shadow::NONE;
    v.popup_shadow = Shadow::NONE;
    v.window_stroke = Stroke::new(1.0_f32, t.edge_strong);
    v.window_rounding = Rounding::same(RADIUS_PANEL);
    v.menu_rounding = Rounding::same(RADIUS_PANEL);
    v.selection.bg_fill = t.surface_3;
    v.selection.stroke = Stroke::new(1.0_f32, t.text);
    v.warn_fg_color = t.warning;
    v.error_fg_color = t.danger;
    v.hyperlink_color = t.text;
    v.text_cursor.stroke = Stroke::new(1.5_f32, t.text);
    let w = &mut v.widgets;
    for (state, fill, edge) in [
        (&mut w.noninteractive, t.surface_1, t.edge),
        (&mut w.inactive, t.surface_2, t.edge_strong),
        (&mut w.hovered, t.surface_3, t.edge_strong),
        (&mut w.active, t.surface_3, t.edge_strong),
        (&mut w.open, t.surface_3, t.edge_strong),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0_f32, edge);
        state.fg_stroke = Stroke::new(1.0_f32, t.text);
        state.rounding = Rounding::same(RADIUS);
        state.expansion = 0.0;
    }
    v
}

/// Switches theme instantly (no CSS/egui fade flash). `None` follows Windows.
pub fn set_theme_pref(ctx: &egui::Context, forced: Option<Theme>) {
    ctx.set_theme(match forced {
        Some(Theme::Dark) => ThemePreference::Dark,
        Some(Theme::Light) => ThemePreference::Light,
        None => ThemePreference::System,
    });
    ctx.all_styles_mut(|style| {
        // Keep hover/control motion crisp without theme transition lag.
        style.visuals.window_shadow = Shadow::NONE;
    });
    ctx.request_repaint();
}

/// Fonts, text styles and both themes. `forced` overrides the theme of Windows.
pub fn install(ctx: &egui::Context, forced: Option<Theme>) {
    let (fonts, icons) = fonts();
    ctx.set_fonts(fonts);
    ICONS.store(icons, Ordering::Relaxed);
    MOTION.store(windows_animations(), Ordering::Relaxed);

    ctx.set_theme(match forced {
        Some(Theme::Dark) => ThemePreference::Dark,
        Some(Theme::Light) => ThemePreference::Light,
        None => ThemePreference::System,
    });
    ctx.set_visuals_of(Theme::Dark, visuals(Tokens::dark(), true));
    ctx.set_visuals_of(Theme::Light, visuals(Tokens::light(), false));
    ctx.all_styles_mut(|style| {
        let ui = FontFamily::Proportional;
        let mono = FontFamily::Monospace;
        let semi = semibold_family();
        style.text_styles = [
            (display(), FontId::new(22.0, semi.clone())),
            (title(), FontId::new(17.0, semi.clone())),
            (TextStyle::Heading, FontId::new(17.0, semi.clone())),
            (body(), FontId::new(14.0, ui.clone())),
            (TextStyle::Button, FontId::new(14.0, ui.clone())),
            (strong(), FontId::new(14.0, semi)),
            (label(), FontId::new(12.0, ui.clone())),
            (TextStyle::Small, FontId::new(12.0, ui)),
            (number(), FontId::new(12.0, mono.clone())),
            (TextStyle::Monospace, FontId::new(12.0, mono.clone())),
            (key(), FontId::new(11.0, mono)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size.y = CONTROL;
        style.interaction.tooltip_delay = 0.5;
        style.interaction.tooltip_grace_time = 0.3;
        style.interaction.selectable_labels = false;
        style.animation_time = if motion() { 0.12 } else { 0.0 };
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel_lum(c: Color32) -> f64 {
        let ch = |v: u8| {
            let s = f64::from(v) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
    }

    fn contrast(a: Color32, b: Color32) -> f64 {
        let (la, lb) = (rel_lum(a), rel_lum(b));
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn non_text_control_borders_and_accent_meet_wcag_3_to_1() {
        let d = Tokens::dark();
        assert!(
            contrast(d.edge_strong, d.surface_2) >= 3.0,
            "dark edge_strong contrast: {:.2}",
            contrast(d.edge_strong, d.surface_2)
        );
        assert!(
            contrast(d.accent, d.surface_3) >= 3.0,
            "dark accent contrast: {:.2}",
            contrast(d.accent, d.surface_3)
        );
        let l = Tokens::light();
        assert!(
            contrast(l.edge_strong, l.surface_2) >= 3.0,
            "light edge_strong contrast: {:.2}",
            contrast(l.edge_strong, l.surface_2)
        );
        assert!(
            contrast(l.accent, l.surface_3) >= 3.0,
            "light accent contrast: {:.2}",
            contrast(l.accent, l.surface_3)
        );
    }
}

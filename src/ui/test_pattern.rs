//! The fullscreen test pattern on one display. Moved as it was: its colours are content,
//! not theme.

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Vec2};

use super::theme;
use crate::display::monitor_logical_bounds;

const CHECKER: &[(&str, [u8; 3])] = &[
    ("Dark skin", [115, 82, 68]),
    ("Light skin", [194, 150, 130]),
    ("Blue sky", [98, 122, 157]),
    ("Foliage", [87, 108, 67]),
    ("Blue flower", [133, 128, 177]),
    ("Bluish green", [103, 189, 170]),
    ("Orange", [214, 126, 44]),
    ("Purplish blue", [80, 91, 166]),
    ("Moderate red", [193, 90, 99]),
    ("Purple", [94, 60, 108]),
    ("Yellow green", [157, 188, 64]),
    ("Orange yellow", [224, 163, 46]),
    ("Blue", [56, 61, 150]),
    ("Green", [70, 148, 73]),
    ("Red", [175, 54, 60]),
    ("Yellow", [231, 199, 31]),
    ("Magenta", [187, 86, 149]),
    ("Cyan", [8, 133, 161]),
    ("White", [243, 243, 242]),
    ("Neutral 8", [200, 200, 200]),
    ("Neutral 6.5", [160, 160, 160]),
    ("Neutral 5", [122, 122, 121]),
    ("Neutral 3.5", [85, 85, 85]),
    ("Black", [52, 52, 52]),
];

pub fn run_test_pattern(gdi_name: &str) -> Result<(), String> {
    let mut vb = egui::ViewportBuilder::default()
        .with_title("Test pattern – Colorway")
        .with_decorations(false)
        .with_always_on_top();
    if let Some((x, y, w, h)) = monitor_logical_bounds(gdi_name) {
        vb = vb
            .with_position(Pos2::new(x, y))
            .with_inner_size(Vec2::new(w, h));
    } else {
        vb = vb.with_fullscreen(true);
    }
    let icon = include_bytes!("../../assets/icon-256.png");
    if let Ok(icon) = eframe::icon_data::from_png_bytes(icon) {
        vb = vb.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport: vb,
        ..Default::default()
    };

    eframe::run_native(
        "Test pattern",
        options,
        Box::new(|cc| {
            theme::install(&cc.egui_ctx, None);
            Ok(Box::new(TestPatternApp))
        }),
    )
    .map_err(|e| e.to_string())
}

struct TestPatternApp;

impl eframe::App for TestPatternApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.pointer.any_click()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Color32::BLACK))
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                let p = ui.painter();
                let w = rect.width();
                let h = rect.height();
                let band = h / 5.0;

                let bars = [
                    Color32::WHITE,
                    Color32::from_rgb(255, 255, 0),
                    Color32::from_rgb(0, 255, 255),
                    Color32::from_rgb(0, 255, 0),
                    Color32::from_rgb(255, 0, 255),
                    Color32::from_rgb(255, 0, 0),
                    Color32::from_rgb(0, 0, 255),
                    Color32::BLACK,
                ];
                let bw = w / bars.len() as f32;
                for (i, &c) in bars.iter().enumerate() {
                    let r = Rect::from_min_size(
                        Pos2::new(rect.left() + i as f32 * bw, rect.top()),
                        Vec2::new(bw + 1.0, band),
                    );
                    p.rect_filled(r, 0.0, c);
                }

                let ramps = [[255u8, 255, 255], [255, 0, 0], [0, 255, 0], [0, 0, 255]];
                let rh = band / ramps.len() as f32;
                let sw_grad = w / 256.0;
                for (ri, &rgb) in ramps.iter().enumerate() {
                    let y = rect.top() + band + ri as f32 * rh;
                    for s in 0..256 {
                        let c = Color32::from_rgb(
                            ((rgb[0] as u32 * s) / 255) as u8,
                            ((rgb[1] as u32 * s) / 255) as u8,
                            ((rgb[2] as u32 * s) / 255) as u8,
                        );
                        let r = Rect::from_min_size(
                            Pos2::new(rect.left() + s as f32 * sw_grad, y),
                            Vec2::new(sw_grad + 1.0, rh + 0.5),
                        );
                        p.rect_filled(r, 0.0, c);
                    }
                }

                let cy = rect.top() + 2.0 * band;
                let cw = w / 6.0;
                let ch = (2.0 * band) / 4.0;
                for (i, &(name, rgb)) in CHECKER.iter().enumerate() {
                    let x = rect.left() + (i % 6) as f32 * cw;
                    let y = cy + (i / 6) as f32 * ch;
                    let r = Rect::from_min_size(Pos2::new(x, y), Vec2::new(cw + 0.5, ch + 0.5));
                    p.rect_filled(r, 0.0, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
                    let lum =
                        0.2126 * rgb[0] as f32 + 0.7152 * rgb[1] as f32 + 0.0722 * rgb[2] as f32;
                    let tc = if lum > 130.0 {
                        Color32::BLACK
                    } else {
                        Color32::WHITE
                    };
                    p.text(
                        Pos2::new(x + 8.0, y + 6.0),
                        Align2::LEFT_TOP,
                        name,
                        FontId::proportional((ch / 7.5).clamp(11.0, 20.0)),
                        tc,
                    );
                }

                let sy = rect.top() + 4.0 * band;
                let step_w = w / 42.0;
                for i in 0u8..=20 {
                    let rb = Rect::from_min_size(
                        Pos2::new(rect.left() + i as f32 * step_w, sy),
                        Vec2::new(step_w + 0.5, band),
                    );
                    p.rect_filled(rb, 0.0, Color32::from_rgb(i, i, i));

                    let v = 235 + i;
                    let rw = Rect::from_min_size(
                        Pos2::new(rect.left() + (21 + i) as f32 * step_w, sy),
                        Vec2::new(step_w + 0.5, band),
                    );
                    p.rect_filled(rw, 0.0, Color32::from_rgb(v, v, v));
                }

                let footer_h = 30.0;
                p.rect_filled(
                    Rect::from_min_max(
                        Pos2::new(rect.left(), rect.bottom() - footer_h),
                        Pos2::new(rect.right(), rect.bottom()),
                    ),
                    0.0,
                    Color32::from_black_alpha(190),
                );
                p.text(
                    Pos2::new(rect.left() + 12.0, rect.bottom() - 8.0),
                    Align2::LEFT_BOTTOM,
                    "Black steps 0–20 (can you tell them all apart?)        White steps 235–255        Esc or click to close",
                    FontId::proportional(13.0),
                    Color32::from_rgb(235, 235, 240),
                );
            });
    }
}

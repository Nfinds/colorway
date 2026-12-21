//! The native window around the views, for the program and for the demo.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use eframe::egui;

use super::app::App;
use super::backend::Backend;
use super::screenshot::Screenshot;
use super::theme;
use super::{DashboardTab, Options};

/// Drives the window into a situation to look at; returns `true` once it is there.
pub type Script = Box<dyn FnMut(&mut App) -> bool>;

struct Window {
    app: App,
    script: Option<Script>,
    scroll: Option<f32>,
    screenshot: Option<Screenshot>,
}

impl eframe::App for Window {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let settled = self.app.settled();
        let arrived = match &mut self.script {
            Some(script) if settled => script(&mut self.app),
            Some(_) => false,
            None => true,
        };
        // Scrolled once, when the content is there: egui then keeps the offset within it.
        let ready = settled && arrived;
        let scroll = if ready { self.scroll.take() } else { None };
        self.app.frame(ctx, scroll);
        if let Some(screenshot) = &mut self.screenshot {
            if screenshot.update(ctx, ready) {
                // Also with unsaved changes: nobody is there to answer.
                self.app.close_now();
            }
        }
    }
}

pub fn run(
    backend: Arc<dyn Backend>,
    view: DashboardTab,
    lab_open: Arc<AtomicBool>,
    options: Options,
    script: Option<Script>,
) -> Result<(), String> {
    let (width, height) = options.size.unwrap_or((1120.0, 740.0));
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Colorway")
        .with_inner_size([width, height])
        .with_min_inner_size([520.0, 520.0]);
    let icon = include_bytes!("../../assets/icon-256.png");
    if let Ok(icon) = eframe::icon_data::from_png_bytes(icon) {
        viewport = viewport.with_icon(icon);
    }
    let native = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "Colorway",
        native,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx, options.theme);
            let mut app = App::new(backend, cc.egui_ctx.clone(), view, lab_open);
            app.theme_pref = options.theme;
            Ok(Box::new(Window {
                app,
                script,
                scroll: options.scroll,
                screenshot: options.screenshot.map(Screenshot::new),
            }))
        }),
    )
    .map_err(|e| e.to_string())
}

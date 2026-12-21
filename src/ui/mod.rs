//! The on-demand window (`--ui`), the test pattern and the demo (`--demo`).

mod app;
mod automation;
mod backend;
mod color_lab;
mod demo;
mod displays;
mod learn;
mod model;
mod palette;
mod screenshot;
mod shell;
mod system;
mod test_pattern;
mod theme;
mod widgets;
mod window;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use eframe::egui::Theme;

use crate::engine::Engine;
use crate::ipc;

pub use demo::run as run_demo;
pub use test_pattern::run_test_pattern;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashboardTab {
    Overview,
    Lab,
    Auto,
    Tools,
}

impl DashboardTab {
    pub fn from_arg(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "lab" | "farblabor" => Self::Lab,
            "auto" | "jellyfin" => Self::Auto,
            "tools" | "status" | "log" | "learn" | "system" => Self::Tools,
            _ => Self::Overview,
        }
    }
}

/// How the window is opened.
#[derive(Debug, Default, Clone)]
pub struct Options {
    pub size: Option<(f32, f32)>,
    pub screenshot: Option<PathBuf>,
    /// `None` follows Windows.
    pub theme: Option<Theme>,
    /// Scroll position of the view, for screenshots of the demo.
    pub scroll: Option<f32>,
}

/// The value of `--theme`.
pub fn parse_theme(s: &str) -> Option<Theme> {
    match s.to_ascii_lowercase().as_str() {
        "light" => Some(Theme::Light),
        "dark" => Some(Theme::Dark),
        _ => None,
    }
}

pub fn run_dashboard(
    engine: Arc<Engine>,
    view: DashboardTab,
    options: Options,
) -> Result<(), String> {
    if view == DashboardTab::Lab {
        let _ = ipc::send_command("lab-start");
    }
    let lab_open = Arc::new(AtomicBool::new(view == DashboardTab::Lab));
    let backend = Arc::new(backend::RealBackend::new(Arc::clone(&engine)));
    let result = window::run(backend, view, Arc::clone(&lab_open), options, None);

    // Closed from the Color Lab: the display still shows the preview.
    if lab_open.load(Ordering::Relaxed) && ipc::send_command("lab-end").is_err() {
        if let Some(profile) = engine.active_profile() {
            let _ = engine.apply(&profile, true, "Color Lab closed");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arguments_of_the_old_windows_still_open_their_view() {
        for (arg, view) in [
            ("lab", DashboardTab::Lab),
            ("farblabor", DashboardTab::Lab),
            ("jellyfin", DashboardTab::Auto),
            ("learn", DashboardTab::Tools),
            ("status", DashboardTab::Tools),
            ("overview", DashboardTab::Overview),
            ("anything", DashboardTab::Overview),
        ] {
            assert_eq!(DashboardTab::from_arg(arg), view, "{arg}");
        }
    }

    #[test]
    fn the_theme_follows_windows_unless_one_is_named() {
        assert_eq!(parse_theme("Light"), Some(Theme::Light));
        assert_eq!(parse_theme("dark"), Some(Theme::Dark));
        assert_eq!(parse_theme("system"), None);
    }
}

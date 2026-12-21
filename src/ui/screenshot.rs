//! `--screenshot <file>`: one picture of the finished window as PNG, then the window closes.
//! The only file this writes is the one named.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, ViewportCommand};

/// How long the window has to stay finished, so animations are over.
const CALM: Duration = Duration::from_millis(500);
/// A window that never finishes is captured anyway.
const LATEST: Duration = Duration::from_secs(10);

/// If a requested screenshot never arrives (e.g. minimized/occluded), stop waiting.
const AFTER_REQUEST: Duration = Duration::from_secs(5);

pub struct Screenshot {
    path: PathBuf,
    started: Instant,
    ready_since: Option<Instant>,
    requested_at: Option<Instant>,
}

impl Screenshot {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            started: Instant::now(),
            ready_since: None,
            requested_at: None,
        }
    }

    /// Call after the frame was drawn. `true` once the picture is written and the window may close.
    pub fn update(&mut self, ctx: &egui::Context, ready: bool) -> bool {
        let image = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            if let Err(e) = self.save(&image) {
                eprintln!("Screenshot not written: {e}");
            }
            return true;
        }
        let now = Instant::now();
        if let Some(at) = self.requested_at {
            if now.duration_since(at) >= AFTER_REQUEST {
                eprintln!("Screenshot timed out waiting for frame capture.");
                return true;
            }
            ctx.request_repaint_after(Duration::from_millis(50));
            return false;
        }
        if ready {
            self.ready_since.get_or_insert(now);
        } else {
            self.ready_since = None;
        }
        let calm = self.ready_since.is_some_and(|since| now - since >= CALM);
        if calm || self.started.elapsed() >= LATEST {
            self.requested_at = Some(now);
            ctx.send_viewport_cmd(ViewportCommand::Screenshot);
        }
        ctx.request_repaint_after(Duration::from_millis(50));
        false
    }

    fn save(&self, image: &egui::ColorImage) -> Result<(), String> {
        let [width, height] = image.size;
        let rgba: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        image::RgbaImage::from_raw(width as u32, height as u32, rgba)
            .ok_or_else(|| "unexpected image size".to_string())?
            .save_with_format(&self.path, image::ImageFormat::Png)
            .map_err(|e| e.to_string())
    }
}

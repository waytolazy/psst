//! Image viewer: fit to pane, zoom at the cursor (wheel / pinch), drag to pan,
//! double-click to reset, dark checkerboard behind transparency.

use crate::theme::Theme;
use egui::{Color32, Pos2, Rect, Sense, Vec2};
use std::path::Path;

const MIN_SCALE: f32 = 0.02;
const MAX_SCALE: f32 = 64.0;

/// `file://` URI for a path (egui_extras' file loader strips the prefix).
pub fn file_uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// Scale that fits `img` into `view` without upscaling.
pub fn fit_scale(img: Vec2, view: Vec2) -> f32 {
    if img.x <= 0.0 || img.y <= 0.0 {
        return 1.0;
    }
    (view.x / img.x).min(view.y / img.y).clamp(MIN_SCALE, 1.0)
}

/// Zoom from `scale` by `factor` keeping the image point under `pointer`
/// fixed. `center` is the image center on screen. Returns (scale, center).
pub fn zoom_at(scale: f32, center: Pos2, pointer: Pos2, factor: f32) -> (f32, Pos2) {
    let new = (scale * factor).clamp(MIN_SCALE, MAX_SCALE);
    let k = new / scale;
    (new, pointer + (center - pointer) * k)
}

pub struct ImageView {
    uri: String,
    /// `None` = fit to the pane.
    scale: Option<f32>,
    /// Offset of the image center from the pane center.
    pan: Vec2,
    /// Texel size once loaded.
    pub size: Option<Vec2>,
    pub error: Option<String>,
}

impl ImageView {
    pub fn new(path: &Path) -> Self {
        ImageView { uri: file_uri(path), scale: None, pan: Vec2::ZERO, size: None, error: None }
    }

    /// Point at a new path (rename) or force a reload (changed on disk).
    pub fn reload(&mut self, ctx: &egui::Context, path: &Path) {
        ctx.forget_image(&self.uri);
        self.uri = file_uri(path);
        ctx.forget_image(&self.uri);
        self.size = None;
        self.error = None;
    }

    /// Current zoom (for the status line).
    pub fn zoom_label(&self, view: Vec2) -> String {
        let s = match (self.scale, self.size) {
            (Some(s), _) => s,
            (None, Some(sz)) => fit_scale(sz, view),
            _ => 1.0,
        };
        format!("{:.0}%", s * 100.0)
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, theme: &Theme) -> Vec2 {
        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, theme.bg.0);
        let tex = ui.ctx().try_load_texture(&self.uri, egui::TextureOptions::LINEAR, egui::SizeHint::default());
        let texture = match tex {
            Ok(egui::load::TexturePoll::Ready { texture }) => texture,
            Ok(egui::load::TexturePoll::Pending { .. }) => {
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, "Loading…", egui::FontId::proportional(13.0), theme.text_dim.0);
                return rect.size();
            }
            Err(e) => {
                let msg = format!("Cannot display image: {e}");
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, &msg, egui::FontId::proportional(13.0), theme.error.0);
                self.error = Some(msg);
                return rect.size();
            }
        };
        self.size = Some(texture.size);
        let fit = fit_scale(texture.size, rect.size() - Vec2::splat(32.0));
        let mut scale = self.scale.unwrap_or(fit);
        let mut center = rect.center() + self.pan;

        if resp.double_clicked() {
            self.scale = None;
            self.pan = Vec2::ZERO;
            scale = fit;
            center = rect.center();
        }
        if resp.dragged() {
            center += resp.drag_delta();
        }
        if let Some(p) = resp.hover_pos() {
            let (wheel, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let factor = (wheel * 0.0025).exp() * pinch;
            if (factor - 1.0).abs() > 1e-4 {
                let (s, c) = zoom_at(scale, center, p, factor);
                scale = s;
                center = c;
                self.scale = Some(s);
                ui.input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
            }
        }
        if resp.dragged() || self.scale.is_some() {
            self.pan = center - rect.center();
        }
        if resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }

        let img_rect = Rect::from_center_size(center, texture.size * scale);
        paint_checkerboard(&painter, img_rect.intersect(rect));
        painter.image(texture.id, img_rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        rect.size()
    }
}

/// Dark checkerboard as one mesh.
fn paint_checkerboard(painter: &egui::Painter, rect: Rect) {
    if !rect.is_positive() {
        return;
    }
    const TILE: f32 = 10.0;
    let (a, b) = (Color32::from_gray(22), Color32::from_gray(34));
    let mut mesh = egui::Mesh::default();
    mesh.add_colored_rect(rect, a);
    let cols = (rect.width() / TILE).ceil() as i32;
    let rows = (rect.height() / TILE).ceil() as i32;
    for y in 0..rows {
        for x in 0..cols {
            if (x + y) % 2 == 1 {
                let min = rect.min + Vec2::new(x as f32 * TILE, y as f32 * TILE);
                let r = Rect::from_min_size(min, Vec2::splat(TILE)).intersect(rect);
                mesh.add_colored_rect(r, b);
            }
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_never_upscales() {
        assert_eq!(fit_scale(Vec2::new(100.0, 50.0), Vec2::new(1000.0, 1000.0)), 1.0);
        assert_eq!(fit_scale(Vec2::new(2000.0, 1000.0), Vec2::new(1000.0, 1000.0)), 0.5);
        assert_eq!(fit_scale(Vec2::new(1000.0, 4000.0), Vec2::new(1000.0, 1000.0)), 0.25);
        assert_eq!(fit_scale(Vec2::ZERO, Vec2::new(10.0, 10.0)), 1.0);
    }

    #[test]
    fn zoom_keeps_point_under_cursor() {
        let center = Pos2::new(100.0, 100.0);
        let pointer = Pos2::new(150.0, 120.0);
        let scale = 1.0;
        // Image-space point under the pointer before zooming.
        let before = (pointer - center) / scale;
        let (s, c) = zoom_at(scale, center, pointer, 2.0);
        assert_eq!(s, 2.0);
        let after = (pointer - c) / s;
        assert!((before - after).length() < 1e-4);
        // Clamped.
        assert_eq!(zoom_at(60.0, center, pointer, 10.0).0, MAX_SCALE);
    }

    #[test]
    fn uris() {
        assert!(file_uri(Path::new("/a/b.png")).starts_with("file://"));
        assert!(file_uri(Path::new("/a/b.png")).ends_with("b.png"));
    }
}

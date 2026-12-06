//! Small shared UI helpers for the git views (OLED-minimal styling).

use crate::theme::Theme;
use egui::{Color32, CursorIcon, Id, Key, Response, RichText, Sense, Stroke, Vec2};
use egui_phosphor::regular as icon;

/// Arrow glyph for proportional text (the default UI font lacks `→`).
pub const ARROW: &str = icon::ARROW_RIGHT;

/// Frameless icon button: dim, brightening on hover. Disabled = faint.
pub fn icon_button(ui: &mut egui::Ui, theme: &Theme, glyph: &str, tip: &str, enabled: bool) -> Response {
    let size = Vec2::splat(20.0);
    let (rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let color = if !enabled {
        theme.text_faint.0
    } else if resp.hovered() {
        theme.text.0
    } else {
        theme.text_dim.0
    };
    if enabled && resp.hovered() {
        ui.painter().rect_filled(rect, 3.0, theme.surface_active.0);
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(14.0), color);
    // Disabled buttons only sense hover, so they never report clicks.
    if tip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tip)
    }
}

/// Compact text button with a 1px outline.
pub fn small_button(ui: &mut egui::Ui, theme: &Theme, label: &str, enabled: bool) -> Response {
    let text = RichText::new(label).size(11.5).color(if enabled { theme.text.0 } else { theme.text_faint.0 });
    ui.add_enabled(
        enabled,
        egui::Button::new(text)
            .fill(theme.bg.0)
            .stroke(Stroke::new(1.0, theme.border.0))
            .corner_radius(3.0)
            .min_size(Vec2::new(0.0, 20.0)),
    )
}

/// Color for a status letter.
pub fn status_color(theme: &Theme, letter: char) -> Color32 {
    match letter {
        'A' | '?' => theme.success.0,
        'M' | 'T' => theme.warning.0,
        'D' | 'U' => theme.error.0,
        _ => theme.text_dim.0,
    }
}

/// `src/app/main.rs` → (`main.rs`, `src/app`).
pub fn split_path(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some((dir, name)) => (name, dir),
        None => (path, ""),
    }
}

/// A phosphor icon for a file name.
pub fn file_icon(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    match ext {
        "rs" => icon::FILE_RS,
        "js" | "mjs" | "cjs" => icon::FILE_JS,
        "jsx" => icon::FILE_JSX,
        "ts" | "mts" | "cts" => icon::FILE_TS,
        "tsx" => icon::FILE_TSX,
        "py" => icon::FILE_PY,
        "c" | "h" => icon::FILE_C,
        "cpp" | "cc" | "cxx" | "hpp" => icon::FILE_CPP,
        "cs" => icon::FILE_C_SHARP,
        "css" | "scss" | "sass" | "less" => icon::FILE_CSS,
        "html" | "htm" => icon::FILE_HTML,
        "md" | "markdown" => icon::FILE_MD,
        "sql" => icon::FILE_SQL,
        "vue" => icon::FILE_VUE,
        "svg" => icon::FILE_SVG,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" => icon::FILE_IMAGE,
        "pdf" => icon::FILE_PDF,
        "zip" | "gz" | "tgz" | "xz" | "7z" | "rar" | "tar" => icon::FILE_ZIP,
        "lock" => icon::FILE_LOCK,
        "csv" => icon::FILE_CSV,
        "txt" | "log" => icon::FILE_TEXT,
        "toml" | "ini" | "cfg" | "conf" | "yaml" | "yml" | "json" => icon::FILE_INI,
        _ => icon::FILE,
    }
}

/// Paint `text` left-aligned at `pos`, clipped to `max_width` with an
/// ellipsis. Returns the painted width.
pub fn paint_text_clipped(
    ui: &egui::Ui,
    pos: egui::Pos2,
    text: &str,
    font: egui::FontId,
    color: Color32,
    max_width: f32,
) -> f32 {
    if max_width <= 4.0 || text.is_empty() {
        return 0.0;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width);
    let galley = ui.painter().layout_job(job);
    let w = galley.size().x;
    let y = pos.y - galley.size().y / 2.0;
    ui.painter().galley(egui::pos2(pos.x, y), galley, color);
    w
}

/// Result of a confirmation dialog this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmResult {
    Confirm,
    Cancel,
}

/// A small modal asking to confirm a destructive action.
pub fn confirm_modal(
    ctx: &egui::Context,
    theme: &Theme,
    id: Id,
    title: &str,
    body: &str,
    confirm_label: &str,
) -> Option<ConfirmResult> {
    let frame = egui::Frame::new()
        .fill(theme.panel.0)
        .stroke(Stroke::new(1.0, theme.border.0))
        .corner_radius(8)
        .inner_margin(16);
    let mut result = None;
    let m = egui::Modal::new(id).frame(frame).show(ctx, |ui| {
        ui.set_max_width(380.0);
        ui.label(RichText::new(title).strong().color(theme.text.0));
        ui.add_space(6.0);
        ui.add(egui::Label::new(RichText::new(body).color(theme.text_dim.0)).wrap());
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                result = Some(ConfirmResult::Cancel);
            }
            let b = egui::Button::new(RichText::new(confirm_label).color(theme.error.0))
                .stroke(Stroke::new(1.0, theme.error.0.gamma_multiply(0.6)));
            if ui.add(b).clicked() {
                result = Some(ConfirmResult::Confirm);
            }
        });
    });
    if result.is_none() && m.should_close() {
        result = Some(ConfirmResult::Cancel);
    }
    result
}

/// Centered dim message with an optional icon, for empty/error states.
pub fn empty_state(ui: &mut egui::Ui, theme: &Theme, glyph: &str, text: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(24.0);
        if !glyph.is_empty() {
            ui.label(RichText::new(glyph).size(26.0).color(theme.text_faint.0));
            ui.add_space(6.0);
        }
        ui.add(egui::Label::new(RichText::new(text).color(theme.text_dim.0)).wrap());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_icons() {
        assert_eq!(split_path("a/b/c.rs"), ("c.rs", "a/b"));
        assert_eq!(split_path("c.rs"), ("c.rs", ""));
        assert_eq!(split_path("ü/é.txt"), ("é.txt", "ü"));
        assert_eq!(file_icon("MAIN.RS"), icon::FILE_RS);
        assert_eq!(file_icon("Makefile"), icon::FILE);
        assert_eq!(file_icon(".gitignore"), icon::FILE);
    }

    #[test]
    fn colors() {
        let t = Theme::oled();
        assert_eq!(status_color(&t, 'A'), t.success.0);
        assert_eq!(status_color(&t, 'D'), t.error.0);
        assert_eq!(status_color(&t, 'R'), t.text_dim.0);
    }
}

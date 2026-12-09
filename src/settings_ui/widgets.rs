//! Small building blocks shared by the settings sections: label/control rows,
//! a switch, a segmented control, and sliders that apply on release.

use crate::theme::{Hex, Theme};
use egui::{vec2, Align, Color32, Layout, Response, RichText, Sense, Stroke, StrokeKind, Ui};
use std::ops::RangeInclusive;

/// Vertical gap between rows.
const ROW_GAP: f32 = 14.0;
/// Share of the row given to the label and its description.
const TEXT_SHARE: f32 = 0.58;

/// Section heading with an optional one-line explanation.
pub fn heading(ui: &mut Ui, t: &Theme, title: &str, about: &str) {
    ui.label(RichText::new(title).heading().color(t.text.0));
    if !about.is_empty() {
        ui.add_space(2.0);
        ui.add(egui::Label::new(RichText::new(about).color(t.text_dim.0)).wrap());
    }
    ui.add_space(14.0);
}

/// Small caption introducing a group of rows.
pub fn group(ui: &mut Ui, t: &Theme, title: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(title.to_uppercase()).small().color(t.text_dim.0));
    ui.add_space(6.0);
}

/// Dimmed explanatory paragraph.
pub fn note(ui: &mut Ui, t: &Theme, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).small().color(t.text_dim.0)).wrap());
}

/// Thin horizontal divider.
pub fn divider(ui: &mut Ui, t: &Theme) {
    ui.add_space(4.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, t.border.0));
    ui.add_space(ROW_GAP);
}

/// One setting: label and dimmed description on the left, the control(s) on
/// the right, centered on each other. Controls are laid out right-to-left, so
/// add the rightmost first.
pub fn row<R>(ui: &mut Ui, t: &Theme, label: &str, about: &str, add_control: impl FnOnce(&mut Ui) -> R) -> R {
    const LINE_GAP: f32 = 2.0;
    let full_width = ui.available_width();
    let text_width = (full_width * TEXT_SHARE).floor().max(80.0);
    let body = egui::TextStyle::Body.resolve(ui.style());
    let small = egui::TextStyle::Small.resolve(ui.style());
    // (A disabled `ui` fades whatever its painter draws.)
    let label = ui.painter().layout(label.to_owned(), body, t.text.0, text_width);
    let about = (!about.is_empty()).then(|| ui.painter().layout(about.to_owned(), small, t.text_dim.0, text_width));
    let text_height = label.size().y + about.as_ref().map_or(0.0, |a| LINE_GAP + a.size().y);
    let height = text_height.max(ui.spacing().interact_size.y);

    let (rect, _) = ui.allocate_exact_size(vec2(full_width, height), Sense::hover());
    let mut pos = egui::pos2(rect.left(), rect.center().y - text_height / 2.0);
    let label_height = label.size().y;
    ui.painter().galley(pos, label, t.text.0);
    if let Some(about) = about {
        pos.y += label_height + LINE_GAP;
        ui.painter().galley(pos, about, t.text_dim.0);
    }

    let controls = egui::Rect::from_min_max(egui::pos2(rect.left() + text_width + 12.0, rect.top()), rect.max);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(controls).layout(Layout::right_to_left(Align::Center)));
    let result = add_control(&mut child);
    ui.add_space(ROW_GAP);
    result
}

/// An on/off switch. Returns `true` when it was flipped.
pub fn switch(ui: &mut Ui, t: &Theme, on: &mut bool) -> bool {
    let size = vec2(32.0, 18.0);
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, ui.is_enabled(), *on, ""));
    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
        let track = t.surface_active.0.lerp_to_gamma(t.accent.0, how_on);
        let knob = t.text_dim.0.lerp_to_gamma(t.bg.0, how_on);
        let outline = if response.has_focus() || response.hovered() { t.text_dim.0 } else { t.border.0 };
        // A rounded rectangle with a rounded-square knob: no pills, no circles.
        ui.painter().rect(rect, crate::theme::radius::SMALL + 1, track, Stroke::new(1.0, outline), StrokeKind::Inside);
        let half = rect.height() / 2.0;
        let x = egui::lerp((rect.left() + half)..=(rect.right() - half), how_on);
        crate::theme::marker(ui.painter(), egui::pos2(x, rect.center().y), rect.height() - 8.0, knob);
    }
    response.changed()
}

/// A row with a [`switch`]. Returns `true` when it was flipped.
pub fn switch_row(ui: &mut Ui, t: &Theme, label: &str, about: &str, on: &mut bool) -> bool {
    row(ui, t, label, about, |ui| switch(ui, t, on))
}

/// Pick one of a few options, shown side by side. Returns `true` on change.
pub fn segmented<T: Copy + PartialEq>(ui: &mut Ui, t: &Theme, value: &mut T, options: &[(T, &str)]) -> bool {
    let mut changed = false;
    // `ui.horizontal` follows the parent's direction: keep the visual order
    // left-to-right even inside a right-to-left row.
    let reversed = ui.layout().prefer_right_to_left();
    egui::Frame::new().stroke(Stroke::new(1.0, t.border.0)).corner_radius(5).inner_margin(2).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let mut add = |ui: &mut Ui, (option, label): &(T, &str)| {
                let selected = *value == *option;
                let text = RichText::new(*label).color(if selected { t.text.0 } else { t.text_dim.0 });
                let fill = if selected { t.surface_active.0 } else { Color32::TRANSPARENT };
                let button = egui::Button::new(text).fill(fill).stroke(Stroke::NONE).corner_radius(3);
                if ui.add(button).clicked() && !selected {
                    *value = *option;
                    changed = true;
                }
            };
            if reversed {
                options.iter().rev().for_each(|o| add(ui, o));
            } else {
                options.iter().for_each(|o| add(ui, o));
            }
        });
    });
    changed
}

/// A slider whose value is only written back when the user lets go (or
/// changes it with the keyboard). Use it for settings that are expensive or
/// disorienting to apply continuously: UI scale would move the slider out
/// from under the pointer mid-drag. Returns `true` when `value` changed.
pub fn deferred_slider(
    ui: &mut Ui,
    t: &Theme,
    id: egui::Id,
    value: &mut f32,
    range: RangeInclusive<f32>,
    step: f32,
    format: impl Fn(f32) -> String,
) -> bool {
    let mut shown = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(*value);
    // Right-to-left row: the slider sits at the far right, its readout left of it.
    let slider = egui::Slider::new(&mut shown, range).step_by(f64::from(step)).show_value(false).trailing_fill(true);
    let response = crate::theme::slider(ui, slider);
    ui.label(RichText::new(format(shown)).color(t.text_dim.0));

    let released = response.drag_stopped() || (response.changed() && !response.dragged());
    if response.dragged() && !released {
        ui.data_mut(|d| d.insert_temp(id, shown));
        return false;
    }
    ui.data_mut(|d| d.remove::<f32>(id));
    if released && shown != *value {
        *value = shown;
        return true;
    }
    false
}

/// A color swatch that opens a picker, with an editable `#rrggbb` field.
/// Returns `true` when the color changed.
pub fn color_edit(ui: &mut Ui, id: egui::Id, color: &mut Hex) -> bool {
    let mut changed = false;
    let mut picked = color.0;
    // The picker round-trips through HSV; only trust it when it reports a change.
    let response = egui::color_picker::color_edit_button_srgba(ui, &mut picked, egui::color_picker::Alpha::Opaque);
    if response.changed() && picked != color.0 {
        color.0 = picked;
        changed = true;
    }

    // While the field has focus it shows what is being typed (possibly not a
    // color yet); otherwise it always shows the current color.
    let mut text = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| color.to_hex());
    let field = egui::TextEdit::singleline(&mut text)
        .id(id)
        .font(egui::TextStyle::Monospace)
        .desired_width(70.0)
        .char_limit(9);
    let response = ui.add(field);
    if response.changed() {
        if let Some(parsed) = Hex::parse(&text).filter(|h| h.0.is_opaque()) {
            if parsed != *color {
                *color = parsed;
                changed = true;
            }
        }
    }
    if response.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, text));
    } else {
        ui.data_mut(|d| d.remove::<String>(id));
    }
    changed
}

/// Button with error-colored text for destructive actions.
pub fn danger_button(ui: &mut Ui, t: &Theme, text: &str) -> Response {
    ui.add(egui::Button::new(RichText::new(text).color(t.error.0)))
}

/// A file name for display: the last path component, shortened if very long.
pub fn file_label(path: &std::path::Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
    crate::util::ellipsize_middle(&name, 36)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn file_labels() {
        assert_eq!(file_label(Path::new("/usr/share/fonts/JetBrainsMono.ttf")), "JetBrainsMono.ttf");
        assert_eq!(file_label(Path::new("relative.png")), "relative.png");
        assert_eq!(file_label(Path::new("/")), "/");
        assert_eq!(file_label(Path::new("")), "");
        let long = format!("/tmp/{}.png", "ü".repeat(80));
        let label = file_label(Path::new(&long));
        assert_eq!(label.chars().count(), 36);
        assert!(label.ends_with(".png") && label.contains('…'));
    }
}

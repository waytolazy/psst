//! Window title bar integration. On macOS the native title bar is transparent
//! and the content runs underneath it. The round native traffic lights are
//! hidden and Psst draws its own rounded-square window controls (close,
//! minimize, full screen) at the start of the tab bar.

/// Height of the top tab bar, in points.
#[cfg(target_os = "macos")]
pub const BAR_HEIGHT: f32 = 40.0;
#[cfg(not(target_os = "macos"))]
pub const BAR_HEIGHT: f32 = 36.0;

/// Side of one window control, in points.
#[cfg(target_os = "macos")]
const CONTROL: f32 = 12.0;
/// Gap between window controls, in points.
#[cfg(target_os = "macos")]
const CONTROL_GAP: f32 = 8.0;

/// Hide the native traffic lights (Psst draws its own, see [`window_controls`]).
/// AppKit re-shows them on some layout changes (full screen, focus), so call
/// this every frame. It only touches the views when they are visible.
#[cfg(target_os = "macos")]
pub fn hide_traffic_lights(window: &dyn raw_window_handle::HasWindowHandle) {
    use objc2_app_kit::{NSView, NSWindowButton};
    use raw_window_handle::RawWindowHandle;

    let Ok(handle) = window.window_handle() else { return };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return };
    // SAFETY: winit's AppKit handle points at a live NSView for as long as the
    // window exists, and eframe calls the UI on the main thread.
    let view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
    let Some(ns_window) = view.window() else { return };
    for b in [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton] {
        if let Some(button) = ns_window.standardWindowButton(b) {
            if !button.isHidden() {
                button.setHidden(true);
            }
        }
    }
}

/// No-op off macOS: the OS draws its own title bar.
#[cfg(not(target_os = "macos"))]
pub fn hide_traffic_lights(_window: &dyn raw_window_handle::HasWindowHandle) {}

/// Close, minimize and full-screen controls as rounded squares. Gray at rest,
/// colored with a glyph while the pointer is over the group (like macOS).
#[cfg(target_os = "macos")]
pub fn window_controls(ui: &mut egui::Ui, t: &crate::theme::Theme) {
    use egui::{Sense, Vec2, ViewportCommand};
    use egui_phosphor::regular as icon;

    let width = CONTROL * 3.0 + CONTROL_GAP * 2.0;
    ui.add_space(6.0);
    let (group, _) = ui.allocate_exact_size(Vec2::new(width, BAR_HEIGHT), Sense::hover());
    let hot = ui.rect_contains_pointer(group.expand(4.0));
    let focused = ui.input(|i| i.viewport().focused.unwrap_or(true));
    let fullscreen = ui.input(|i| i.viewport().fullscreen.unwrap_or(false));
    let controls = [
        (t.error.0, icon::X, "Close", ViewportCommand::Close),
        (t.warning.0, icon::MINUS, "Minimize", ViewportCommand::Minimized(true)),
        (
            t.success.0,
            if fullscreen { icon::ARROWS_IN_SIMPLE } else { icon::ARROWS_OUT_SIMPLE },
            if fullscreen { "Exit full screen" } else { "Full screen" },
            ViewportCommand::Fullscreen(!fullscreen),
        ),
    ];
    for (i, (color, glyph, tip, cmd)) in controls.into_iter().enumerate() {
        let center = egui::pos2(group.left() + CONTROL / 2.0 + i as f32 * (CONTROL + CONTROL_GAP), group.center().y);
        let rect = egui::Rect::from_center_size(center, Vec2::splat(CONTROL));
        let resp = ui.interact(rect.expand(3.0), ui.scope_id().with(("window-control", i)), Sense::click()).on_hover_text(tip);
        let fill = match (hot, focused) {
            (true, _) => color,
            (false, true) => t.text_faint.0,
            (false, false) => t.border.0,
        };
        let fill = if resp.is_pointer_button_down_on() { fill.gamma_multiply(0.7) } else { fill };
        ui.painter().rect_filled(rect, 3.5, fill);
        if hot {
            ui.painter().text(center, egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(9.0), t.bg.0);
        }
        if resp.clicked() {
            ui.ctx().send_viewport_cmd(cmd);
        }
    }
    ui.add_space(14.0);
}

//! Window title bar integration. On macOS the native title bar is transparent
//! and the content runs underneath it, so the traffic lights (close, minimize,
//! zoom) sit inside Psst's tab bar. This module places them, vertically
//! centered in the bar.

/// Height of the top tab bar, in points.
#[cfg(target_os = "macos")]
pub const BAR_HEIGHT: f32 = 40.0;
#[cfg(not(target_os = "macos"))]
pub const BAR_HEIGHT: f32 = 36.0;

/// Horizontal space the tab bar leaves free for the traffic lights, in native
/// (unzoomed) points.
#[cfg(target_os = "macos")]
pub const LEADING_INSET: f32 = 76.0;
#[cfg(not(target_os = "macos"))]
pub const LEADING_INSET: f32 = 0.0;

/// The traffic lights ignore egui's zoom (the UI scale setting), so the gap
/// left for them must grow as the zoom shrinks. Returns egui points.
pub fn leading_inset(zoom: f32) -> f32 {
    LEADING_INSET / zoom.max(0.1)
}

/// Left edge of the close button, in points.
#[cfg(target_os = "macos")]
const BUTTON_X: f64 = 16.0;

/// Center the traffic lights vertically in a bar `bar_height` native
/// (unzoomed) points tall.
/// AppKit re-lays out the buttons on resize, fullscreen and focus changes, so
/// call this every frame. It only touches the views when they moved.
#[cfg(target_os = "macos")]
pub fn place_traffic_lights(window: &dyn raw_window_handle::HasWindowHandle, bar_height: f32) {
    use objc2_app_kit::{NSView, NSWindowButton};
    use raw_window_handle::RawWindowHandle;

    let Ok(handle) = window.window_handle() else { return };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return };
    // SAFETY: winit's AppKit handle points at a live NSView for as long as the
    // window exists, and eframe calls the UI on the main thread.
    let view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
    let Some(ns_window) = view.window() else { return };
    let buttons = [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton]
        .map(|b| ns_window.standardWindowButton(b));
    let [Some(close), Some(mini), Some(zoom)] = buttons else { return };
    // Button → NSTitlebarView → NSTitlebarContainerView.
    // SAFETY: plain view-hierarchy getters, called on the main thread.
    let Some(container) = (unsafe { close.superview().and_then(|v| v.superview()) }) else { return };

    let bar = f64::from(bar_height);
    let button = close.frame();
    let mut frame = container.frame();
    let window_height = ns_window.frame().size.height;
    if (frame.size.height - bar).abs() > 0.5 || (frame.origin.y - (window_height - bar)).abs() > 0.5 {
        frame.size.height = bar;
        frame.origin.y = window_height - bar;
        container.setFrame(frame);
    }
    // The title bar view is not flipped: y counts up from the bottom.
    let y = ((bar - button.size.height) / 2.0).round();
    let spacing = 20.0;
    for (i, b) in [close, mini, zoom].iter().enumerate() {
        let origin = objc2_foundation::NSPoint::new(BUTTON_X + spacing * i as f64, y);
        let cur = b.frame().origin;
        if (cur.x - origin.x).abs() > 0.5 || (cur.y - origin.y).abs() > 0.5 {
            b.setFrameOrigin(origin);
        }
    }
}

/// No-op off macOS: the OS draws its own title bar.
#[cfg(not(target_os = "macos"))]
pub fn place_traffic_lights(_window: &dyn raw_window_handle::HasWindowHandle, _bar_height: f32) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inset_keeps_native_width_at_any_zoom() {
        for zoom in [0.75, 1.0, 1.5, 2.0] {
            assert!((leading_inset(zoom) * zoom - LEADING_INSET).abs() < 1e-3);
        }
    }
}

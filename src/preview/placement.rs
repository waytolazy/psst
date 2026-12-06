//! Where the native webview goes. A native child view always draws above
//! egui, so it has to be positioned in physical pixels, hidden while its tab is
//! hidden, and moved out of the way of egui overlays (menus, dialogs, toasts)
//! that would otherwise end up underneath it.

use egui::{Pos2, Rect};

/// Bounds in physical pixels, relative to the window's top-left corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Convert a rect in egui points to physical pixels. Edges are rounded
/// individually so neighbouring rects never overlap or leave gaps. `None` when
/// the rect is empty or not finite.
pub fn pixel_rect(rect: Rect, pixels_per_point: f32) -> Option<PixelRect> {
    if !(rect.is_finite() && pixels_per_point.is_finite() && pixels_per_point > 0.0) {
        return None;
    }
    // `as` saturates, so absurd coordinates cannot overflow.
    let px = |v: f32| (v * pixels_per_point).round() as i32;
    let (left, top, right, bottom) = (px(rect.left()), px(rect.top()), px(rect.right()), px(rect.bottom()));
    let width = u32::try_from(right.saturating_sub(left)).ok().filter(|w| *w > 0)?;
    let height = u32::try_from(bottom.saturating_sub(top)).ok().filter(|h| *h > 0)?;
    Some(PixelRect { x: left, y: top, width, height })
}

/// The webview is hidden rather than squeezed below this size (in points).
const MIN_VISIBLE: egui::Vec2 = egui::vec2(160.0, 100.0);
/// The webview is hidden when overlays leave less than this share of its area.
const MIN_VISIBLE_SHARE: f32 = 0.5;

/// The part of `view` to give to the webview when `overlays` are on screen:
/// each overlapping overlay cuts the view down to the largest strip beside it.
/// `None` when too little would remain (a dialog covers the pane), in which
/// case the webview should be hidden.
pub fn unobstructed(view: Rect, overlays: &[Rect]) -> Option<Rect> {
    if !view.is_positive() {
        return None;
    }
    let mut overlays: Vec<Rect> = overlays.iter().copied().filter(|o| o.is_positive() && o.intersects(view)).collect();
    // Deterministic regardless of the order egui reports layers in.
    overlays.sort_by(|a, b| {
        let key = |r: &Rect| [r.min.x, r.min.y, r.max.x, r.max.y];
        key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut free = view;
    for o in overlays {
        if !o.intersects(free) || !free.is_positive() {
            continue;
        }
        let strips = [
            Rect::from_min_max(free.min, Pos2::new(o.left().min(free.right()), free.bottom())),
            Rect::from_min_max(Pos2::new(o.right().max(free.left()), free.top()), free.max),
            Rect::from_min_max(free.min, Pos2::new(free.right(), o.top().min(free.bottom()))),
            Rect::from_min_max(Pos2::new(free.left(), o.bottom().max(free.top())), free.max),
        ];
        free = strips
            .into_iter()
            .filter(|s| s.is_positive())
            .max_by(|a, b| a.area().partial_cmp(&b.area()).unwrap_or(std::cmp::Ordering::Equal))?;
    }
    let big_enough = free.width() >= MIN_VISIBLE.x.min(view.width())
        && free.height() >= MIN_VISIBLE.y.min(view.height())
        && free.area() >= view.area() * MIN_VISIBLE_SHARE;
    big_enough.then_some(free)
}

/// Rects of the egui overlays (windows, modals, menus, toasts) on screen.
/// Tooltips are left out: they are small and transient, and hiding the page
/// for them would make it flicker.
pub fn overlay_rects(ctx: &egui::Context) -> Vec<Rect> {
    ctx.memory(|m| {
        m.areas()
            .visible_layer_ids()
            .into_iter()
            .filter(|layer| matches!(layer.order, egui::Order::Middle | egui::Order::Foreground))
            .filter_map(|layer| m.area_rect(layer.id))
            .filter(|r| r.is_positive())
            .collect()
    })
}

/// The two operations placement needs from a native view.
pub trait Surface {
    fn set_bounds(&self, bounds: PixelRect);
    fn set_visible(&self, visible: bool);
}

/// Remembers what the native view was last told, so the (comparatively
/// expensive) native calls only happen when something changes.
#[derive(Debug)]
pub struct Placement {
    visible: bool,
    bounds: PixelRect,
}

impl Placement {
    /// State of a view that was just created with these values.
    pub fn new(visible: bool, bounds: PixelRect) -> Self {
        Self { visible, bounds }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Show the view at `bounds`. It is moved before it is revealed so it
    /// never flashes at its old position.
    pub fn show(&mut self, surface: &impl Surface, bounds: PixelRect) {
        if self.bounds != bounds {
            surface.set_bounds(bounds);
            self.bounds = bounds;
        }
        if !self.visible {
            surface.set_visible(true);
            self.visible = true;
        }
    }

    pub fn hide(&mut self, surface: &impl Surface) {
        if self.visible {
            surface.set_visible(false);
            self.visible = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};
    use std::cell::RefCell;

    fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(pos2(x, y), vec2(w, h))
    }

    #[test]
    fn pixel_rect_scales_and_rounds_edges() {
        assert_eq!(pixel_rect(r(10.0, 20.0, 300.0, 200.0), 1.0), Some(PixelRect { x: 10, y: 20, width: 300, height: 200 }));
        assert_eq!(pixel_rect(r(10.0, 20.0, 300.0, 200.0), 2.0), Some(PixelRect { x: 20, y: 40, width: 600, height: 400 }));
        // 1.5x: edges round individually (10.5→16, 110.5→166).
        assert_eq!(pixel_rect(r(10.5, 0.5, 100.0, 51.0), 1.5), Some(PixelRect { x: 16, y: 1, width: 150, height: 76 }));
    }

    #[test]
    fn adjacent_rects_share_an_edge_in_pixels() {
        for ppp in [1.0, 1.25, 1.5, 1.75, 2.0, 2.625] {
            let a = pixel_rect(r(0.0, 0.0, 333.3, 100.0), ppp).unwrap();
            let b = pixel_rect(Rect::from_min_max(pos2(333.3, 0.0), pos2(700.1, 100.0)), ppp).unwrap();
            assert_eq!(a.x + a.width as i32, b.x, "ppp {ppp}");
        }
    }

    #[test]
    fn pixel_rect_rejects_degenerate_input() {
        assert_eq!(pixel_rect(r(0.0, 0.0, 0.0, 100.0), 1.0), None);
        assert_eq!(pixel_rect(r(0.0, 0.0, 100.0, 0.2), 1.0), None);
        assert_eq!(pixel_rect(r(0.0, 0.0, -50.0, 100.0), 1.0), None);
        assert_eq!(pixel_rect(Rect::NOTHING, 1.0), None);
        assert_eq!(pixel_rect(Rect::EVERYTHING, 1.0), None);
        assert_eq!(pixel_rect(Rect::NAN, 1.0), None);
        assert_eq!(pixel_rect(r(0.0, 0.0, 100.0, 100.0), 0.0), None);
        assert_eq!(pixel_rect(r(0.0, 0.0, 100.0, 100.0), f32::NAN), None);
        // Huge but finite coordinates saturate instead of overflowing.
        assert!(pixel_rect(r(-1e30, -1e30, 2e30, 2e30), 3.0).is_some());
    }

    #[test]
    fn nothing_in_the_way_keeps_the_whole_view() {
        let view = r(100.0, 50.0, 800.0, 600.0);
        assert_eq!(unobstructed(view, &[]), Some(view));
        assert_eq!(unobstructed(view, &[r(0.0, 0.0, 90.0, 40.0)]), Some(view), "outside");
        assert_eq!(unobstructed(view, &[r(0.0, 0.0, 100.0, 50.0)]), Some(view), "only touching the corner");
        assert_eq!(unobstructed(view, &[Rect::NOTHING, r(5.0, 5.0, 0.0, 0.0)]), Some(view));
    }

    #[test]
    fn a_toast_in_the_corner_trims_one_edge() {
        let view = r(0.0, 0.0, 1000.0, 700.0);
        let toast = r(620.0, 630.0, 380.0, 40.0);
        assert_eq!(unobstructed(view, &[toast]), Some(r(0.0, 0.0, 1000.0, 630.0)));
        // A menu hanging from the tab bar into the top-right corner: the strip
        // below it is larger than the strip beside it.
        let menu = r(800.0, -10.0, 190.0, 120.0);
        assert_eq!(unobstructed(view, &[menu]), Some(r(0.0, 110.0, 1000.0, 590.0)));
        // A tall, narrow one leaves more room beside it.
        let tall = r(900.0, -10.0, 110.0, 400.0);
        assert_eq!(unobstructed(view, &[tall]), Some(r(0.0, 0.0, 900.0, 700.0)));
        // Both at once.
        assert_eq!(unobstructed(view, &[menu, toast]), Some(r(0.0, 110.0, 1000.0, 520.0)));
    }

    #[test]
    fn result_does_not_depend_on_overlay_order() {
        let view = r(0.0, 0.0, 1000.0, 700.0);
        let a = r(800.0, -10.0, 190.0, 120.0);
        let b = r(620.0, 630.0, 380.0, 40.0);
        let c = r(-5.0, 300.0, 60.0, 30.0);
        let expected = unobstructed(view, &[a, b, c]);
        assert!(expected.is_some());
        for perm in [[a, c, b], [b, a, c], [b, c, a], [c, a, b], [c, b, a]] {
            assert_eq!(unobstructed(view, &perm), expected);
        }
    }

    #[test]
    fn dialogs_hide_the_view() {
        let view = r(0.0, 0.0, 1000.0, 700.0);
        // A modal backdrop covers everything.
        assert_eq!(unobstructed(view, &[r(-50.0, -50.0, 2000.0, 2000.0)]), None);
        assert_eq!(unobstructed(view, &[view]), None);
        // A centered settings window leaves only thin strips.
        assert_eq!(unobstructed(view, &[r(120.0, 70.0, 760.0, 560.0)]), None);
        // An overlay through the middle leaves less than half.
        assert_eq!(unobstructed(view, &[r(450.0, -10.0, 200.0, 800.0)]), None);
    }

    #[test]
    fn tiny_or_empty_views() {
        assert_eq!(unobstructed(Rect::NOTHING, &[]), None);
        assert_eq!(unobstructed(r(0.0, 0.0, 0.0, 100.0), &[]), None);
        // A view smaller than the minimum is still shown when nothing covers it…
        let small = r(0.0, 0.0, 120.0, 60.0);
        assert_eq!(unobstructed(small, &[]), Some(small));
        // …but any real bite out of it hides it.
        assert_eq!(unobstructed(small, &[r(0.0, 0.0, 120.0, 40.0)]), None);
    }

    #[derive(Default)]
    struct Recorder(RefCell<Vec<String>>);

    impl Surface for Recorder {
        fn set_bounds(&self, b: PixelRect) {
            self.0.borrow_mut().push(format!("bounds {} {} {}x{}", b.x, b.y, b.width, b.height));
        }
        fn set_visible(&self, visible: bool) {
            self.0.borrow_mut().push(format!("visible {visible}"));
        }
    }

    impl Recorder {
        fn take(&self) -> Vec<String> {
            std::mem::take(&mut self.0.borrow_mut())
        }
    }

    #[test]
    fn placement_only_calls_the_view_on_change() {
        let a = PixelRect { x: 0, y: 34, width: 800, height: 600 };
        let b = PixelRect { x: 0, y: 34, width: 640, height: 600 };
        let view = Recorder::default();
        let mut p = Placement::new(true, a);
        assert!(p.is_visible());

        p.show(&view, a);
        assert!(view.take().is_empty(), "already there");

        p.show(&view, b);
        assert_eq!(view.take(), ["bounds 0 34 640x600"]);

        p.hide(&view);
        p.hide(&view);
        assert_eq!(view.take(), ["visible false"]);
        assert!(!p.is_visible());

        // Moved while hidden: reposition first, then reveal.
        p.show(&view, a);
        assert_eq!(view.take(), ["bounds 0 34 800x600", "visible true"]);

        p.hide(&view);
        p.show(&view, a);
        assert_eq!(view.take(), ["visible false", "visible true"]);
    }

    #[test]
    fn overlays_are_found_in_egui_memory() {
        let ctx = egui::Context::default();
        let input = || egui::RawInput { screen_rect: Some(r(0.0, 0.0, 800.0, 600.0)), ..Default::default() };
        let mut seen = Vec::new();
        for _ in 0..3 {
            let output = ctx.run_ui(input(), |ui| {
                seen = overlay_rects(ui.ctx());
                egui::Area::new(egui::Id::unique("test-overlay"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(pos2(100.0, 100.0))
                    .show(ui.ctx(), |ui| {
                        ui.allocate_space(vec2(200.0, 80.0));
                    });
                egui::Area::new(egui::Id::unique("test-tooltip"))
                    .order(egui::Order::Tooltip)
                    .fixed_pos(pos2(400.0, 400.0))
                    .show(ui.ctx(), |ui| {
                        ui.allocate_space(vec2(50.0, 20.0));
                    });
            });
            output.drop_without_applying_deltas();
        }
        assert_eq!(seen.len(), 1, "the foreground area but not the tooltip: {seen:?}");
        assert!(seen[0].contains(pos2(150.0, 130.0)));
        assert!(!seen[0].contains(pos2(410.0, 410.0)));

        // Once the overlay is gone it stops being reported (after one frame).
        for _ in 0..2 {
            ctx.run_ui(input(), |ui| seen = overlay_rects(ui.ctx())).drop_without_applying_deltas();
        }
        assert!(seen.is_empty());
    }
}

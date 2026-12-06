//! Lifecycle of the embedded webview inside a preview pane: lazy creation,
//! per-frame placement, focus hand-back and event translation.

use super::nav::{LoadTracker, PageMessage};
use super::native::{Event, NativeView};
use super::placement::{overlay_rects, pixel_rect, unobstructed, Placement};
use super::probe::Reach;
use crate::bus::Ctx;
use std::time::Duration;

/// What the pane has to draw in the content area this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// The webview is on screen (possibly trimmed around an overlay).
    Page,
    /// An egui overlay covers the pane; the webview is hidden meanwhile.
    Covered,
    /// There is no webview: not creatable here, or creation failed.
    Unavailable,
}

/// What the webview reported since the last frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    /// The webview itself says this URL is being shown.
    Navigated(String),
    /// The page claims an in-page (history API) navigation. Untrusted.
    SoftNavigated(String),
    /// The page asked to open this URL in a new window.
    NewWindow(String),
    /// The user clicked into the page.
    Clicked,
}

struct Live {
    view: NativeView,
    placement: Placement,
}

impl Live {
    fn hide(&mut self) {
        if self.placement.is_visible() {
            self.view.release_focus();
        }
        self.placement.hide(&self.view);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        // Don't leave the keyboard focus on a view that is going away.
        self.view.release_focus();
    }
}

enum State {
    /// Not created yet (created on the first frame the pane is drawn).
    Pending,
    Live(Box<Live>),
    Failed(String),
}

pub struct Embedded {
    state: State,
    tracker: LoadTracker,
}

impl Embedded {
    pub fn new() -> Self {
        Self { state: State::Pending, tracker: LoadTracker::new() }
    }

    /// Why there is no webview, if creating it failed.
    pub fn error(&self) -> Option<&str> {
        match &self.state {
            State::Failed(e) => Some(e),
            _ => None,
        }
    }

    pub fn loading(&self) -> bool {
        matches!(self.state, State::Live(_)) && self.tracker.loading()
    }

    /// Place the webview over `rect` (creating it on first use), or hide it
    /// when egui overlays are in the way.
    pub fn show(&mut self, ui: &egui::Ui, ctx: &Ctx, rect: egui::Rect, url: &str) -> Shown {
        let egui_ctx = ui.ctx();
        let overlays = overlay_rects(egui_ctx);
        let free = unobstructed(rect, &overlays);
        let bounds = free.and_then(|r| pixel_rect(r, egui_ctx.pixels_per_point()));
        if overlays.iter().any(|o| o.intersects(rect)) {
            // Overlays come and go without telling us; look again soon (right
            // away while the user is doing something).
            if ui.input(|i| i.events.is_empty()) {
                egui_ctx.request_repaint_after(Duration::from_millis(250));
            } else {
                egui_ctx.request_repaint();
            }
        }

        if matches!(self.state, State::Pending) {
            let Some(window) = ctx.window else { return Shown::Unavailable };
            let Some(bounds) = bounds else { return Shown::Covered };
            self.tracker = LoadTracker::new();
            self.state = match NativeView::create(window, url, bounds, ctx.theme.bg.0, egui_ctx) {
                Ok(view) => State::Live(Box::new(Live { view, placement: Placement::new(true, bounds) })),
                Err(e) => {
                    log::error!("preview: cannot create the webview: {e}");
                    State::Failed(e)
                }
            };
        }

        match &mut self.state {
            State::Live(live) => {
                // egui only sees presses outside the webview: the user clicked
                // back into the app, so the keyboard belongs to the app again.
                if ui.input(|i| i.pointer.any_pressed()) {
                    live.view.release_focus();
                }
                match bounds {
                    Some(bounds) => {
                        live.placement.show(&live.view, bounds);
                        Shown::Page
                    }
                    None => {
                        live.hide();
                        Shown::Covered
                    }
                }
            }
            State::Pending | State::Failed(_) => Shown::Unavailable,
        }
    }

    /// The pane's tab is not being drawn.
    pub fn hide(&mut self) {
        if let State::Live(live) = &mut self.state {
            live.hide();
        }
    }

    /// Destroy the webview.
    pub fn close(&mut self) {
        self.state = State::Pending;
    }

    /// Collect what the webview reported since the last call.
    pub fn poll(&mut self) -> Vec<Signal> {
        let State::Live(live) = &self.state else { return Vec::new() };
        let mut out = Vec::new();
        for event in live.view.drain_events() {
            out.push(match event {
                Event::PageStarted(url) => {
                    self.tracker.page_started();
                    Signal::Navigated(url)
                }
                Event::PageFinished(url) => {
                    self.tracker.page_finished();
                    Signal::Navigated(url)
                }
                Event::Page(PageMessage::Url(url)) => Signal::SoftNavigated(url),
                Event::Page(PageMessage::Focused) => Signal::Clicked,
                Event::NewWindow(url) => Signal::NewWindow(url),
            });
        }
        out
    }

    /// Load `url`. After a failed creation this tries to create the webview again.
    pub fn navigate(&mut self, url: &str) {
        match &self.state {
            State::Live(live) => {
                self.tracker.navigation_requested();
                live.view.load(url);
            }
            State::Failed(_) => self.state = State::Pending,
            State::Pending => {}
        }
    }

    /// Reload the page; `url` is loaded afresh when nothing was ever shown
    /// (a failed first load leaves the webview with nothing to reload).
    pub fn reload(&mut self, url: &str) {
        match &self.state {
            State::Live(live) => {
                self.tracker.navigation_requested();
                if self.tracker.committed() {
                    live.view.reload();
                } else {
                    live.view.load(url);
                }
            }
            State::Failed(_) => self.state = State::Pending,
            State::Pending => {}
        }
    }

    pub fn back(&self) {
        if let State::Live(live) = &self.state {
            live.view.back();
        }
    }

    pub fn forward(&self) {
        if let State::Live(live) = &self.state {
            live.view.forward();
        }
    }

    pub fn toggle_devtools(&self) {
        if let State::Live(live) = &self.state {
            live.view.toggle_devtools();
        }
    }

    /// Feed a finished reachability check; reloads when the server just came
    /// up after a load that must have failed.
    pub fn on_probe(&mut self, reach: Reach, url: &str) {
        if matches!(self.state, State::Live(_)) && self.tracker.probe_result(reach) {
            self.reload(url);
        }
    }
}

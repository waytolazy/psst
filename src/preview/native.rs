//! The native child webview (wry): WKWebView on macOS, WebView2 on Windows.
//!
//! Everything wry-specific lives here. Callbacks run on the UI thread (the
//! new-window callback on a helper thread on Windows) and only forward
//! [`Event`]s through a channel; the pane reads them on its next frame.

use super::nav::{parse_page_message, PageMessage, PAGE_SCRIPT};
use super::placement::{PixelRect, Surface};
use crossbeam_channel::{unbounded, Receiver, Sender};
use raw_window_handle::{HandleError, HasWindowHandle, WindowHandle};
use std::path::PathBuf;
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::{NewWindowResponse, PageLoadEvent, WebContext, WebView, WebViewBuilder};

/// Something that happened inside the webview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A page started rendering at this URL (reported by the webview itself).
    PageStarted(String),
    /// The page at this URL finished loading.
    PageFinished(String),
    /// A message from the script injected into the page (untrusted).
    Page(PageMessage),
    /// The page asked for a new window (`window.open`, `target=_blank`).
    NewWindow(String),
}

/// Forwards events to the pane and wakes the UI up to process them.
#[derive(Clone)]
struct Notifier {
    events: Sender<Event>,
    egui_ctx: egui::Context,
}

impl Notifier {
    fn send(&self, event: Event) {
        if self.events.send(event).is_ok() {
            self.egui_ctx.request_repaint();
        }
    }
}

/// `build_as_child` needs a sized `HasWindowHandle`; the app hands out a trait object.
struct Parent<'a>(&'a dyn HasWindowHandle);

impl HasWindowHandle for Parent<'_> {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        self.0.window_handle()
    }
}

/// Physical pixels are exact on both platforms: WebView2 uses them as is and
/// WKWebView converts with the window's backing scale. (Logical units would
/// be wrong whenever egui's zoom factor is not 1.)
fn to_wry_rect(b: PixelRect) -> wry::Rect {
    wry::Rect {
        position: PhysicalPosition::new(b.x, b.y).into(),
        size: PhysicalSize::new(b.width, b.height).into(),
    }
}

/// Where the webview keeps cookies, storage and caches. WebView2 defaults to
/// a folder next to the executable, which is read-only for installed apps.
fn data_dir() -> PathBuf {
    let config = crate::settings::config_dir;
    if std::env::var_os("BENCHLAB_CONFIG_DIR").is_some() {
        return config().join("webview");
    }
    dirs::data_local_dir()
        .map(|d| d.join(crate::settings::APP_DIR).join("webview"))
        .unwrap_or_else(|| config().join("webview"))
}

fn warn_on_err(what: &str, result: wry::Result<()>) {
    if let Err(e) = result {
        log::warn!("preview: {what} failed: {e}");
    }
}

/// A live webview embedded in the app window.
pub struct NativeView {
    // Field order matters: the webview must be dropped before its context.
    webview: WebView,
    _context: WebContext,
    events: Receiver<Event>,
}

impl NativeView {
    /// Create the webview as a child of `parent`, visible at `bounds`, and
    /// start loading `url`. Must be called on the UI thread. On Windows this
    /// pumps the message loop until WebView2 is ready and fails when the
    /// WebView2 runtime is not installed.
    pub fn create(
        parent: &dyn HasWindowHandle,
        url: &str,
        bounds: PixelRect,
        background: egui::Color32,
        egui_ctx: &egui::Context,
    ) -> Result<Self, String> {
        let (tx, events) = unbounded();
        let notifier = Notifier { events: tx, egui_ctx: egui_ctx.clone() };
        // WKWebView refuses to be created with an unparsable URL.
        let url = if url::Url::parse(url).is_ok() { url } else { "about:blank" };
        let [r, g, b, _] = background.to_srgba_unmultiplied();

        let mut context = WebContext::new(Some(data_dir()));
        let parent = Parent(parent);
        let on_message = notifier.clone();
        let on_load = notifier.clone();
        let on_new_window = notifier;
        let webview = WebViewBuilder::new_with_web_context(&mut context)
            .with_url(url)
            .with_bounds(to_wry_rect(bounds))
            .with_visible(true)
            // Opening a preview must not steal the keyboard from the terminal.
            .with_focused(false)
            .with_devtools(true)
            .with_background_color((r, g, b, 255))
            .with_back_forward_navigation_gestures(true)
            .with_initialization_script_for_main_only(PAGE_SCRIPT, true)
            .with_ipc_handler(move |request| {
                if let Some(message) = parse_page_message(request.body()) {
                    on_message.send(Event::Page(message));
                }
            })
            .with_on_page_load_handler(move |event, url| {
                on_load.send(match event {
                    PageLoadEvent::Started => Event::PageStarted(url),
                    PageLoadEvent::Finished => Event::PageFinished(url),
                });
            })
            .with_new_window_req_handler(move |url, _features| {
                on_new_window.send(Event::NewWindow(url));
                NewWindowResponse::Deny
            })
            .build_as_child(&parent)
            .map_err(|e| e.to_string())?;
        Ok(Self { webview, _context: context, events })
    }

    /// Events since the last call, oldest first.
    pub fn drain_events(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }

    pub fn load(&self, url: &str) {
        warn_on_err("navigation", self.webview.load_url(url));
    }

    pub fn reload(&self) {
        warn_on_err("reload", self.webview.reload());
    }

    pub fn back(&self) {
        warn_on_err("back", self.webview.evaluate_script("history.back()"));
    }

    pub fn forward(&self) {
        warn_on_err("forward", self.webview.evaluate_script("history.forward()"));
    }

    /// Open the web inspector, or close it if it is open. WebView2 cannot
    /// report or close its (separate) DevTools window, so there this always opens.
    pub fn toggle_devtools(&self) {
        if self.webview.is_devtools_open() {
            self.webview.close_devtools();
        } else {
            self.webview.open_devtools();
        }
    }

    /// Give keyboard focus back to the app window. A focused child webview
    /// otherwise keeps swallowing key presses (app shortcuts, typing in the
    /// terminal) after the user clicks elsewhere in the app.
    pub fn release_focus(&self) {
        warn_on_err("returning focus", self.webview.focus_parent());
    }
}

impl Surface for NativeView {
    fn set_bounds(&self, bounds: PixelRect) {
        warn_on_err("resize", self.webview.set_bounds(to_wry_rect(bounds)));
    }

    fn set_visible(&self, visible: bool) {
        warn_on_err("show/hide", self.webview.set_visible(visible));
    }
}

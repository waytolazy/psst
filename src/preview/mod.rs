//! Web preview pane.
//!
//! On macOS and Windows the page is shown in a native child webview (wry:
//! WKWebView / WebView2) placed over the pane's content area. On other
//! platforms, or when the webview cannot be created, the pane shows a card
//! with the URL, whether the server is reachable, and a button to open the
//! system browser.
//!
//! A native webview always draws above egui, so the toolbar lives outside the
//! webview's rect, its tooltips open upwards, and the webview is moved out of
//! the way of (or hidden behind) egui overlays; see [`placement`].

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod embedded;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod native;
#[cfg(any(target_os = "macos", target_os = "windows", test))]
mod nav;
#[cfg(any(target_os = "macos", target_os = "windows", test))]
mod placement;
mod probe;
mod urls;

pub use urls::normalize_url;

use crate::bus::{AppCommand, Ctx, PaneState, PaneView};
use crate::theme::Theme;
use egui::{vec2, Align, Key, Layout, Modifiers, Rect, RichText, Sense, Stroke, UiBuilder};
use egui_phosphor::regular as icon;
use probe::{Probe, Reach};

const TOOLBAR_HEIGHT: f32 = 34.0;

/// Something the user asked for through the toolbar, the keyboard or the card.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Back,
    Forward,
    Reload,
    /// Load what was typed into the URL field.
    Navigate(String),
    OpenExternal,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    DevTools,
}

/// A pane previewing a (usually local) web page.
pub struct PreviewPane {
    /// The page being previewed; follows navigations inside the webview.
    url: String,
    /// Text of the URL field. Differs from `url` only while it is being edited.
    input: String,
    /// The text last submitted in the URL field was not a URL.
    input_invalid: bool,
    /// Move the keyboard focus into the URL field on the next frame.
    focus_input: bool,
    probe: Probe,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    embedded: embedded::Embedded,
    /// When a page last had a link opened in the system browser (rate limit).
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    last_external_open: Option<std::time::Instant>,
}

impl PreviewPane {
    /// Preview `url`; `http://` is assumed when no scheme is given.
    pub fn new(url: &str) -> Self {
        let url = urls::normalize_url(url).unwrap_or_else(|| url.trim().to_string());
        Self {
            probe: Probe::new(urls::probe_target(&url)),
            input: url.clone(),
            url,
            input_invalid: false,
            focus_input: false,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            embedded: embedded::Embedded::new(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            last_external_open: None,
        }
    }

    /// The URL currently shown.
    pub fn url(&self) -> &str {
        &self.url
    }

    fn set_url(&mut self, url: String) {
        self.probe.set_target(urls::probe_target(&url));
        self.url = url;
    }

    fn perform(&mut self, action: Action, ctx: &mut Ctx) {
        match action {
            Action::Navigate(text) => match urls::normalize_url(&text) {
                Some(url) => {
                    self.input_invalid = false;
                    self.set_url(url);
                    self.input.clone_from(&self.url);
                    self.probe.recheck();
                    self.load_page();
                }
                None => {
                    // Keep the text so it can be corrected.
                    self.input_invalid = true;
                    self.focus_input = true;
                }
            },
            Action::Reload => {
                self.probe.recheck();
                self.reload_page();
            }
            Action::Back => self.go_back(),
            Action::Forward => self.go_forward(),
            Action::OpenExternal => ctx.send(AppCommand::OpenExternal(self.url.clone())),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Action::DevTools => self.embedded.toggle_devtools(),
        }
    }

    /// Draw the toolbar into `bar`. Returns the requested action and whether
    /// the user interacted with the toolbar at all.
    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &Ctx, bar: Rect, active: bool) -> (Option<Action>, bool) {
        let t = ctx.theme;
        ui.painter().rect_filled(bar, 0.0, t.pane_fill(t.panel));
        ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0, t.border.0));

        let mut action = None;
        let mut used = false;
        let url_id = ui.scope_id().with("preview-url");
        let editing = ui.memory(|m| m.has_focus(url_id));
        if !editing && !self.focus_input {
            self.input.clone_from(&self.url);
            self.input_invalid = false;
        }

        if active && keyboard_is_free(ui.ctx(), url_id) {
            if take_key(ui, Modifiers::COMMAND, Key::R) || take_key(ui, Modifiers::NONE, Key::F5) {
                action = Some(Action::Reload);
            }
            if take_key(ui, Modifiers::COMMAND, Key::L) {
                self.focus_input = true;
            }
        }

        let inner = bar.shrink2(vec2(6.0, 0.0));
        let mut bar_ui = ui.new_child(UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)));
        let ui = &mut bar_ui;
        ui.spacing_mut().item_spacing.x = 2.0;

        if tool_button(ui, t, icon::ARROW_LEFT, "Back", HAS_WEBVIEW) {
            action = Some(Action::Back);
        }
        if tool_button(ui, t, icon::ARROW_RIGHT, "Forward", HAS_WEBVIEW) {
            action = Some(Action::Forward);
        }
        let reload_tip = format!("Reload ({})", shortcut_text(Modifiers::COMMAND, "R"));
        if tool_button(ui, t, icon::ARROW_CLOCKWISE, &reload_tip, true) {
            action = Some(Action::Reload);
        }
        ui.add_space(4.0);

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if tool_button(ui, t, icon::ARROW_SQUARE_OUT, "Open in browser", !self.url.is_empty()) {
                action = Some(Action::OpenExternal);
            }
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if tool_button(ui, t, icon::CODE, "Toggle developer tools", true) {
                action = Some(Action::DevTools);
            }
            ui.add_space(4.0);
            self.status_indicator(ui, t);
            ui.add_space(4.0);

            let out = egui::TextEdit::singleline(&mut self.input)
                .id(url_id)
                .desired_width(f32::INFINITY)
                .margin(egui::Margin::symmetric(8, 4))
                .hint_text("Enter a URL")
                .text_color(if editing { t.text.0 } else { t.text_dim.0 })
                .show(ui);
            let response = &out.response.response;
            if self.input_invalid {
                let radius = ui.visuals().widgets.inactive.corner_radius;
                ui.painter().rect_stroke(response.rect, radius, Stroke::new(1.0, t.error.0), egui::StrokeKind::Inside);
            }
            if response.changed() {
                self.input_invalid = false;
            }
            if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                action = Some(Action::Navigate(self.input.clone()));
            }
            if std::mem::take(&mut self.focus_input) {
                response.request_focus();
            }
            if response.gained_focus() {
                // Like a browser: focusing the field selects the whole URL.
                let mut state = out.state.clone();
                state.cursor.set_char_range(Some(egui::text::CCursorRange::select_all_str(&self.input)));
                state.store(ui.ctx(), url_id);
            }
            used |= response.has_focus() || response.clicked();
        });
        used |= action.is_some();
        (action, used)
    }

    /// Reachability dot (or a spinner while a page loads).
    fn status_indicator(&self, ui: &mut egui::Ui, t: &Theme) {
        if self.is_loading() {
            ui.add(egui::Spinner::new().size(11.0).color(t.text_dim.0));
            return;
        }
        let Some(target) = self.probe.target() else { return };
        let status = self.probe.status();
        let tip = match status {
            Reach::Up => format!("{target} is running"),
            Reach::Down => format!("{target} is not reachable"),
            Reach::Unknown => format!("Checking {target}…"),
        };
        let (rect, response) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
        paint_status_dot(ui.painter(), rect.center(), t, status);
        tip_above(response, &tip);
    }

    /// Centered card for when there is no webview: URL, server status and a
    /// way out to the system browser. `problem` explains a failed webview.
    fn card(&self, ui: &mut egui::Ui, t: &Theme, rect: Rect, problem: Option<&str>) -> Option<Action> {
        let mut action = None;
        let room = rect.shrink(12.0);
        if room.width() < 120.0 || room.height() < 80.0 {
            return None;
        }
        // The card is as tall as its content, which is only known after
        // laying it out: center it using the height measured last frame.
        let height_id = ui.scope_id().with("preview-card-height");
        let measured = ui.data(|d| d.get_temp::<f32>(height_id)).unwrap_or(210.0);
        let size = vec2(room.width().min(400.0), measured.min(room.height()));
        let card = Rect::from_center_size(rect.center(), size);
        let mut child = ui.new_child(UiBuilder::new().max_rect(card).layout(Layout::top_down(Align::Center)));
        child.set_clip_rect(room.intersect(ui.clip_rect()));
        let frame = egui::Frame::new()
            .fill(t.pane_fill(t.panel))
            .stroke(Stroke::new(1.0, t.border.0))
            .corner_radius(8)
            .inner_margin(20)
            .show(&mut child, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.label(RichText::new(icon::GLOBE).size(28.0).color(t.text_faint.0));
                    ui.label(RichText::new(urls::display_title(&self.url)).size(16.0).color(t.text.0));
                    ui.add(egui::Label::new(RichText::new(&self.url).small().color(t.text_dim.0)).truncate());
                    ui.add_space(2.0);
                    if self.probe.target().is_some() {
                        status_line(ui, t, self.probe.status());
                    }
                    ui.add_space(6.0);
                    let open = egui::Button::new(format!("{}  Open in Browser", icon::ARROW_SQUARE_OUT));
                    if ui.add_enabled(!self.url.is_empty(), open).clicked() {
                        action = Some(Action::OpenExternal);
                    }
                    ui.add_space(4.0);
                    match problem {
                        Some(problem) => {
                            let text = format!("The embedded preview could not be started: {problem}");
                            ui.add(egui::Label::new(RichText::new(text).small().color(t.error.0)).wrap());
                            if ui.button("Try Again").clicked() {
                                action = Some(Action::Reload);
                            }
                        }
                        None => {
                            ui.add(
                                egui::Label::new(RichText::new(NO_WEBVIEW_NOTE).small().color(t.text_faint.0)).wrap(),
                            );
                        }
                    }
                });
            });
        let height = frame.response.rect.height();
        if (height - measured).abs() > 0.5 {
            ui.data_mut(|d| d.insert_temp(height_id, height));
            ui.ctx().request_repaint();
        }
        action
    }
}

/// Whether this build can embed a webview at all.
const HAS_WEBVIEW: bool = cfg!(any(target_os = "macos", target_os = "windows"));

const NO_WEBVIEW_NOTE: &str = if HAS_WEBVIEW {
    "The embedded preview needs a window."
} else {
    "The embedded preview is available on macOS and Windows."
};

// Platform backends: the same private interface, with and without a webview.

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl PreviewPane {
    /// Minimum time between links a page may open in the system browser.
    const EXTERNAL_OPEN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

    /// Apply what the webview and the probe reported. `ctx` is `None` while
    /// the pane is hidden: only bookkeeping happens then. Returns `true` when
    /// the user clicked into the page.
    fn sync_backend(&mut self, mut ctx: Option<&mut Ctx>, verdict: Option<Reach>) -> bool {
        use embedded::Signal;
        let mut clicked = false;
        for signal in self.embedded.poll() {
            match signal {
                Signal::Navigated(url) => {
                    if url != "about:blank" && !urls::same_page(&url, &self.url) {
                        self.set_url(url);
                    }
                }
                Signal::SoftNavigated(url) => {
                    // The page reports this itself, so only believe it within its own origin.
                    if urls::same_origin(&url, &self.url) && !urls::same_page(&url, &self.url) {
                        self.set_url(url);
                    }
                }
                Signal::NewWindow(url) => {
                    let allowed = self.last_external_open.is_none_or(|t| t.elapsed() >= Self::EXTERNAL_OPEN_INTERVAL);
                    if let (Some(ctx), true, true) = (ctx.as_deref_mut(), allowed, urls::is_web_url(&url)) {
                        self.last_external_open = Some(std::time::Instant::now());
                        ctx.send(AppCommand::OpenExternal(url));
                    }
                }
                Signal::Clicked => clicked = ctx.is_some(),
            }
        }
        if let Some(reach) = verdict {
            self.embedded.on_probe(reach, &self.url);
        }
        clicked
    }

    fn content(&mut self, ui: &mut egui::Ui, ctx: &Ctx, rect: Rect) -> Option<Action> {
        use embedded::Shown;
        // Leave the pane's outermost pixel free: the workspace draws the
        // active-pane outline there and the webview would cover it.
        let view = Rect::from_min_max(rect.min + vec2(1.0, 0.0), rect.max - vec2(1.0, 1.0));
        match self.embedded.show(ui, ctx, view, &self.url) {
            Shown::Page => None,
            Shown::Covered => {
                let text = format!("{}  {}", icon::GLOBE, urls::display_title(&self.url));
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    text,
                    egui::FontId::proportional(13.0),
                    ctx.theme.text_faint.0,
                );
                None
            }
            Shown::Unavailable => {
                let problem = self.embedded.error().map(str::to_owned);
                self.card(ui, ctx.theme, rect, problem.as_deref())
            }
        }
    }

    fn load_page(&mut self) {
        self.embedded.navigate(&self.url);
    }

    fn reload_page(&mut self) {
        self.embedded.reload(&self.url);
    }

    fn go_back(&mut self) {
        self.embedded.back();
    }

    fn go_forward(&mut self) {
        self.embedded.forward();
    }

    fn is_loading(&self) -> bool {
        self.embedded.loading()
    }

    fn hide_backend(&mut self) {
        // Keep following navigations (a load may finish after the tab was
        // switched), but act on nothing else.
        self.sync_backend(None, None);
        self.embedded.hide();
    }

    fn close_backend(&mut self) {
        self.embedded.close();
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
impl PreviewPane {
    fn sync_backend(&mut self, _ctx: Option<&mut Ctx>, _verdict: Option<Reach>) -> bool {
        false
    }

    fn content(&mut self, ui: &mut egui::Ui, ctx: &Ctx, rect: Rect) -> Option<Action> {
        self.card(ui, ctx.theme, rect, None)
    }

    fn load_page(&mut self) {}

    fn reload_page(&mut self) {}

    fn go_back(&mut self) {}

    fn go_forward(&mut self) {}

    fn is_loading(&self) -> bool {
        false
    }

    fn hide_backend(&mut self) {}

    fn close_backend(&mut self) {}
}

impl PaneView for PreviewPane {
    fn title(&self) -> String {
        urls::display_title(&self.url)
    }

    fn icon(&self) -> &'static str {
        icon::GLOBE
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx, active: bool) -> bool {
        let verdict = self.probe.poll(ui.ctx());
        let mut interacted = self.sync_backend(Some(&mut *ctx), verdict);

        let full = ui.max_rect();
        ui.allocate_rect(full, Sense::hover());
        let bar = Rect::from_min_size(full.min, vec2(full.width(), TOOLBAR_HEIGHT.min(full.height())));
        let content = Rect::from_min_max(bar.left_bottom(), full.max);

        let (action, used) = self.toolbar(ui, ctx, bar, active);
        interacted |= used;
        if let Some(action) = action {
            self.perform(action, ctx);
        }
        if content.is_positive() {
            ui.painter().rect_filled(content, 0.0, ctx.theme.pane_fill(ctx.theme.bg));
            if let Some(action) = self.content(ui, ctx, content) {
                self.perform(action, ctx);
                interacted = true;
            }
        }
        interacted
    }

    fn on_hidden(&mut self) {
        self.hide_backend();
    }

    fn on_close(&mut self) {
        self.close_backend();
    }

    fn state(&self) -> Option<PaneState> {
        Some(PaneState::Preview { url: self.url.clone() })
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// May the pane act on plain key presses? Not while another widget (the
/// palette, a dialog field, …) owns the keyboard or a modal is open.
fn keyboard_is_free(ctx: &egui::Context, own_field: egui::Id) -> bool {
    ctx.memory(|m| m.top_modal_layer().is_none() && m.focused().is_none_or(|id| id == own_field))
}

/// Consume a key press made with exactly `modifiers`.
fn take_key(ui: &egui::Ui, modifiers: Modifiers, key: Key) -> bool {
    ui.input_mut(|i| {
        let mut hit = false;
        i.events.retain(|e| match e {
            egui::Event::Key { key: k, pressed: true, modifiers: m, .. }
                if !hit && *k == key && m.matches_exact(modifiers) =>
            {
                hit = true;
                false
            }
            _ => true,
        });
        hit
    })
}

/// "⌘R" on macOS, "Ctrl+R" elsewhere.
fn shortcut_text(modifiers: Modifiers, key: &str) -> String {
    crate::app::shortcut_label(modifiers, key)
}

fn status_color(t: &Theme, status: Reach) -> egui::Color32 {
    match status {
        Reach::Up => t.success.0,
        Reach::Down => t.text_dim.0,
        Reach::Unknown => t.text_faint.0,
    }
}

/// Filled square = running, outline = not (yet known to be) reachable.
/// Painted rather than typeset so it does not depend on the font having the glyph.
fn paint_status_dot(painter: &egui::Painter, center: egui::Pos2, t: &Theme, status: Reach) {
    const SIZE: f32 = 7.0;
    let color = status_color(t, status);
    if status == Reach::Up {
        crate::theme::marker(painter, center, SIZE, color);
    } else {
        crate::theme::marker_outline(painter, center, SIZE, egui::Color32::TRANSPARENT, Stroke::new(1.0, color));
    }
}

/// "■ running" / "□ not reachable", as one centered item.
fn status_line(ui: &mut egui::Ui, t: &Theme, status: Reach) {
    const DOT: f32 = 14.0;
    let text = match status {
        Reach::Up => "running",
        Reach::Down => "not reachable",
        Reach::Unknown => "checking…",
    };
    let font = egui::TextStyle::Body.resolve(ui.style());
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, status_color(t, status));
    let size = vec2(DOT + galley.size().x, galley.size().y.max(DOT));
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    paint_status_dot(ui.painter(), egui::pos2(rect.left() + 4.0, rect.center().y), t, status);
    let text_pos = egui::pos2(rect.left() + DOT, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, status_color(t, status));
}

/// A frameless icon button for the toolbar.
fn tool_button(ui: &mut egui::Ui, t: &Theme, glyph: &str, tip: &str, enabled: bool) -> bool {
    let color = if enabled { t.text_dim.0 } else { t.text_faint.0 };
    let button = egui::Button::new(RichText::new(glyph).size(15.0).color(color))
        .frame_when_inactive(false)
        .min_size(vec2(26.0, 26.0));
    tip_above(ui.add_enabled(enabled, button), tip).clicked()
}

/// Hover text that opens *above* the widget. A tooltip below the toolbar
/// would be hidden underneath the native webview.
fn tip_above(response: egui::Response, text: &str) -> egui::Response {
    let mut tooltip = egui::Tooltip::for_enabled(&response);
    tooltip.popup = tooltip
        .popup
        .align(egui::RectAlign::TOP_START)
        .align_alternatives(&[egui::RectAlign::TOP_END, egui::RectAlign::TOP]);
    tooltip.show(|ui| {
        ui.label(text);
    });
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::LspManager;
    use crate::settings::Settings;
    use egui::pos2;
    use std::net::TcpListener;
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// Run one headless frame with the pane filling a `size` screen.
    fn frame(
        egui_ctx: &egui::Context,
        pane: &mut PreviewPane,
        size: egui::Vec2,
        events: Vec<egui::Event>,
        active: bool,
    ) -> (bool, Vec<AppCommand>) {
        let theme = Theme::oled();
        let settings = Settings::default();
        let mut lsp = LspManager::new();
        let mut cmds = Vec::new();
        let mut interacted = false;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), size)),
            events,
            ..Default::default()
        };
        let output = egui_ctx.run_ui(input, |ui| {
            let mut ctx = Ctx {
                theme: &theme,
                settings: &settings,
                root: Path::new("."),
                cmds: &mut cmds,
                lsp: &mut lsp,
                window: None,
            };
            interacted = pane.ui(ui, &mut ctx, active);
        });
        output.drop_without_applying_deltas();
        (interacted, cmds)
    }

    fn click(pos: egui::Pos2) -> Vec<egui::Event> {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        vec![egui::Event::PointerMoved(pos), button(true), button(false)]
    }

    fn key(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    const SIZE: egui::Vec2 = vec2(900.0, 600.0);

    #[test]
    fn new_normalizes_and_persists_the_url() {
        let p = PreviewPane::new(" localhost:3000 ");
        assert_eq!(p.url(), "http://localhost:3000");
        assert_eq!(p.title(), "localhost:3000");
        assert_eq!(p.state(), Some(PaneState::Preview { url: "http://localhost:3000".into() }));
        assert_eq!(p.icon(), icon::GLOBE);
        assert!(!p.is_dirty() && !p.is_busy());

        // The spelling the app opened it with is kept, so the app can find
        // the tab again by URL.
        let p = PreviewPane::new("http://localhost:5173");
        assert_eq!(p.state(), Some(PaneState::Preview { url: "http://localhost:5173".into() }));

        // Unusable input is kept verbatim rather than lost.
        let p = PreviewPane::new("not a url");
        assert_eq!(p.url(), "not a url");
        assert_eq!(p.title(), "not a url");
        assert!(p.probe.target().is_none());
        assert_eq!(PreviewPane::new("").title(), "Preview");
    }

    #[test]
    fn draws_at_any_size_without_a_window() {
        let egui_ctx = egui::Context::default();
        let mut pane = PreviewPane::new("http://127.0.0.1:9");
        for size in [SIZE, vec2(1.0, 1.0), vec2(0.0, 0.0), vec2(300.0, 20.0), vec2(60.0, 400.0), vec2(4000.0, 3000.0)] {
            for _ in 0..2 {
                let (_, cmds) = frame(&egui_ctx, &mut pane, size, Vec::new(), true);
                assert!(cmds.is_empty());
            }
        }
        pane.on_hidden();
        pane.on_hidden();
        pane.on_close();
        // A weird URL must not break drawing either.
        let mut pane = PreviewPane::new("ünïcödé ✨ not a url");
        frame(&egui_ctx, &mut pane, SIZE, Vec::new(), false);
    }

    #[test]
    fn open_in_browser_sends_the_current_url() {
        let egui_ctx = egui::Context::default();
        let mut pane = PreviewPane::new("http://localhost:3000/app");
        frame(&egui_ctx, &mut pane, SIZE, Vec::new(), true);
        // The button is the right-most toolbar item.
        let pos = pos2(SIZE.x - 6.0 - 13.0, TOOLBAR_HEIGHT / 2.0);
        let (interacted, cmds) = frame(&egui_ctx, &mut pane, SIZE, click(pos), true);
        assert_eq!(cmds, [AppCommand::OpenExternal("http://localhost:3000/app".into())]);
        assert!(interacted);
    }

    #[test]
    fn perform_navigate_validates_input() {
        let theme = Theme::oled();
        let settings = Settings::default();
        let mut lsp = LspManager::new();
        let mut cmds = Vec::new();
        let mut ctx = Ctx {
            theme: &theme,
            settings: &settings,
            root: Path::new("."),
            cmds: &mut cmds,
            lsp: &mut lsp,
            window: None,
        };
        let mut pane = PreviewPane::new("http://localhost:3000");

        pane.perform(Action::Navigate("  127.0.0.1:8080/docs ".into()), &mut ctx);
        assert_eq!(pane.url(), "http://127.0.0.1:8080/docs");
        assert_eq!(pane.input, "http://127.0.0.1:8080/docs");
        assert_eq!(pane.probe.target().map(ToString::to_string).as_deref(), Some("127.0.0.1:8080"));
        assert!(!pane.input_invalid);

        pane.input = "hello world".into();
        pane.perform(Action::Navigate("hello world".into()), &mut ctx);
        assert_eq!(pane.url(), "http://127.0.0.1:8080/docs", "bad input leaves the page alone");
        assert!(pane.input_invalid && pane.focus_input);
        assert_eq!(pane.input, "hello world", "and stays in the field to be fixed");

        pane.perform(Action::OpenExternal, &mut ctx);
        pane.perform(Action::Reload, &mut ctx);
        pane.perform(Action::Back, &mut ctx);
        pane.perform(Action::Forward, &mut ctx);
        assert_eq!(cmds, [AppCommand::OpenExternal("http://127.0.0.1:8080/docs".into())]);
    }

    #[test]
    fn typing_a_url_and_pressing_enter_navigates() {
        let egui_ctx = egui::Context::default();
        let mut pane = PreviewPane::new("http://localhost:3000");
        frame(&egui_ctx, &mut pane, SIZE, Vec::new(), true);
        // Ctrl/Cmd+L focuses the URL field and selects everything…
        frame(&egui_ctx, &mut pane, SIZE, vec![key(Key::L, Modifiers::COMMAND)], true);
        let (interacted, _) = frame(&egui_ctx, &mut pane, SIZE, Vec::new(), true);
        assert!(interacted, "editing the URL makes the pane active");
        // …so typing replaces it.
        frame(&egui_ctx, &mut pane, SIZE, vec![egui::Event::Text("localhost:4000/x".into())], true);
        assert_eq!(pane.input, "localhost:4000/x");
        assert_eq!(pane.url(), "http://localhost:3000", "not until Enter");
        frame(&egui_ctx, &mut pane, SIZE, vec![key(Key::Enter, Modifiers::NONE)], true);
        assert_eq!(pane.url(), "http://localhost:4000/x");
        assert_eq!(pane.title(), "localhost:4000");
        frame(&egui_ctx, &mut pane, SIZE, Vec::new(), true);
        assert_eq!(pane.input, "http://localhost:4000/x");
    }

    #[test]
    fn escape_discards_the_edit() {
        let egui_ctx = egui::Context::default();
        let mut pane = PreviewPane::new("http://localhost:3000");
        frame(&egui_ctx, &mut pane, SIZE, Vec::new(), true);
        frame(&egui_ctx, &mut pane, SIZE, vec![key(Key::L, Modifiers::COMMAND)], true);
        frame(&egui_ctx, &mut pane, SIZE, Vec::new(), true);
        frame(&egui_ctx, &mut pane, SIZE, vec![egui::Event::Text("zzz".into())], true);
        assert_eq!(pane.input, "zzz");
        frame(&egui_ctx, &mut pane, SIZE, vec![key(Key::Escape, Modifiers::NONE)], true);
        frame(&egui_ctx, &mut pane, SIZE, Vec::new(), true);
        assert_eq!(pane.input, "http://localhost:3000");
        assert_eq!(pane.url(), "http://localhost:3000");
    }

    #[test]
    fn shortcuts_are_ignored_when_the_pane_is_not_active() {
        let egui_ctx = egui::Context::default();
        let mut pane = PreviewPane::new("http://localhost:3000");
        frame(&egui_ctx, &mut pane, SIZE, Vec::new(), false);
        frame(&egui_ctx, &mut pane, SIZE, vec![key(Key::L, Modifiers::COMMAND)], false);
        assert!(!pane.focus_input);
        let (interacted, _) = frame(&egui_ctx, &mut pane, SIZE, Vec::new(), false);
        assert!(!interacted);
    }

    #[test]
    fn status_follows_the_server() {
        let egui_ctx = egui::Context::default();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut pane = PreviewPane::new(&format!("127.0.0.1:{port}"));
        assert_eq!(pane.probe.status(), Reach::Unknown);
        let deadline = Instant::now() + Duration::from_secs(10);
        while pane.probe.status() != Reach::Up {
            assert!(Instant::now() < deadline, "never became reachable");
            frame(&egui_ctx, &mut pane, SIZE, Vec::new(), true);
            std::thread::sleep(Duration::from_millis(5));
        }
        // Reload re-checks immediately instead of waiting for the interval.
        drop(listener);
        frame(&egui_ctx, &mut pane, SIZE, vec![key(Key::F5, Modifiers::NONE)], true);
        let deadline = Instant::now() + Duration::from_secs(10);
        while pane.probe.status() != Reach::Down {
            assert!(Instant::now() < deadline, "never noticed the server stopping");
            frame(&egui_ctx, &mut pane, SIZE, Vec::new(), true);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

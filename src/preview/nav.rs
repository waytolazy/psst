//! Navigation bookkeeping for the embedded webview: the script injected into
//! pages, the messages it posts back, and the "reload once the dev server
//! comes up" logic. Everything here is platform-independent and pure.

use super::probe::Reach;

/// Injected into every page (main frame only). It reports
/// - `focus` when the page is clicked, so the pane can become the active one;
/// - `url:<href>` on history-API navigations (single-page apps), which do not
///   produce page-load events.
///
/// Pages are untrusted: see [`parse_page_message`] and the same-origin check
/// applied to reported URLs.
pub const PAGE_SCRIPT: &str = r#"(function () {
  if (window.top !== window) return;
  function post(message) {
    try { window.ipc.postMessage(message); } catch (_) {}
  }
  function reportUrl() { post('url:' + location.href); }
  ['pushState', 'replaceState'].forEach(function (name) {
    var original = history[name];
    if (typeof original !== 'function') return;
    history[name] = function () {
      var result = original.apply(this, arguments);
      reportUrl();
      return result;
    };
  });
  window.addEventListener('popstate', reportUrl);
  window.addEventListener('hashchange', reportUrl);
  window.addEventListener('mousedown', function () { post('focus'); }, true);
})();"#;

/// Longest URL accepted from a page.
const MAX_URL_LEN: usize = 4096;

/// A message posted by [`PAGE_SCRIPT`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageMessage {
    /// The user clicked into the page.
    Focused,
    /// The page says its location changed without a load. Untrusted: only
    /// believe it when it has the same origin as the last loaded page.
    Url(String),
}

/// Decode a message from the page. Anything unexpected is dropped.
pub fn parse_page_message(message: &str) -> Option<PageMessage> {
    if message == "focus" {
        return Some(PageMessage::Focused);
    }
    let href = message.strip_prefix("url:")?;
    if href.is_empty() || href.len() > MAX_URL_LEN || url::Url::parse(href).is_err() {
        return None;
    }
    Some(PageMessage::Url(href.to_string()))
}

/// Tracks page loads to decide when a failed load should be retried.
///
/// A preview is often opened (or restored on launch) before its dev server is
/// listening. The webview then shows an error or nothing at all. When the
/// first reachability check after a navigation says "down", the load is
/// assumed to have failed and is retried once the server answers. A server
/// that goes down *after* a successful load never triggers a reload, so page
/// state is not thrown away behind the user's back.
#[derive(Debug)]
pub struct LoadTracker {
    loading: bool,
    committed: bool,
    awaiting_verdict: bool,
    retry_when_up: bool,
}

impl Default for LoadTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl LoadTracker {
    /// State right after the webview was created with its initial URL.
    pub fn new() -> Self {
        Self { loading: false, committed: false, awaiting_verdict: true, retry_when_up: false }
    }

    /// A page is currently loading (drives the toolbar spinner).
    pub fn loading(&self) -> bool {
        self.loading
    }

    /// Some page has started rendering, so the webview has something to
    /// reload. Until then a "reload" must load the URL again instead.
    pub fn committed(&self) -> bool {
        self.committed
    }

    /// We asked the webview to load or reload.
    pub fn navigation_requested(&mut self) {
        self.awaiting_verdict = true;
    }

    /// The webview started rendering a page (ours or a followed link).
    pub fn page_started(&mut self) {
        self.loading = true;
        self.committed = true;
        self.awaiting_verdict = true;
    }

    pub fn page_finished(&mut self) {
        self.loading = false;
    }

    /// Feed a finished reachability check. Returns `true` when the page should
    /// be loaded again now (the server just came up after a failed load).
    pub fn probe_result(&mut self, reach: Reach) -> bool {
        match reach {
            Reach::Unknown => false,
            Reach::Down => {
                if self.awaiting_verdict {
                    self.awaiting_verdict = false;
                    self.retry_when_up = true;
                }
                false
            }
            Reach::Up => {
                self.awaiting_verdict = false;
                std::mem::take(&mut self.retry_when_up)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_messages() {
        assert_eq!(parse_page_message("focus"), Some(PageMessage::Focused));
        assert_eq!(
            parse_page_message("url:http://localhost:3000/a?b#c"),
            Some(PageMessage::Url("http://localhost:3000/a?b#c".into()))
        );
        assert_eq!(parse_page_message("url:"), None);
        assert_eq!(parse_page_message("url:not a url"), None);
        assert_eq!(parse_page_message("url:/relative"), None);
        assert_eq!(parse_page_message(""), None);
        assert_eq!(parse_page_message("focus "), None);
        assert_eq!(parse_page_message("FOCUS"), None);
        assert_eq!(parse_page_message("close"), None);
        assert_eq!(parse_page_message("{\"cmd\":\"focus\"}"), None);
        let long = format!("url:http://localhost/{}", "a".repeat(MAX_URL_LEN));
        assert_eq!(parse_page_message(&long), None);
        // Multi-byte text never panics.
        assert_eq!(parse_page_message("url:http://localhost/é"), Some(PageMessage::Url("http://localhost/é".into())));
        assert_eq!(parse_page_message("ürl:x"), None);
    }

    #[test]
    fn page_script_is_main_frame_only_and_self_contained() {
        assert!(PAGE_SCRIPT.starts_with("(function () {"));
        assert!(PAGE_SCRIPT.trim_end().ends_with("})();"));
        assert!(PAGE_SCRIPT.contains("window.top !== window"));
        for needle in ["'focus'", "'url:'", "pushState", "replaceState", "popstate", "hashchange"] {
            assert!(PAGE_SCRIPT.contains(needle), "{needle}");
        }
        // Every message the script can send is one the host understands.
        assert_eq!(parse_page_message("focus"), Some(PageMessage::Focused));
        assert!(matches!(parse_page_message("url:http://x/"), Some(PageMessage::Url(_))));
    }

    #[test]
    fn server_down_at_open_is_retried_when_it_comes_up() {
        let mut t = LoadTracker::new();
        assert!(!t.committed() && !t.loading());
        assert!(!t.probe_result(Reach::Unknown));
        assert!(!t.probe_result(Reach::Down), "nothing to do while it is down");
        assert!(!t.probe_result(Reach::Down));
        assert!(t.probe_result(Reach::Up), "server came up: load again");
        // The retry is a navigation; if the server answers, nothing more happens.
        t.navigation_requested();
        t.page_started();
        assert!(t.committed() && t.loading());
        assert!(!t.probe_result(Reach::Up));
        t.page_finished();
        assert!(!t.loading());
        assert!(!t.probe_result(Reach::Up));
    }

    #[test]
    fn server_up_at_open_never_reloads() {
        let mut t = LoadTracker::new();
        assert!(!t.probe_result(Reach::Up));
        t.page_started();
        t.page_finished();
        assert!(!t.probe_result(Reach::Up));
        // Server restarts later: the loaded page is left alone.
        assert!(!t.probe_result(Reach::Up));
        assert!(!t.probe_result(Reach::Down));
        assert!(!t.probe_result(Reach::Down));
        assert!(!t.probe_result(Reach::Up));
    }

    #[test]
    fn reload_while_down_is_retried() {
        let mut t = LoadTracker::new();
        assert!(!t.probe_result(Reach::Up));
        t.page_started();
        t.page_finished();
        // Server stops; the user presses reload and gets an error page.
        assert!(!t.probe_result(Reach::Down));
        t.navigation_requested();
        assert!(!t.probe_result(Reach::Down));
        // On Windows the error page itself reports a load; that must not
        // cancel the pending retry.
        t.page_started();
        t.page_finished();
        assert!(!t.probe_result(Reach::Down));
        assert!(t.probe_result(Reach::Up));
        assert!(!t.probe_result(Reach::Up), "only once");
    }

    #[test]
    fn following_a_link_to_a_dead_server_is_retried() {
        let mut t = LoadTracker::new();
        assert!(!t.probe_result(Reach::Up));
        t.page_started();
        t.page_finished();
        // Link to another origin whose server is down (error page loads).
        t.page_started();
        assert!(!t.probe_result(Reach::Down));
        t.page_finished();
        assert!(t.probe_result(Reach::Up));
    }
}

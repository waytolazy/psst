//! Rendered markdown preview (egui_commonmark).
//!
//! `CommonMarkCache::default()` loads syntect's syntax and theme sets, which
//! is slow, so one shared cache is built on a background thread.

use egui_commonmark::{CommonMarkCache, CommonMarkScrollOptions, CommonMarkViewer};
use parking_lot::Mutex;
use std::path::Path;
use std::sync::{Once, OnceLock};

static CACHE: OnceLock<Mutex<CommonMarkCache>> = OnceLock::new();
static START: Once = Once::new();

/// Start building the shared cache (idempotent, non-blocking).
pub fn warm_up() {
    START.call_once(|| {
        let spawned = std::thread::Builder::new().name("markdown-cache".into()).spawn(|| {
            CACHE.get_or_init(|| Mutex::new(CommonMarkCache::default()));
        });
        if spawned.is_err() {
            CACHE.get_or_init(|| Mutex::new(CommonMarkCache::default()));
        }
    });
}

/// `file://` base for relative image links in a document at `path`.
pub fn base_uri(path: &Path) -> String {
    match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(dir) => format!("file://{}/", dir.display()),
        None => "file://".into(),
    }
}

/// Render `text` as markdown filling `ui`. Returns false while the renderer is
/// still initializing (the caller shows a placeholder and repaints).
pub fn show(ui: &mut egui::Ui, id: egui::Id, text: &str, path: &Path) -> bool {
    warm_up();
    let Some(cache) = CACHE.get() else { return false };
    let mut cache = cache.lock();
    CommonMarkViewer::new()
        .default_implicit_uri_scheme(base_uri(path))
        .max_image_width(Some(900))
        .show_scrollable(
            id,
            ui,
            &mut cache,
            &CommonMarkScrollOptions::default().content_margin(egui::Margin::symmetric(24, 16)),
            text,
        );
    true
}

/// Render a short markdown snippet (hover tooltips). Falls back to plain text
/// while the renderer initializes.
pub fn show_inline(ui: &mut egui::Ui, text: &str) {
    warm_up();
    match CACHE.get() {
        Some(cache) => {
            let mut cache = cache.lock();
            CommonMarkViewer::new().show(ui, &mut cache, text);
        }
        None => {
            ui.label(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_uris() {
        let p = Path::new("/docs/readme.md");
        assert_eq!(base_uri(p), "file:///docs/");
        assert_eq!(base_uri(Path::new("readme.md")), "file://");
    }
}

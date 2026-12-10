//! Pure URL helpers for the preview pane: turning typed text into a loadable
//! URL, deriving the tab title, and comparing pages.

use super::probe::Target;
use url::{Host, Url};

/// Schemes that are written without `//` and must not get `http://` prepended.
const OPAQUE_SCHEMES: [&str; 3] = ["about:", "data:", "blob:"];

/// Turn what the user typed into a loadable URL: surrounding whitespace is
/// dropped and `http://` is added when there is no scheme (`localhost:3000`).
/// Returns `None` when the result is not a valid URL. The user's spelling is
/// kept (no re-serialization), so `http://localhost:3000` stays as typed.
pub fn normalize_url(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    let candidate = if has_scheme(input) { input.to_string() } else { format!("http://{input}") };
    let parsed = Url::parse(&candidate).ok()?;
    if is_web(&parsed) && parsed.host_str().is_none_or(str::is_empty) {
        return None;
    }
    Some(candidate)
}

/// Whether `input` starts with a URL scheme: `scheme://` (RFC 3986 scheme
/// characters) or one of the [`OPAQUE_SCHEMES`]. Text such as
/// `localhost:3000/?next=https://x` has `://` later on but no scheme.
fn has_scheme(input: &str) -> bool {
    let lower = input.to_ascii_lowercase();
    if OPAQUE_SCHEMES.iter().any(|s| lower.starts_with(s)) {
        return true;
    }
    let Some((scheme, rest)) = input.split_once(':') else { return false };
    let mut chars = scheme.chars();
    let valid_scheme = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid_scheme && rest.starts_with("//")
}

fn is_web(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

/// `true` for `http(s)` URLs, the only ones handed to the system browser on
/// behalf of a page (pop-ups, `target=_blank`).
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub fn is_web_url(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| is_web(&u))
}

/// Short tab title: `host:port` (the port only when explicit), otherwise the
/// URL itself, shortened.
pub fn display_title(url: &str) -> String {
    const MAX_CHARS: usize = 32;
    let url = url.trim();
    if url.is_empty() {
        return "Preview".to_string();
    }
    let title = match Url::parse(url) {
        Ok(u) => match (u.host_str().filter(|h| !h.is_empty()), u.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_string(),
            (None, _) => url.to_string(),
        },
        Err(_) => url.to_string(),
    };
    crate::util::ellipsize_middle(&title, MAX_CHARS)
}

/// Host and port to probe for reachability, for URLs that are served over TCP.
pub fn probe_target(url: &str) -> Option<Target> {
    let u = Url::parse(url.trim()).ok()?;
    if !matches!(u.scheme(), "http" | "https" | "ws" | "wss") {
        return None;
    }
    let host = match u.host()? {
        Host::Domain("") => return None,
        Host::Domain(d) => d.to_string(),
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => ip.to_string(),
    };
    Some(Target { host, port: u.port_or_known_default()? })
}

/// Do both strings name the same page? Compares the parsed URLs, so
/// `http://localhost:3000` and `http://LOCALHOST:3000/` are the same.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub fn same_page(a: &str, b: &str) -> bool {
    match (Url::parse(a.trim()), Url::parse(b.trim())) {
        (Ok(a), Ok(b)) => a == b,
        _ => a.trim() == b.trim(),
    }
}

/// Same scheme, host and port. Opaque origins (`about:blank`, `data:`) never match.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub fn same_origin(a: &str, b: &str) -> bool {
    match (Url::parse(a.trim()), Url::parse(b.trim())) {
        (Ok(a), Ok(b)) => a.origin().is_tuple() && a.origin() == b.origin(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_adds_scheme_only_when_missing() {
        assert_eq!(normalize_url("localhost:3000").as_deref(), Some("http://localhost:3000"));
        assert_eq!(normalize_url("  127.0.0.1:8080/app?x=1 ").as_deref(), Some("http://127.0.0.1:8080/app?x=1"));
        assert_eq!(normalize_url("example.com").as_deref(), Some("http://example.com"));
        assert_eq!(normalize_url("[::1]:5173").as_deref(), Some("http://[::1]:5173"));
        assert_eq!(normalize_url("https://example.com/a b").as_deref(), Some("https://example.com/a b"));
        assert_eq!(normalize_url("HTTP://Example.com").as_deref(), Some("HTTP://Example.com"));
        assert_eq!(normalize_url("file:///tmp/index.html").as_deref(), Some("file:///tmp/index.html"));
        assert_eq!(normalize_url("about:blank").as_deref(), Some("about:blank"));
        assert_eq!(normalize_url("About:Blank").as_deref(), Some("About:Blank"));
    }

    #[test]
    fn normalize_ignores_separators_inside_the_path() {
        // "://" later in the input is not a scheme.
        assert_eq!(
            normalize_url("localhost:3000/callback?next=https://example.com/x").as_deref(),
            Some("http://localhost:3000/callback?next=https://example.com/x"),
        );
        assert_eq!(
            normalize_url("127.0.0.1:8080/?redirect=http://example.com").as_deref(),
            Some("http://127.0.0.1:8080/?redirect=http://example.com"),
        );
        assert_eq!(normalize_url("example.com/a?b=c://d").as_deref(), Some("http://example.com/a?b=c://d"));
    }

    #[test]
    fn normalize_rejects_garbage() {
        assert_eq!(normalize_url(""), None);
        assert_eq!(normalize_url("   \t"), None);
        assert_eq!(normalize_url("http://"), None);
        assert_eq!(normalize_url("hello world"), None);
        assert_eq!(normalize_url("localhost:notaport"), None);
        assert_eq!(normalize_url("localhost:99999"), None);
        assert_eq!(normalize_url("://x"), None);
    }

    #[test]
    fn normalize_handles_unicode() {
        // IDNs are valid; the user's spelling is preserved.
        assert_eq!(normalize_url("bücher.example/ü").as_deref(), Some("http://bücher.example/ü"));
        assert_eq!(normalize_url("例え.jp").as_deref(), Some("http://例え.jp"));
    }

    #[test]
    fn title_is_host_and_explicit_port() {
        assert_eq!(display_title("http://localhost:3000/"), "localhost:3000");
        assert_eq!(display_title("http://localhost:3000/deep/path?q=1#x"), "localhost:3000");
        assert_eq!(display_title("https://example.com/docs"), "example.com");
        assert_eq!(display_title("http://example.com:80/"), "example.com", "default port is implicit");
        assert_eq!(display_title("http://[::1]:5173/"), "[::1]:5173");
        assert_eq!(display_title("http://127.0.0.1:8080"), "127.0.0.1:8080");
        assert_eq!(display_title(""), "Preview");
        assert_eq!(display_title("   "), "Preview");
    }

    #[test]
    fn title_falls_back_to_a_shortened_url() {
        assert_eq!(display_title("about:blank"), "about:blank");
        assert_eq!(display_title("not a url"), "not a url");
        let long = format!("file:///{}", "é".repeat(100));
        let title = display_title(&long);
        assert_eq!(title.chars().count(), 32);
        assert!(title.contains('…'));
        let long_host = format!("http://{}.example.com/", "a".repeat(60));
        assert_eq!(display_title(&long_host).chars().count(), 32);
    }

    #[test]
    fn probe_target_uses_default_ports() {
        let t = |host: &str, port| Some(Target { host: host.into(), port });
        assert_eq!(probe_target("http://localhost:3000/x"), t("localhost", 3000));
        assert_eq!(probe_target("http://example.com"), t("example.com", 80));
        assert_eq!(probe_target("https://example.com/"), t("example.com", 443));
        assert_eq!(probe_target("ws://127.0.0.1/"), t("127.0.0.1", 80));
        assert_eq!(probe_target("wss://example.com"), t("example.com", 443));
        assert_eq!(probe_target("http://[::1]:5173/"), t("::1", 5173), "no brackets for the resolver");
        assert_eq!(probe_target(" http://localhost:1 "), t("localhost", 1));
    }

    #[test]
    fn probe_target_is_none_for_non_network_urls() {
        assert_eq!(probe_target("file:///tmp/a.html"), None);
        assert_eq!(probe_target("about:blank"), None);
        assert_eq!(probe_target("data:text/html,hi"), None);
        assert_eq!(probe_target("ftp://example.com"), None);
        assert_eq!(probe_target("nonsense"), None);
        assert_eq!(probe_target(""), None);
    }

    #[test]
    fn same_page_ignores_spelling() {
        assert!(same_page("http://localhost:3000", "http://localhost:3000/"));
        assert!(same_page("http://LOCALHOST:3000", "http://localhost:3000/"));
        assert!(same_page("http://example.com:80/a", "http://example.com/a"));
        assert!(!same_page("http://localhost:3000/a", "http://localhost:3000/b"));
        assert!(!same_page("http://localhost:3000/", "http://localhost:3000/#top"));
        assert!(!same_page("http://localhost:3000", "https://localhost:3000"));
        assert!(same_page("garbage", " garbage "));
        assert!(!same_page("garbage", "http://garbage/"));
    }

    #[test]
    fn same_origin_compares_scheme_host_port() {
        assert!(same_origin("http://localhost:3000/a", "http://localhost:3000/b?c#d"));
        assert!(same_origin("https://example.com", "https://example.com:443/x"));
        assert!(!same_origin("http://localhost:3000", "http://localhost:3001"));
        assert!(!same_origin("http://localhost:3000", "https://localhost:3000"));
        assert!(!same_origin("http://a.example.com", "http://b.example.com"));
        assert!(!same_origin("about:blank", "about:blank"));
        assert!(!same_origin("data:text/html,a", "data:text/html,a"));
        assert!(!same_origin("nope", "nope"));
    }

    #[test]
    fn web_urls() {
        assert!(is_web_url("http://example.com"));
        assert!(is_web_url("https://example.com/x"));
        assert!(!is_web_url("file:///etc/passwd"));
        assert!(!is_web_url("javascript:alert(1)"));
        assert!(!is_web_url("example.com"));
        assert!(!is_web_url(""));
    }
}

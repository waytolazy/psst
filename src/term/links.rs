//! Link detection in terminal text (URLs, file paths with `:line:col`) and
//! local dev-server URL detection in the raw output stream.

use regex::Regex;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// What a detected link points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// http(s):// or file:// URL.
    Url(String),
    /// A path as written, with an optional 1-based line/column.
    Path { path: String, line: Option<u32>, col: Option<u32> },
}

/// A link found in a line of text. `start..end` are *char* indices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkMatch {
    pub start: usize,
    pub end: usize,
    pub target: LinkTarget,
}

fn url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)\b(?:https?|file)://[^\s<>"'`]+"#).expect("hardcoded regex is valid")
    })
}

fn path_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?:[A-Za-z]:[\\/]|~[\\/]|\.{1,2}[\\/]|[\\/])?(?:[\w.\-@+~]+[\\/])*[\w.\-@+~]+(?::(\d+)(?::(\d+))?|\((\d+)(?:,\s*(\d+))?\))?",
        )
        .expect("hardcoded regex is valid")
    })
}

/// Trim trailing punctuation that is usually not part of a URL/path, keeping
/// balanced closing brackets (e.g. Wikipedia URLs ending in `)`).
fn trim_trailing(s: &str) -> &str {
    let mut s = s;
    loop {
        let Some(last) = s.chars().last() else { return s };
        let drop = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' => true,
            ')' => s.matches('(').count() < s.matches(')').count(),
            ']' => s.matches('[').count() < s.matches(']').count(),
            '}' => s.matches('{').count() < s.matches('}').count(),
            _ => false,
        };
        if !drop {
            return s;
        }
        s = &s[..s.len() - last.len_utf8()];
    }
}

fn char_index(text: &str, byte: usize) -> usize {
    text.get(..byte).map_or(0, |s| s.chars().count())
}

/// Does a path candidate look like a path (not just any word)?
fn looks_like_path(p: &str) -> bool {
    if p.contains('/') || p.contains('\\') {
        // Reject things like "a/b" fractions of words? Accept: existence is
        // checked later. But a lone separator is not a path.
        return p.chars().any(|c| c.is_alphanumeric());
    }
    // Bare file name: needs an extension with a letter, e.g. `main.rs`.
    match p.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && !ext.is_empty()
                && ext.len() <= 10
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic())
        }
        None => false,
    }
}

/// Find all links in `text`.
pub fn find_links(text: &str) -> Vec<LinkMatch> {
    let mut out: Vec<LinkMatch> = Vec::new();
    let mut taken: Vec<(usize, usize)> = Vec::new();
    for m in url_re().find_iter(text) {
        let url = trim_trailing(m.as_str());
        if url.len() <= "http://".len() {
            continue;
        }
        let start = m.start();
        let end = start + url.len();
        taken.push((start, end));
        out.push(LinkMatch {
            start: char_index(text, start),
            end: char_index(text, end),
            target: LinkTarget::Url(url.to_string()),
        });
    }
    for caps in path_re().captures_iter(text) {
        let Some(whole) = caps.get(0) else { continue };
        if taken.iter().any(|(s, e)| whole.start() < *e && *s < whole.end()) {
            continue;
        }
        let num = |i: usize| caps.get(i).and_then(|m| m.as_str().parse::<u32>().ok());
        let (line, col) = (num(1).or(num(3)), num(2).or(num(4)));
        let suffix_start = [1, 3]
            .iter()
            .filter_map(|i| caps.get(*i))
            .map(|m| m.start() - 1)
            .next()
            .unwrap_or(whole.end());
        let raw_path = &text[whole.start()..suffix_start];
        let path = trim_trailing(raw_path);
        if !looks_like_path(path) {
            continue;
        }
        // If punctuation was trimmed from the path, the line suffix can't apply.
        let (end_byte, line, col) = if path.len() == raw_path.len() {
            (whole.end(), line, col)
        } else {
            (whole.start() + path.len(), None, None)
        };
        out.push(LinkMatch {
            start: char_index(text, whole.start()),
            end: char_index(text, end_byte),
            target: LinkTarget::Path { path: path.to_string(), line, col },
        });
    }
    out.sort_by_key(|l| l.start);
    out
}

/// The link covering char index `idx`, if any.
pub fn link_at(text: &str, idx: usize) -> Option<LinkMatch> {
    find_links(text).into_iter().find(|l| l.start <= idx && idx < l.end)
}

/// Resolve a path link against `cwd` (expanding `~`). Does not touch the disk.
pub fn resolve_path(path: &str, cwd: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    let rest = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\"));
    if let Some(rest) = rest {
        return home.map(|h| h.join(rest));
    }
    let p = Path::new(path);
    if p.is_absolute() || p.has_root() {
        return Some(p.to_path_buf());
    }
    cwd.map(|c| c.join(p))
}

/// Convert a `file://` URL to a local path.
pub fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let parsed = url::Url::parse(url).ok()?;
    if parsed.scheme() != "file" {
        return None;
    }
    parsed.to_file_path().ok()
}

// ---------------------------------------------------------------- dev servers

/// Incremental ANSI escape sequence stripper for byte streams.
#[derive(Debug, Default)]
pub struct AnsiStripper {
    state: StripState,
    /// Incomplete UTF-8 sequence carried over from the previous chunk.
    carry: Vec<u8>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum StripState {
    #[default]
    Ground,
    Esc,
    Csi,
    /// OSC / DCS / SOS / PM / APC string, terminated by BEL or ST.
    Str,
    StrEsc,
}

impl AnsiStripper {
    /// Strip escape sequences from `bytes`, returning the visible text.
    /// CR/LF become newlines, tabs spaces, backspaces are kept as `\x08`, other
    /// control characters are dropped.
    pub fn feed(&mut self, bytes: &[u8]) -> String {
        let mut out = std::mem::take(&mut self.carry);
        for &b in bytes {
            match self.state {
                StripState::Ground => match b {
                    0x1b => self.state = StripState::Esc,
                    b'\n' | b'\r' => out.push(b'\n'),
                    b'\t' => out.push(b' '),
                    // Backspace is kept so callers can undo erased input.
                    0x08 => out.push(0x08),
                    0x00..=0x1f | 0x7f => {}
                    _ => out.push(b),
                },
                StripState::Esc => {
                    self.state = match b {
                        b'[' => StripState::Csi,
                        b']' | b'P' | b'X' | b'^' | b'_' => StripState::Str,
                        // Intermediate bytes (e.g. ESC ( B): stay until the final byte.
                        0x20..=0x2f => StripState::Esc,
                        _ => StripState::Ground,
                    }
                }
                StripState::Csi => {
                    if (0x40..=0x7e).contains(&b) {
                        self.state = StripState::Ground;
                    } else if b == 0x1b {
                        self.state = StripState::Esc;
                    }
                }
                StripState::Str => match b {
                    0x07 => self.state = StripState::Ground,
                    0x1b => self.state = StripState::StrEsc,
                    _ => {}
                },
                StripState::StrEsc => {
                    self.state = if b == b'\\' { StripState::Ground } else { StripState::Str };
                }
            }
        }
        // Keep an incomplete trailing UTF-8 sequence for the next chunk.
        let valid_up_to = match std::str::from_utf8(&out) {
            Ok(_) => out.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => out.len(),
        };
        if valid_up_to < out.len() && out.len() - valid_up_to < 4 {
            self.carry = out.split_off(valid_up_to);
        }
        String::from_utf8_lossy(&out).into_owned()
    }
}

fn dev_url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\bhttps?://(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\]):(\d{1,5})\b(?:/[^\s<>]*)?")
            .expect("hardcoded regex is valid")
    })
}

/// Normalize a dev-server URL: wildcard hosts become `localhost`, trailing
/// punctuation is dropped. `None` if the port is invalid.
pub fn normalize_dev_url(url: &str) -> Option<String> {
    let url = trim_trailing(url);
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let (host, after) = if let Some(r) = rest.strip_prefix('[') {
        let (h, a) = r.split_once(']')?;
        (format!("[{h}]"), a)
    } else {
        let idx = rest.find(':')?;
        (rest[..idx].to_ascii_lowercase(), &rest[idx..])
    };
    let after = after.strip_prefix(':')?;
    let port_len = after.find(|c: char| !c.is_ascii_digit()).unwrap_or(after.len());
    let port: u16 = after[..port_len].parse().ok().filter(|p| *p > 0)?;
    let path = &after[port_len..];
    let host = match host.as_str() {
        "0.0.0.0" | "[::]" => "localhost".to_string(),
        _ => host,
    };
    Some(format!("{scheme}://{host}:{port}{path}"))
}

/// Append `text` to `buf`, letting each backspace erase the previous char
/// (line editors echo `\b \b` when the user corrects typed text).
fn apply_backspaces(buf: &mut String, text: &str) {
    for c in text.chars() {
        if c == '\x08' {
            buf.pop();
        } else {
            buf.push(c);
        }
    }
}

/// Finds local dev-server URLs in a PTY output stream, robust to escape
/// sequences and URLs split across reads. Each URL is reported once.
#[derive(Debug, Default)]
pub struct DevServerDetector {
    stripper: AnsiStripper,
    /// Unterminated tail of the previous chunk (may hold half a URL).
    pending: String,
    seen: HashSet<String>,
}

/// Longest tail kept between chunks.
const MAX_PENDING: usize = 4096;

impl DevServerDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed raw output; returns newly seen (normalized) URLs.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        let text = self.stripper.feed(bytes);
        if text.is_empty() {
            return Vec::new();
        }
        let mut buf = std::mem::take(&mut self.pending);
        apply_backspaces(&mut buf, &text);
        let mut found = Vec::new();
        let candidates = if buf.contains("://") { dev_url_re().find_iter(&buf).collect() } else { Vec::new() };
        for m in candidates {
            // A URL touching the end of the buffer may continue in the next read.
            if m.end() == buf.len() {
                break;
            }
            if let Some(url) = normalize_dev_url(m.as_str()) {
                if self.seen.insert(url.clone()) {
                    found.push(url);
                }
            }
        }
        // Keep the last (possibly incomplete) whitespace-delimited token.
        let tail_start = buf.rfind(char::is_whitespace).map_or(0, |i| i + 1);
        let tail = &buf[tail_start..];
        if tail.len() <= MAX_PENDING {
            self.pending = tail.to_string();
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(text: &str) -> Vec<(String, LinkTarget)> {
        let chars: Vec<char> = text.chars().collect();
        find_links(text)
            .into_iter()
            .map(|l| (chars[l.start..l.end].iter().collect(), l.target))
            .collect()
    }

    #[test]
    fn regexes_compile() {
        assert!(url_re().is_match("http://x.y"));
        assert!(path_re().is_match("a.rs"));
        assert!(dev_url_re().is_match("http://localhost:3000"));
    }

    #[test]
    fn urls() {
        let t = targets("see https://example.com/a?b=1#c, and (http://x.org/wiki/Foo_(bar)).");
        assert_eq!(t[0], ("https://example.com/a?b=1#c".into(), LinkTarget::Url("https://example.com/a?b=1#c".into())));
        assert_eq!(t[1].0, "http://x.org/wiki/Foo_(bar)");
        assert_eq!(targets("file:///tmp/a.txt")[0].1, LinkTarget::Url("file:///tmp/a.txt".into()));
        assert_eq!(targets("<https://a.b/c>")[0].0, "https://a.b/c");
        assert!(targets("http://").is_empty());
    }

    #[test]
    fn paths() {
        let p = |path: &str, line, col| LinkTarget::Path { path: path.into(), line, col };
        assert_eq!(targets("error at src/main.rs:12:5: oops")[0], ("src/main.rs:12:5".into(), p("src/main.rs", Some(12), Some(5))));
        assert_eq!(targets("./foo/bar.txt")[0].1, p("./foo/bar.txt", None, None));
        assert_eq!(targets("/usr/lib/x.so:3")[0].1, p("/usr/lib/x.so", Some(3), None));
        assert_eq!(targets("C:\\proj\\a.cpp(10,4): error")[0].1, p("C:\\proj\\a.cpp", Some(10), Some(4)));
        assert_eq!(targets("~/notes.md")[0].1, p("~/notes.md", None, None));
        assert_eq!(targets("main.rs.")[0].1, p("main.rs", None, None));
        assert_eq!(targets("ünïcödé/fïle.rs")[0].1, p("ünïcödé/fïle.rs", None, None));
        // Plain words and numbers are not links.
        assert!(targets("hello world 3.14 v1.2").is_empty());
        // URLs are not also reported as paths.
        assert_eq!(targets("http://a.com/b.rs").len(), 1);
    }

    #[test]
    fn link_at_uses_char_indices() {
        let text = "ééé https://x.io ééé";
        assert!(link_at(text, 2).is_none());
        let l = link_at(text, 4).unwrap();
        assert_eq!((l.start, l.end), (4, 16));
        assert!(link_at(text, 16).is_none());
    }

    #[test]
    fn resolve() {
        let cwd = Path::new("/w");
        let home = Path::new("/h");
        assert_eq!(resolve_path("a/b.rs", Some(cwd), Some(home)), Some(PathBuf::from("/w/a/b.rs")));
        assert_eq!(resolve_path("~/x.md", Some(cwd), Some(home)), Some(PathBuf::from("/h/x.md")));
        assert_eq!(resolve_path("a.rs", None, None), None);
        #[cfg(unix)]
        assert_eq!(resolve_path("/abs.rs", Some(cwd), None), Some(PathBuf::from("/abs.rs")));
        #[cfg(unix)]
        assert_eq!(file_url_to_path("file:///tmp/a%20b.txt"), Some(PathBuf::from("/tmp/a b.txt")));
        assert_eq!(file_url_to_path("https://x"), None);
    }

    #[test]
    fn stripper() {
        let mut s = AnsiStripper::default();
        assert_eq!(s.feed(b"\x1b[1;32mgreen\x1b[0m\r\n"), "green\n\n");
        assert_eq!(s.feed(b"\x1b]0;title\x07x\x1b]8;;http://a\x1b\\y"), "xy");
        // Sequence split across chunks.
        assert_eq!(s.feed(b"a\x1b[3"), "a");
        assert_eq!(s.feed(b"8;5;1mb"), "b");
        // UTF-8 split across chunks.
        let e = "é".as_bytes();
        assert_eq!(s.feed(&[b'x', e[0]]), "x");
        assert_eq!(s.feed(&[e[1], b'y']), "éy");
        assert_eq!(s.feed(b"\x1b(Bz\tq"), "z q");
        assert_eq!(s.feed(b"ab\x08c\x07"), "ab\x08c");
    }

    #[test]
    fn normalize() {
        assert_eq!(normalize_dev_url("http://0.0.0.0:3000/").as_deref(), Some("http://localhost:3000/"));
        assert_eq!(normalize_dev_url("HTTP://LocalHost:5173").as_deref(), Some("http://localhost:5173"));
        assert_eq!(normalize_dev_url("http://[::1]:8080/app,").as_deref(), Some("http://[::1]:8080/app"));
        assert_eq!(normalize_dev_url("http://[::]:8080").as_deref(), Some("http://localhost:8080"));
        assert_eq!(normalize_dev_url("http://127.0.0.1:99999"), None);
        assert_eq!(normalize_dev_url("http://localhost:0"), None);
    }

    #[test]
    fn dev_servers() {
        let mut d = DevServerDetector::new();
        let out = d.feed(b"  \x1b[32m\xe2\x9e\x9c\x1b[0m  Local:   \x1b[36mhttp://localhost:\x1b[1m5173\x1b[22m/\x1b[39m\n");
        assert_eq!(out, vec!["http://localhost:5173/".to_string()]);
        // Same URL again: not reported twice.
        assert!(d.feed(b"http://localhost:5173/\n").is_empty());
        // Split across reads (in the middle of the port).
        assert!(d.feed(b"ready on http://0.0.0.0:30").is_empty());
        assert_eq!(d.feed(b"00 ok\n"), vec!["http://localhost:3000".to_string()]);
        // Non-local URLs are ignored.
        assert!(d.feed(b"https://example.com:443/x\n").is_empty());
        assert_eq!(d.feed(b"http://127.0.0.1:8000.\n"), vec!["http://127.0.0.1:8000".to_string()]);
        // Too many port digits: not a URL.
        assert!(d.feed(b"http://localhost:300000 x\n").is_empty());
        // Typing with a correction (readline echoes "\b \b").
        assert!(d.feed(b"http://localhost:40").is_empty());
        assert!(d.feed(b"\x08 \x08").is_empty());
        assert_eq!(d.feed(b"1 \n"), vec!["http://localhost:41".to_string()]);
    }
}

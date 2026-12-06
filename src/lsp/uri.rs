//! `file:` URI ↔ filesystem path conversion.
//!
//! The Unix and Windows flavours are pure functions over strings/bytes so
//! both are unit-tested on every platform (the foreign flavour is compiled
//! for tests only); the two entry points pick the flavour of the platform we
//! run on. URIs are parsed with the `url`
//! crate. They are produced by a stricter encoder than `url`'s, though:
//! everything outside RFC 3986 "unreserved" is percent-encoded, because some
//! servers reject characters such as `[` (think `app/[slug]/page.tsx`).

use std::path::{Path, PathBuf};
use url::Url;

/// The `file:` URI for `path` (made absolute against the current directory
/// if necessary). `None` if the path cannot be expressed as one.
pub(crate) fn path_to_uri(path: &Path) -> Option<String> {
    let absolute = std::path::absolute(path).ok()?;
    #[cfg(windows)]
    {
        windows_path_to_uri(absolute.to_str()?)
    }
    #[cfg(not(windows))]
    {
        unix_path_to_uri(absolute.as_os_str().as_encoded_bytes())
    }
}

/// The local path a `file:` URI points to. `None` for other schemes, remote
/// hosts (on Unix) and malformed input.
pub(crate) fn uri_to_path(uri: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        uri_to_windows_path(uri).map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStringExt;
        uri_to_unix_path(uri).map(|bytes| PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
}

/// A key under which two spellings of the same path compare equal: on
/// Windows the verbatim prefix, separator style and letter case are
/// normalised; elsewhere paths are compared as they are.
pub(crate) fn path_key(path: &Path) -> String {
    normalize_key(&path.to_string_lossy(), cfg!(windows))
}

fn normalize_key(path: &str, windows: bool) -> String {
    if windows {
        strip_verbatim(path).replace('/', "\\").to_lowercase()
    } else {
        path.to_string()
    }
}

/// `\\?\C:\x` → `C:\x`, `\\?\UNC\server\share` → `\\server\share`.
fn strip_verbatim(path: &str) -> std::borrow::Cow<'_, str> {
    match path.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(unc) => format!(r"\\{unc}").into(),
            None => rest.into(),
        },
        None => path.into(),
    }
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// Percent-encode `bytes` into `out`, keeping unreserved characters and `/`.
fn encode_into(out: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in bytes {
        if is_unreserved(b) || b == b'/' {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[usize::from(b >> 4)] as char);
            out.push(HEX[usize::from(b & 0x0F)] as char);
        }
    }
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: Option<&u8>| b.and_then(|&b| (b as char).to_digit(16));
        match (bytes[i], hex(bytes.get(i + 1)), hex(bytes.get(i + 2))) {
            (b'%', Some(hi), Some(lo)) => {
                // Two hex digits always fit in a byte.
                out.push((hi * 16 + lo) as u8);
                i += 3;
            }
            (b, _, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

#[cfg(any(test, not(windows)))]
fn unix_path_to_uri(path: &[u8]) -> Option<String> {
    if path.first() != Some(&b'/') || path.contains(&0) {
        return None;
    }
    let mut uri = String::from("file://");
    encode_into(&mut uri, path);
    Some(uri)
}

#[cfg(any(test, windows))]
fn windows_path_to_uri(path: &str) -> Option<String> {
    let path = strip_verbatim(path).replace('\\', "/");
    if path.contains('\0') {
        return None;
    }
    let mut uri = String::from("file://");
    if let Some(unc) = path.strip_prefix("//") {
        // `\\server\share\dir` → `file://server/share/dir`
        let (host, rest) = unc.split_once('/').unwrap_or((unc, ""));
        let valid_host = !host.is_empty()
            && host.bytes().all(|b| is_unreserved(b) || b == b'$')
            && !matches!(host, "." | "?");
        if !valid_host {
            return None;
        }
        uri.push_str(host);
        uri.push('/');
        encode_into(&mut uri, rest.as_bytes());
        return Some(uri);
    }
    let bytes = path.as_bytes();
    let has_drive = bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes.get(2), None | Some(b'/'));
    if !has_drive {
        return None;
    }
    uri.push('/');
    uri.push_str(&path[..2]);
    if bytes.len() == 2 {
        uri.push('/');
    } else {
        encode_into(&mut uri, &bytes[2..]);
    }
    Some(uri)
}

/// Parse `uri`, accepting only the `file` scheme.
fn parse_file_url(uri: &str) -> Option<Url> {
    Url::parse(uri).ok().filter(|url| url.scheme() == "file")
}

/// The host of a `file:` URL, if it names another machine.
fn remote_host(url: &Url) -> Option<&str> {
    url.host_str()
        .filter(|h| !h.is_empty() && !h.eq_ignore_ascii_case("localhost"))
}

#[cfg(any(test, not(windows)))]
fn uri_to_unix_path(uri: &str) -> Option<Vec<u8>> {
    let url = parse_file_url(uri)?;
    if remote_host(&url).is_some() {
        return None;
    }
    let path = percent_decode(url.path());
    (path.first() == Some(&b'/') && !path.contains(&0)).then_some(path)
}

#[cfg(any(test, windows))]
fn uri_to_windows_path(uri: &str) -> Option<String> {
    // `file:////server/share` is another spelling of the UNC path
    // `file://server/share`; URL parsing would swallow the extra slashes.
    let unc_as_path = uri
        .get(..9)
        .filter(|prefix| prefix.eq_ignore_ascii_case("file:////"))
        .map(|_| &uri[9..]);
    let url = match unc_as_path {
        Some(rest) => parse_file_url(&format!("file://{rest}"))?,
        None => parse_file_url(uri)?,
    };
    let path = String::from_utf8(percent_decode(url.path())).ok()?;
    if path.contains('\0') {
        return None;
    }
    if let Some(host) = remote_host(&url) {
        return Some(format!(r"\\{host}{}", path.replace('/', "\\")));
    }
    // `/C:/dir`, `/c:/dir` or the legacy `/C|/dir`.
    let rest = path.strip_prefix('/')?;
    let bytes = rest.as_bytes();
    let has_drive = bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && matches!(bytes[1], b':' | b'|')
        && matches!(bytes.get(2), None | Some(b'/'));
    if !has_drive {
        return None;
    }
    let tail = if bytes.len() == 2 {
        "\\".to_string()
    } else {
        rest[2..].replace('/', "\\")
    };
    Some(format!("{}:{tail}", &rest[..1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }
    fn unix(uri: &str) -> Option<String> {
        uri_to_unix_path(uri).map(|b| String::from_utf8(b).unwrap())
    }
    fn windows(uri: &str) -> Option<String> {
        uri_to_windows_path(uri)
    }

    #[test]
    fn unix_paths_to_uris() {
        let uri = |p: &str| unix_path_to_uri(p.as_bytes());
        assert_eq!(uri("/home/u/a.rs").as_deref(), Some("file:///home/u/a.rs"));
        assert_eq!(uri("/").as_deref(), Some("file:///"));
        assert_eq!(
            uri("/x y/ä#?%.rs").as_deref(),
            Some("file:///x%20y/%C3%A4%23%3F%25.rs")
        );
        assert_eq!(
            uri("/app/[slug]/c++/a:b").as_deref(),
            Some("file:///app/%5Bslug%5D/c%2B%2B/a%3Ab")
        );
        assert_eq!(
            uri("/漢字/😀").as_deref(),
            Some("file:///%E6%BC%A2%E5%AD%97/%F0%9F%98%80")
        );
        assert_eq!(uri("relative/a.rs"), None);
        assert_eq!(uri(""), None);
        // Not valid UTF-8, still a valid Unix path.
        assert_eq!(
            unix_path_to_uri(b"/a\xFFb").as_deref(),
            Some("file:///a%FFb")
        );
    }

    #[test]
    fn uris_to_unix_paths() {
        assert_eq!(unix("file:///home/u/a.rs").as_deref(), Some("/home/u/a.rs"));
        assert_eq!(
            unix("file:///x%20y/%C3%A4%23%3F%25.rs").as_deref(),
            Some("/x y/ä#?%.rs")
        );
        assert_eq!(
            unix("file://localhost/etc/hosts").as_deref(),
            Some("/etc/hosts")
        );
        assert_eq!(
            unix("file:///app/[slug]/page.tsx").as_deref(),
            Some("/app/[slug]/page.tsx")
        );
        assert_eq!(unix("file:///a%2Fb").as_deref(), Some("/a/b"));
        assert_eq!(
            unix("file:///bad%zzescape%2").as_deref(),
            Some("/bad%zzescape%2")
        );
        assert_eq!(unix("file:///"), Some("/".into()));
        assert_eq!(unix("file://server/share/x"), None);
        assert_eq!(unix("file:///a%00b"), None);
        assert_eq!(unix("https://example.com/a.rs"), None);
        assert_eq!(unix("untitled:Untitled-1"), None);
        // Raw bytes survive.
        assert_eq!(uri_to_unix_path("file:///a%FFb"), Some(b"/a\xFFb".to_vec()));
        assert_eq!(unix("not a uri"), None);
        assert_eq!(unix(""), None);
    }

    #[test]
    fn windows_paths_to_uris() {
        let uri = windows_path_to_uri;
        assert_eq!(uri(r"C:\x y").as_deref(), Some("file:///C:/x%20y"));
        assert_eq!(
            uri(r"C:\Users\me\src\main.rs").as_deref(),
            Some("file:///C:/Users/me/src/main.rs")
        );
        assert_eq!(
            uri(r"c:\a#b\ü.rs").as_deref(),
            Some("file:///c:/a%23b/%C3%BC.rs")
        );
        assert_eq!(
            uri("D:/mixed\\seps/a.ts").as_deref(),
            Some("file:///D:/mixed/seps/a.ts")
        );
        assert_eq!(uri(r"C:\").as_deref(), Some("file:///C:/"));
        assert_eq!(uri("C:").as_deref(), Some("file:///C:/"));
        // Verbatim paths, as produced by `canonicalize`.
        assert_eq!(
            uri(r"\\?\C:\x y\a.rs").as_deref(),
            Some("file:///C:/x%20y/a.rs")
        );
        assert_eq!(
            uri(r"\\?\UNC\server\share\a.rs").as_deref(),
            Some("file://server/share/a.rs")
        );
        // UNC.
        assert_eq!(
            uri(r"\\server\share\dir\a b.rs").as_deref(),
            Some("file://server/share/dir/a%20b.rs")
        );
        assert_eq!(
            uri(r"\\wsl$\Ubuntu\home").as_deref(),
            Some("file://wsl$/Ubuntu/home")
        );
        // Not expressible.
        assert_eq!(uri(r"relative\a.rs"), None);
        assert_eq!(uri(r"\rooted\a.rs"), None);
        assert_eq!(uri(r"C:relative"), None);
        assert_eq!(uri(r"\\.\pipe\x"), None);
        assert_eq!(uri(r"\\"), None);
        assert_eq!(uri(""), None);
    }

    #[test]
    fn uris_to_windows_paths() {
        assert_eq!(windows("file:///C:/x%20y").as_deref(), Some(r"C:\x y"));
        assert_eq!(
            windows("file:///C:/Users/me/a.rs").as_deref(),
            Some(r"C:\Users\me\a.rs")
        );
        // VS Code style: lower-case drive, encoded colon.
        assert_eq!(
            windows("file:///c%3A/Users/me/a.rs").as_deref(),
            Some(r"c:\Users\me\a.rs")
        );
        assert_eq!(
            windows("file:///C|/dir/a.rs").as_deref(),
            Some(r"C:\dir\a.rs")
        );
        assert_eq!(windows("file:///C:/").as_deref(), Some(r"C:\"));
        assert_eq!(windows("file:///C:").as_deref(), Some(r"C:\"));
        assert_eq!(
            windows("file://localhost/C:/a.rs").as_deref(),
            Some(r"C:\a.rs")
        );
        assert_eq!(
            windows("file:///D:/a%23b/%C3%BC.rs").as_deref(),
            Some(r"D:\a#b\ü.rs")
        );
        assert_eq!(
            windows("file://server/share/dir/a%20b.rs").as_deref(),
            Some(r"\\server\share\dir\a b.rs")
        );
        assert_eq!(
            windows("file:////server/share/a.rs").as_deref(),
            Some(r"\\server\share\a.rs")
        );
        assert_eq!(
            windows("FILE:////Server/share/a%20b").as_deref(),
            Some(r"\\server\share\a b")
        );
        assert_eq!(windows("file:////"), None);
        assert_eq!(windows("file:///é"), None);
        assert_eq!(windows("not a uri"), None);
        assert_eq!(windows(""), None);
        assert_eq!(windows("file:///usr/lib/x"), None);
        assert_eq!(windows("file:///"), None);
        assert_eq!(windows("file:///C:/a%00b"), None);
        assert_eq!(windows("file:///C:/%FF"), None);
        assert_eq!(windows("https://example.com/C:/a.rs"), None);
    }

    #[test]
    fn windows_round_trips() {
        for path in [
            r"C:\x y\a.rs",
            r"C:\",
            r"d:\Ünï cödé\[id]\100%\a+b.tsx",
            r"\\server\share\dir\file.go",
            r"\\wsl$\Ubuntu\home\me\a.py",
        ] {
            let uri = windows_path_to_uri(path).unwrap();
            assert_eq!(windows(&uri).as_deref(), Some(path), "{uri}");
        }
    }

    #[test]
    fn keys_ignore_windows_spelling_differences() {
        let key = |p: &str| normalize_key(p, true);
        assert_eq!(key(r"\\?\C:\Users\Me\A.rs"), key("c:/users/me/a.rs"));
        assert_eq!(key(r"\\?\UNC\Server\Share\a"), key(r"\\server\share\a"));
        assert_ne!(key(r"C:\a"), key(r"D:\a"));
        // Elsewhere paths are case-sensitive and taken literally.
        assert_ne!(normalize_key("/a/B", false), normalize_key("/a/b", false));
        assert_eq!(normalize_key(r"/a\b", false), r"/a\b");
    }

    #[cfg(unix)]
    #[test]
    fn platform_entry_points_unix() {
        use std::os::unix::ffi::OsStrExt;
        let odd = Path::new(std::ffi::OsStr::from_bytes(
            b"/tmp/\xFF odd/[x] 100%/\xE6\xBC\xA2.rs",
        ));
        for path in [Path::new("/home/me/x y/a#b.rs"), Path::new("/"), odd] {
            let uri = path_to_uri(path).unwrap();
            assert_eq!(uri_to_path(&uri).as_deref(), Some(path), "{uri}");
            // Agree with the `url` crate in both directions.
            assert_eq!(url(&uri).to_file_path().unwrap(), path);
            let theirs = Url::from_file_path(path).unwrap();
            assert_eq!(uri_to_path(theirs.as_str()).as_deref(), Some(path));
        }
        // Relative paths are resolved against the current directory.
        let cwd = std::env::current_dir().unwrap();
        let uri = path_to_uri(Path::new("some/file.rs")).unwrap();
        assert_eq!(uri_to_path(&uri), Some(cwd.join("some/file.rs")));
        assert_eq!(uri_to_path("file://remote/share/a.rs"), None);
        assert_eq!(uri_to_path("not a uri"), None);
        assert_eq!(path_key(Path::new("/A/b")), "/A/b");
    }

    #[cfg(windows)]
    #[test]
    fn platform_entry_points_windows() {
        for path in [
            r"C:\Users\me\x y\a#b.rs",
            r"C:\",
            r"\\server\share\[id]\a.rs",
        ] {
            let path = Path::new(path);
            let uri = path_to_uri(path).unwrap();
            assert_eq!(uri_to_path(&uri).as_deref(), Some(path), "{uri}");
            assert_eq!(url(&uri).to_file_path().unwrap(), path);
            let theirs = Url::from_file_path(path).unwrap();
            assert_eq!(uri_to_path(theirs.as_str()).as_deref(), Some(path));
        }
        assert_eq!(
            path_to_uri(Path::new(r"\\?\C:\x y\a.rs")).as_deref(),
            Some("file:///C:/x%20y/a.rs")
        );
        assert_eq!(
            uri_to_path("file:///c%3A/x%20y/a.rs"),
            Some(PathBuf::from(r"c:\x y\a.rs"))
        );
        assert_eq!(
            path_key(Path::new(r"\\?\C:\X\a.rs")),
            path_key(Path::new("c:/x/A.RS"))
        );
        assert_eq!(uri_to_path("not a uri"), None);
    }
}

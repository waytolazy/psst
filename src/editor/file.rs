//! File classification, decoding/encoding (BOM, UTF-16, line endings),
//! background loading and saving.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Files up to this size are read synchronously in `EditorPane::open`.
pub const SYNC_READ_LIMIT: u64 = 1024 * 1024;
/// Larger files open read-only without highlighting.
pub const READ_ONLY_LIMIT: u64 = 5 * 1024 * 1024;
/// Larger files are not opened at all.
pub const TOO_LARGE_LIMIT: u64 = 50 * 1024 * 1024;
/// How many leading bytes are inspected for NUL bytes.
const BINARY_SNIFF: usize = 8 * 1024;

/// Non-text kinds recognized by extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Pdf,
    Audio,
    Video,
    Archive,
}

impl MediaKind {
    pub fn label(self) -> &'static str {
        match self {
            MediaKind::Image => "Image",
            MediaKind::Pdf => "PDF document",
            MediaKind::Audio => "Audio file",
            MediaKind::Video => "Video file",
            MediaKind::Archive => "Archive",
        }
    }
}

/// Classify by extension.
pub fn media_kind(path: &Path) -> Option<MediaKind> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    Some(match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" => MediaKind::Image,
        "pdf" => MediaKind::Pdf,
        "mp3" | "wav" | "flac" | "ogg" | "oga" | "m4a" | "aac" | "opus" | "aiff" | "wma" => MediaKind::Audio,
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v" | "wmv" | "flv" | "mpg" | "mpeg" => MediaKind::Video,
        "zip" | "gz" | "tgz" | "xz" | "bz2" | "7z" | "rar" | "zst" | "tar" | "jar" | "dmg" | "iso" => {
            MediaKind::Archive
        }
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// Invalid UTF-8 shown with replacement characters (read-only).
    Lossy,
}

impl Encoding {
    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Bom => "UTF-8 with BOM",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
            Encoding::Lossy => "Unknown encoding",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
}

impl LineEnding {
    pub fn label(self) -> &'static str {
        match self {
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CRLF",
        }
    }
    /// Platform default for new files.
    pub fn native() -> Self {
        if cfg!(windows) {
            LineEnding::CrLf
        } else {
            LineEnding::Lf
        }
    }
}

/// A decoded text file: LF-normalized text plus what's needed to write it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub text: String,
    pub encoding: Encoding,
    pub eol: LineEnding,
    /// Both CRLF and bare LF were present (saving normalizes to `eol`).
    pub mixed_eol: bool,
}

/// NUL bytes in the first 8 KB mean binary (UTF-16 with a BOM is text).
pub fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    bytes[..bytes.len().min(BINARY_SNIFF)].contains(&0)
}

/// Count CRLF and lone-LF line endings and normalize CRLF to LF.
fn normalize_eol(s: String) -> (String, LineEnding, bool) {
    let crlf = s.matches("\r\n").count();
    let lf = s.bytes().filter(|b| *b == b'\n').count() - crlf;
    let eol = if crlf > lf { LineEnding::CrLf } else if lf == 0 && crlf == 0 { LineEnding::native() } else { LineEnding::Lf };
    let text = if crlf > 0 { s.replace("\r\n", "\n") } else { s };
    (text, eol, crlf > 0 && lf > 0)
}

fn decode_utf16(bytes: &[u8], le: bool) -> (String, bool) {
    let units = bytes.chunks(2).map(|c| match (c, le) {
        ([a, b], true) => u16::from_le_bytes([*a, *b]),
        ([a, b], false) => u16::from_be_bytes([*a, *b]),
        _ => 0xFFFD,
    });
    let mut lossy = bytes.len() % 2 != 0;
    let s = char::decode_utf16(units)
        .map(|r| {
            r.unwrap_or_else(|_| {
                lossy = true;
                char::REPLACEMENT_CHARACTER
            })
        })
        .collect();
    (s, lossy)
}

/// Decode file bytes (BOM / UTF-16 / lossy fallback) and normalize line endings.
pub fn decode(bytes: &[u8]) -> Decoded {
    let (s, encoding) = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        match std::str::from_utf8(rest) {
            Ok(s) => (s.to_string(), Encoding::Utf8Bom),
            Err(_) => (String::from_utf8_lossy(rest).into_owned(), Encoding::Lossy),
        }
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (s, lossy) = decode_utf16(rest, true);
        (s, if lossy { Encoding::Lossy } else { Encoding::Utf16Le })
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (s, lossy) = decode_utf16(rest, false);
        (s, if lossy { Encoding::Lossy } else { Encoding::Utf16Be })
    } else {
        match std::str::from_utf8(bytes) {
            Ok(s) => (s.to_string(), Encoding::Utf8),
            Err(_) => (String::from_utf8_lossy(bytes).into_owned(), Encoding::Lossy),
        }
    };
    let (text, eol, mixed_eol) = normalize_eol(s);
    Decoded { text, encoding, eol, mixed_eol }
}

/// Encode LF-normalized `text` for disk.
pub fn encode(text: &str, encoding: Encoding, eol: LineEnding) -> Vec<u8> {
    let text: std::borrow::Cow<str> = match eol {
        LineEnding::Lf => text.into(),
        LineEnding::CrLf => text.replace('\n', "\r\n").into(),
    };
    match encoding {
        Encoding::Utf8 | Encoding::Lossy => text.as_bytes().to_vec(),
        Encoding::Utf8Bom => {
            let mut v = vec![0xEF, 0xBB, 0xBF];
            v.extend_from_slice(text.as_bytes());
            v
        }
        Encoding::Utf16Le => {
            let mut v = vec![0xFF, 0xFE];
            v.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            v
        }
        Encoding::Utf16Be => {
            let mut v = vec![0xFE, 0xFF];
            v.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
            v
        }
    }
}

/// Result of loading a file's contents.
#[derive(Debug)]
pub enum Loaded {
    Text { decoded: Decoded, size: u64, fingerprint: Option<Fingerprint> },
    Binary { size: u64 },
    TooLarge { size: u64 },
}

/// Classify and decode file bytes.
pub fn classify(bytes: Vec<u8>, fingerprint: Option<Fingerprint>) -> Loaded {
    let size = bytes.len() as u64;
    if looks_binary(&bytes) {
        return Loaded::Binary { size };
    }
    Loaded::Text { decoded: decode(&bytes), size, fingerprint }
}

/// Read and classify a file (blocking; use from a background thread for big files).
pub fn load(path: &Path) -> std::io::Result<Loaded> {
    let fp = fingerprint(path).ok();
    let mut f = std::fs::File::open(path)?;
    let size = f.metadata()?.len();
    if size > TOO_LARGE_LIMIT {
        return Ok(Loaded::TooLarge { size });
    }
    let mut bytes = Vec::with_capacity(size as usize);
    f.read_to_end(&mut bytes)?;
    Ok(classify(bytes, fp))
}

/// Load on a background thread; `on_done` runs after the result was sent.
pub fn load_async(
    path: PathBuf,
    on_done: impl FnOnce() + Send + 'static,
) -> std::sync::mpsc::Receiver<std::io::Result<Loaded>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("editor-load".into()).spawn(move || {
        let r = load(&path);
        if tx.send(r).is_ok() {
            on_done();
        }
    });
    if let Err(e) = spawned {
        log::error!("cannot spawn loader thread: {e}");
    }
    rx
}

/// Cheap identity of a file's on-disk state for change detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub mtime: Option<SystemTime>,
    pub len: u64,
}

pub fn fingerprint(path: &Path) -> std::io::Result<Fingerprint> {
    let m = std::fs::metadata(path)?;
    Ok(Fingerprint { mtime: m.modified().ok(), len: m.len() })
}

/// Whether `path` can be replaced through a temp file and rename without
/// losing anything: a plain file with a single link (unix only; elsewhere
/// ACLs, attributes and streams make in-place the safe choice).
#[cfg(unix)]
fn can_replace_atomically(path: &Path) -> Option<std::fs::Metadata> {
    use std::os::unix::fs::MetadataExt;
    let link = std::fs::symlink_metadata(path).ok()?;
    (link.is_file() && link.nlink() == 1).then_some(link)
}

/// Write through a sibling temp file, then rename it over `path`, so a failed
/// or interrupted write leaves the original untouched. `fill` writes the data.
#[cfg(unix)]
fn replace_atomically(
    path: &Path,
    meta: &std::fs::Metadata,
    fill: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.psst-save-{}", std::process::id()));
    let result = (|| {
        use std::os::unix::fs::MetadataExt;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        // A file we cannot recreate with the same owner must be written in place.
        let mine = f.metadata()?;
        if mine.uid() != meta.uid() || mine.gid() != meta.gid() {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        fill(&mut f)?;
        f.set_permissions(meta.permissions())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Write `bytes` to `path`. Plain files are replaced atomically (temp file +
/// rename) so a full disk or crash cannot destroy the old content; symlinks,
/// hard-linked files and other platforms are written in place, which keeps
/// links and ownership. Creates the file (and parents) if missing.
pub fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Some(meta) = can_replace_atomically(path) {
        // If the directory is not writable the temp file fails; fall through to in-place.
        match replace_atomically(path, &meta, |f| f.write_all(bytes)) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {}
            Err(e) => return Err(e),
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true);
    if path.exists() {
        // Without `create`, Windows opens with TRUNCATE_EXISTING, which (unlike
        // CREATE_ALWAYS) also works for hidden files.
        opts.truncate(true);
    } else {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        opts.create(true).truncate(true);
    }
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    f.flush()
}

/// Human-readable byte size.
pub fn human_size(n: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", UNITS[i])
    } else {
        format!("{v:.0} {}", UNITS[i])
    }
}

/// `path` after renaming `from` to `to` (also when `from` is a parent directory).
pub fn renamed_path(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    if path == from {
        return Some(to.to_path_buf());
    }
    path.strip_prefix(from).ok().map(|rest| to.join(rest))
}

/// `path` is `deleted` or inside it.
pub fn is_affected_by_delete(path: &Path, deleted: &Path) -> bool {
    path == deleted || path.starts_with(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(bytes: &[u8]) {
        let d = decode(bytes);
        assert_eq!(encode(&d.text, d.encoding, d.eol), bytes, "{d:?}");
    }

    #[test]
    fn line_endings_and_bom_roundtrip() {
        roundtrip(b"a\nb\n");
        roundtrip(b"a\nb");
        roundtrip(b"a\r\nb\r\n");
        roundtrip(b"a\r\nb");
        roundtrip(b"\xEF\xBB\xBFhi\r\nthere\r\n");
        roundtrip(b"\xEF\xBB\xBF");
        roundtrip(b"");
        roundtrip("ünïcödé\r\n😀".as_bytes());
        // Lone CR is preserved.
        roundtrip(b"a\rb\n");
        let d = decode(b"a\r\nb\r\n");
        assert_eq!(d.text, "a\nb\n");
        assert_eq!(d.eol, LineEnding::CrLf);
        assert!(!d.mixed_eol);
        let d = decode(b"\xEF\xBB\xBFx");
        assert_eq!(d.encoding, Encoding::Utf8Bom);
        assert_eq!(d.text, "x");
    }

    #[test]
    fn mixed_line_endings() {
        let d = decode(b"a\r\nb\nc\r\n");
        assert_eq!(d.eol, LineEnding::CrLf);
        assert!(d.mixed_eol);
        assert_eq!(d.text, "a\nb\nc\n");
        assert_eq!(encode(&d.text, d.encoding, d.eol), b"a\r\nb\r\nc\r\n");
        let d = decode(b"a\nb\nc\r\n");
        assert_eq!(d.eol, LineEnding::Lf);
    }

    #[test]
    fn no_newlines_uses_native() {
        assert_eq!(decode(b"abc").eol, LineEnding::native());
    }

    #[test]
    fn utf16() {
        let mut le = vec![0xFF, 0xFE];
        le.extend("hé\r\n😀".encode_utf16().flat_map(u16::to_le_bytes));
        let d = decode(&le);
        assert_eq!(d.encoding, Encoding::Utf16Le);
        assert_eq!(d.text, "hé\n😀");
        assert_eq!(encode(&d.text, d.encoding, d.eol), le);
        assert!(!looks_binary(&le));

        let mut be = vec![0xFE, 0xFF];
        be.extend("x\ny".encode_utf16().flat_map(u16::to_be_bytes));
        let d = decode(&be);
        assert_eq!(d.encoding, Encoding::Utf16Be);
        assert_eq!(encode(&d.text, d.encoding, d.eol), be);

        // Odd length / unpaired surrogate → lossy.
        assert_eq!(decode(&[0xFF, 0xFE, 0x41]).encoding, Encoding::Lossy);
        assert_eq!(decode(&[0xFF, 0xFE, 0x00, 0xD8, 0x41, 0x00]).encoding, Encoding::Lossy);
    }

    #[test]
    fn invalid_utf8_is_lossy() {
        let d = decode(b"ok \xFF\xFE bad");
        assert_eq!(d.encoding, Encoding::Lossy);
        assert!(d.text.contains('\u{FFFD}'));
        assert_eq!(decode(b"\xEF\xBB\xBF\xFF").encoding, Encoding::Lossy);
    }

    #[test]
    fn binary_detection() {
        assert!(looks_binary(b"abc\0def"));
        assert!(!looks_binary(b"plain text"));
        assert!(!looks_binary(b""));
        let mut late = vec![b'a'; 9000];
        late.push(0);
        assert!(!looks_binary(&late));
        assert!(matches!(classify(b"\x89PNG\r\n\x1a\n\0\0".to_vec(), None), Loaded::Binary { size: 10 }));
        assert!(matches!(classify(b"text".to_vec(), None), Loaded::Text { size: 4, .. }));
    }

    #[test]
    fn media_kinds() {
        assert_eq!(media_kind(Path::new("a.PNG")), Some(MediaKind::Image));
        assert_eq!(media_kind(Path::new("a.pdf")), Some(MediaKind::Pdf));
        assert_eq!(media_kind(Path::new("a.mp3")), Some(MediaKind::Audio));
        assert_eq!(media_kind(Path::new("a.mov")), Some(MediaKind::Video));
        assert_eq!(media_kind(Path::new("a.rs")), None);
        assert_eq!(media_kind(Path::new("Makefile")), None);
        assert_eq!(media_kind(Path::new("a.svg")), None);
    }

    #[test]
    fn write_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub").join("f.txt");
        write_file(&p, b"one\r\ntwo").unwrap();
        match load(&p).unwrap() {
            Loaded::Text { decoded, size, fingerprint } => {
                assert_eq!(decoded.text, "one\ntwo");
                assert_eq!(decoded.eol, LineEnding::CrLf);
                assert_eq!(size, 8);
                assert_eq!(fingerprint.unwrap().len, 8);
            }
            other => panic!("{other:?}"),
        }
        // Overwrite with shorter content truncates.
        write_file(&p, b"x").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"x");
        assert!(load(&dir.path().join("missing")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn failed_write_keeps_original_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.txt");
        std::fs::write(&p, "precious").unwrap();
        let meta = can_replace_atomically(&p).unwrap();
        let r = replace_atomically(&p, &meta, |f| {
            f.write_all(b"par")?;
            Err(std::io::Error::other("disk full"))
        });
        assert!(r.is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"precious");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn write_leaves_no_temp_and_keeps_links() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.txt");
        std::fs::write(&p, "a").unwrap();
        write_file(&p, b"b").unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        // Symlink: target is updated, link survives.
        let link = dir.path().join("l");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        write_file(&link, b"c").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&p).unwrap(), b"c");
        // Hard link: both names see the new content.
        let hard = dir.path().join("h");
        std::fs::hard_link(&p, &hard).unwrap();
        write_file(&p, b"d").unwrap();
        assert_eq!(std::fs::read(&hard).unwrap(), b"d");
    }

    #[cfg(unix)]
    #[test]
    fn write_keeps_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("script.sh");
        std::fs::write(&p, "a").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o751)).unwrap();
        write_file(&p, b"b").unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o751);
    }

    #[test]
    fn async_load() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.txt");
        std::fs::write(&p, "hello").unwrap();
        let rx = load_async(p, || {});
        let r = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap().unwrap();
        assert!(matches!(r, Loaded::Text { .. }));
    }

    #[test]
    fn sizes_and_paths() {
        assert_eq!(human_size(10), "10 B");
        assert_eq!(human_size(2048), "2.0 KB");
        assert_eq!(human_size(50 * 1024 * 1024), "50 MB");
        let p = Path::new("/a/b/c.rs");
        assert_eq!(renamed_path(p, Path::new("/a/b/c.rs"), Path::new("/a/d.rs")), Some(PathBuf::from("/a/d.rs")));
        assert_eq!(renamed_path(p, Path::new("/a/b"), Path::new("/a/x")), Some(PathBuf::from("/a/x/c.rs")));
        assert_eq!(renamed_path(p, Path::new("/a/bb"), Path::new("/a/x")), None);
        assert!(is_affected_by_delete(p, Path::new("/a")));
        assert!(!is_affected_by_delete(p, Path::new("/a/bc")));
    }
}

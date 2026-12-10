//! File-system operations behind the explorer (create, rename, move,
//! duplicate, delete) and file-name validation.
//!
//! Everything here is synchronous and UI-free. The explorer runs these on a
//! background thread and never on the UI thread.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Why a proposed file name was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameError {
    Empty,
    /// Contains `/` or `\`.
    Separator,
    /// `.` or `..`.
    DotName,
    /// A character that the file system does not allow.
    InvalidChar(char),
    /// A device name reserved by Windows (`CON`, `NUL`, `COM1`…).
    Reserved(String),
    /// Windows does not allow names that end with a dot or a space.
    TrailingDotOrSpace,
    TooLong,
    /// Another entry with this name already exists in the folder.
    Exists(String),
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NameError::Empty => write!(f, "A name must be provided."),
            NameError::Separator => write!(f, "A name cannot contain / or \\."),
            NameError::DotName => write!(f, "This name is reserved by the file system."),
            NameError::InvalidChar(c) if c.is_control() => write!(f, "A name cannot contain control characters."),
            NameError::InvalidChar(c) => write!(f, "A name cannot contain the character {c}"),
            NameError::Reserved(n) => write!(f, "{n} is a name reserved by Windows."),
            NameError::TrailingDotOrSpace => write!(f, "A name cannot end with a dot or a space."),
            NameError::TooLong => write!(f, "This name is too long."),
            NameError::Exists(n) => write!(f, "{n} already exists in this folder."),
        }
    }
}

/// Longest file name (in bytes of UTF-8, or UTF-16 units on Windows) that
/// common file systems accept.
const MAX_NAME_LEN: usize = 255;

/// Whether the Windows naming rules apply on this platform.
pub fn windows_rules() -> bool {
    cfg!(windows)
}

/// Whether file names that differ only by case clash on this platform's
/// default file system.
pub fn case_insensitive_fs() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// Check that `name` can be used as a single file or folder name.
///
/// `windows` turns on the stricter Windows rules (reserved characters and
/// device names, no trailing dot or space). Clashes with existing entries are
/// checked separately with [`find_clash`].
pub fn validate_name(name: &str, windows: bool) -> Result<(), NameError> {
    if name.trim().is_empty() {
        return Err(NameError::Empty);
    }
    if name.contains(['/', '\\']) {
        return Err(NameError::Separator);
    }
    if name == "." || name == ".." {
        return Err(NameError::DotName);
    }
    if name.contains('\0') {
        return Err(NameError::InvalidChar('\0'));
    }
    if windows {
        if let Some(c) = name.chars().find(|c| c.is_control() || "<>:\"|?*".contains(*c)) {
            return Err(NameError::InvalidChar(c));
        }
        if name.ends_with(['.', ' ']) {
            return Err(NameError::TrailingDotOrSpace);
        }
        if is_windows_reserved(name) {
            return Err(NameError::Reserved(name.to_string()));
        }
        if name.encode_utf16().count() > MAX_NAME_LEN {
            return Err(NameError::TooLong);
        }
    } else if name.len() > MAX_NAME_LEN {
        return Err(NameError::TooLong);
    }
    Ok(())
}

/// Windows device names are reserved with any extension and in any case:
/// `nul`, `NUL.txt` and `Com1.tar.gz` are all invalid.
fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        _ => {
            let digit = |rest: &str| matches!(rest, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³");
            upper.strip_prefix("COM").is_some_and(digit) || upper.strip_prefix("LPT").is_some_and(digit)
        }
    }
}

/// Whether two names refer to the same directory entry on a file system with
/// the given case sensitivity.
pub fn names_equal(a: &str, b: &str, case_insensitive: bool) -> bool {
    if case_insensitive {
        a == b || a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// Find an existing sibling that `name` would clash with.
///
/// `renaming` is the current name of the entry being renamed, if any: an
/// entry never clashes with itself, which allows case-only renames
/// (`readme.md` to `README.md`) on case-insensitive file systems.
pub fn find_clash<'a>(
    name: &str,
    siblings: impl IntoIterator<Item = &'a str>,
    renaming: Option<&str>,
    case_insensitive: bool,
) -> Option<&'a str> {
    siblings
        .into_iter()
        .find(|s| names_equal(s, name, case_insensitive) && renaming.is_none_or(|own| *s != own))
}

/// True if something (file, folder or dangling symlink) exists at `path`.
pub fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn already_exists(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, format!("{} already exists", display_name(path)))
}

/// The final component of `path` for messages, falling back to the whole path.
pub fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Create an empty file `name` in `parent`. Fails if the name is taken.
pub fn create_file(parent: &Path, name: &str) -> io::Result<PathBuf> {
    let path = parent.join(name);
    fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    Ok(path)
}

/// Create a folder `name` in `parent`. Fails if the name is taken.
pub fn create_dir(parent: &Path, name: &str) -> io::Result<PathBuf> {
    let path = parent.join(name);
    fs::create_dir(&path)?;
    Ok(path)
}

/// Whether `a` and `b` are two spellings of the same directory entry, which
/// is the case for a case-only rename on a case-insensitive file system.
fn same_entry(a: &Path, b: &Path) -> bool {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    a.parent() == b.parent() && name(a) == name(b) && same_inode(a, b)
}

#[cfg(unix)]
fn same_inode(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (a.symlink_metadata(), b.symlink_metadata()) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

/// Without inode numbers, go by the names alone: on Windows two names in one
/// folder that differ only by case are the same entry.
#[cfg(not(unix))]
fn same_inode(_a: &Path, _b: &Path) -> bool {
    true
}

/// Rename `from` to `new_name` within its folder and return the new path.
/// Never overwrites: fails with `AlreadyExists` if the name is taken.
pub fn rename(from: &Path, new_name: &str) -> io::Result<PathBuf> {
    let parent = from
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cannot rename a file system root"))?;
    let to = parent.join(new_name);
    if to == from {
        return Ok(to);
    }
    if exists(&to) && !same_entry(from, &to) {
        return Err(already_exists(&to));
    }
    fs::rename(from, &to)?;
    Ok(to)
}

/// Why a move was refused.
#[derive(Debug)]
pub enum MoveError {
    /// The destination is the source itself or lies inside it.
    IntoItself,
    /// Something with the same name is already in the destination folder.
    Exists(PathBuf),
    /// The existing destination contains the source, so replacing it would
    /// dispose of the source too.
    ContainsSource(PathBuf),
    Io(io::Error),
}

impl fmt::Display for MoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MoveError::IntoItself => write!(f, "a folder cannot be moved into itself"),
            MoveError::Exists(p) => write!(f, "{} already exists in the destination", display_name(p)),
            MoveError::ContainsSource(p) => write!(f, "{} contains the item being moved", display_name(p)),
            MoveError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<io::Error> for MoveError {
    fn from(e: io::Error) -> Self {
        MoveError::Io(e)
    }
}

/// Whether `dest_dir` is `src` or lies inside `src`, resolving symlinks and
/// `..` where possible.
pub fn is_inside(dest_dir: &Path, src: &Path) -> bool {
    if dest_dir.starts_with(src) {
        return true;
    }
    match (dest_dir.canonicalize(), src.canonicalize()) {
        (Ok(d), Ok(s)) => d.starts_with(s),
        _ => false,
    }
}

/// Gets rid of existing paths in a recoverable way; normally
/// [`move_to_trash`]. A parameter so tests need not fill the real trash.
pub type Disposer<'a> = &'a dyn Fn(&[PathBuf]) -> Result<(), String>;

/// Move `src` into the folder `dest_dir`, keeping its name.
///
/// Returns `Ok(None)` if `src` already is in `dest_dir` (nothing to do),
/// otherwise the new path. If the name is taken the move fails with
/// [`MoveError::Exists`], unless `replace` is given, in which case the
/// existing entry is disposed of with it first. Falls back to copy and delete
/// when the destination is on another volume.
pub fn move_into(src: &Path, dest_dir: &Path, replace: Option<Disposer<'_>>) -> Result<Option<PathBuf>, MoveError> {
    let name = src
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cannot move a file system root"))?;
    let is_real_dir = src.symlink_metadata().map(|m| m.is_dir())?;
    if is_real_dir && is_inside(dest_dir, src) {
        return Err(MoveError::IntoItself);
    }
    let target = dest_dir.join(name);
    if target == src || src.parent().is_some_and(|p| same_dir(p, dest_dir)) {
        return Ok(None);
    }
    if exists(&target) {
        if is_inside(src, &target) {
            return Err(MoveError::ContainsSource(target));
        }
        let Some(dispose) = replace else {
            return Err(MoveError::Exists(target));
        };
        dispose(std::slice::from_ref(&target))
            .map_err(|e| io::Error::other(format!("could not replace {}: {e}", display_name(&target))))?;
    }
    match fs::rename(src, &target) {
        Ok(()) => Ok(Some(target)),
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            if let Err(e) = copy_recursive(src, &target) {
                // Do not leave a half-copied tree behind.
                let _ = delete_permanently(&target);
                return Err(e.into());
            }
            delete_permanently(src)?;
            Ok(Some(target))
        }
        Err(e) => Err(e.into()),
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// Split a file name into stem and extension (including the dot). Folders
/// and dotfiles have no extension.
fn split_extension(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    }
}

/// Split a trailing ` copy` or ` copy N` off a stem, returning the base and
/// the copy number (1 for a plain ` copy`).
fn split_copy_suffix(stem: &str) -> (&str, Option<u64>) {
    if let Some(base) = stem.strip_suffix(" copy") {
        return (base, Some(1));
    }
    if let Some((base, n)) = stem.rsplit_once(" copy ") {
        if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(n) = n.parse::<u64>() {
                return (base, Some(n));
            }
        }
    }
    (stem, None)
}

/// Name for a duplicate of `name`: `x copy.txt`, then `x copy 2.txt`,
/// `x copy 3.txt`… The first candidate for which `taken` returns false wins.
/// Duplicating a copy continues its numbering instead of stacking suffixes.
pub fn copy_name(name: &str, is_dir: bool, taken: impl Fn(&str) -> bool) -> String {
    let (stem, ext) = split_extension(name, is_dir);
    let (base, n) = split_copy_suffix(stem);
    let mut k = n.map_or(1, |n| n.saturating_add(1));
    loop {
        let candidate = if k == 1 { format!("{base} copy{ext}") } else { format!("{base} copy {k}{ext}") };
        if !taken(&candidate) || k == u64::MAX {
            return candidate;
        }
        k += 1;
    }
}

/// Duplicate a file or folder next to itself and return the copy's path.
pub fn duplicate(src: &Path) -> io::Result<PathBuf> {
    let parent = src
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cannot duplicate a file system root"))?;
    let name = src
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the file name is not valid Unicode"))?;
    let meta = src.symlink_metadata()?;
    let is_dir = meta.is_dir();
    let target = parent.join(copy_name(name, is_dir, |n| exists(&parent.join(n))));
    if exists(&target) {
        return Err(already_exists(&target));
    }
    if let Err(e) = copy_recursive(src, &target) {
        let _ = delete_permanently(&target);
        return Err(e);
    }
    Ok(target)
}

/// Copy a file, symlink or whole folder. Symlinks are recreated, not
/// followed, so link cycles cannot cause infinite recursion.
pub fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = src.symlink_metadata()?;
    if meta.file_type().is_symlink() {
        copy_symlink(src, dst)
    } else if meta.is_dir() {
        fs::create_dir(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else if meta.is_file() {
        fs::copy(src, dst).map(|_| ())
    } else {
        // FIFOs, sockets and devices: opening them can block forever, so refuse.
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported file type: {}", display_name(src)),
        ))
    }
}

#[cfg(unix)]
fn copy_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(src)?, dst)
}

#[cfg(windows)]
fn copy_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let link = fs::read_link(src)?;
    let to_dir = fs::metadata(src).map(|m| m.is_dir()).unwrap_or(false);
    let made = if to_dir { symlink_dir(&link, dst) } else { symlink_file(&link, dst) };
    match made {
        Ok(()) => Ok(()),
        // Creating symlinks needs a privilege most users lack; copy the
        // file the link points to instead.
        Err(_) if !to_dir => fs::copy(src, dst).map(|_| ()),
        Err(e) => Err(e),
    }
}

#[cfg(not(any(unix, windows)))]
fn copy_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    fs::copy(src, dst).map(|_| ())
}

/// Delete for good. A symlink is removed without touching its target.
pub fn delete_permanently(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if meta.file_type().is_symlink() {
        // On Windows a directory symlink must be removed as a directory.
        fs::remove_file(path).or_else(|_| fs::remove_dir(path))
    } else if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Move paths to the OS trash / recycle bin.
pub fn move_to_trash(paths: &[PathBuf]) -> Result<(), String> {
    #[allow(unused_mut)]
    let mut ctx = trash::TrashContext::new();
    #[cfg(target_os = "macos")]
    {
        // The default asks Finder over AppleScript, which needs an automation
        // permission prompt and is slow. NSFileManager needs neither.
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        ctx.set_delete_method(DeleteMethod::NsFileManager);
    }
    ctx.delete_all(paths).map_err(|e| e.to_string())
}

/// Drop every path that lies inside another path of the list (and exact
/// duplicates), keeping the original order. Acting on a folder already covers
/// everything in it.
pub fn top_level(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let all: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let mut seen: HashSet<&Path> = HashSet::with_capacity(paths.len());
    paths
        .iter()
        .filter(|p| !p.ancestors().skip(1).any(|a| all.contains(a)) && seen.insert(p.as_path()))
        .cloned()
        .collect()
}

/// `path` relative to `root` for display and "Copy Relative Path". Falls back
/// to the full path if `path` is not under `root`.
pub fn relative_path(root: &Path, path: &Path) -> PathBuf {
    match path.strip_prefix(root) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_path_buf(),
        Ok(_) => PathBuf::from("."),
        Err(_) => path.to_path_buf(),
    }
}

/// Menu label for revealing a path in the platform's file manager.
pub fn file_manager_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Reveal in Finder"
    } else if cfg!(windows) {
        "Reveal in Explorer"
    } else {
        "Reveal in File Manager"
    }
}

/// Show `path` selected in the platform file manager.
///
/// macOS and Windows have a command for that, which is run on a background
/// thread. Elsewhere there is no portable way to select a file, so the folder
/// that contains `path` is returned for the caller to open with the OS opener.
pub fn reveal_in_file_manager(path: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = crate::util::command("open");
        cmd.arg("-R").arg(path);
        run_detached(cmd);
        None
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = crate::util::command("explorer.exe");
        // Explorer parses its own command line: the path has to be quoted
        // right after the comma, which normal argument quoting cannot express.
        cmd.raw_arg(format!("/select,\"{}\"", path.display()));
        run_detached(cmd);
        None
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Some(path.parent().unwrap_or(path).to_path_buf())
    }
}

/// Spawn and reap a short-lived helper process without blocking the caller.
#[cfg(any(target_os = "macos", windows))]
fn run_detached(mut cmd: std::process::Command) {
    use std::process::Stdio;
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let spawned = std::thread::Builder::new().name("psst-reveal".into()).spawn(move || match cmd.spawn() {
        Ok(mut child) => {
            let _ = child.wait();
        }
        Err(e) => log::warn!("reveal in file manager failed: {e}"),
    });
    if let Err(e) = spawned {
        log::warn!("reveal in file manager failed: {e}");
    }
}

/// Turn a Windows verbatim path (`\\?\C:\dir`, `\\?\UNC\server\share`) into
/// its ordinary form. `canonicalize` returns verbatim paths on Windows, which
/// many programs (cmd, Explorer, most CLIs) do not understand. Returns `None`
/// if `path` is not verbatim or has no ordinary equivalent.
pub fn strip_verbatim(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\")?;
    if let Some(unc) = rest.strip_prefix(r"UNC\") {
        return Some(format!(r"\\{unc}"));
    }
    let mut chars = rest.chars();
    let drive = chars.next()?;
    let ordinary = drive.is_ascii_alphabetic() && chars.next() == Some(':') && matches!(chars.next(), None | Some('\\'));
    // Paths at the legacy MAX_PATH limit only work in verbatim form.
    (ordinary && rest.len() < 248).then(|| rest.to_string())
}

/// Canonical, user-presentable form of a directory path: symlinks resolved
/// and, on Windows, without the verbatim prefix. Falls back to `path` itself
/// if it cannot be resolved (for example because it no longer exists).
pub fn normalize(path: &Path) -> PathBuf {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    simplify(canonical)
}

/// Strip the Windows verbatim prefix where that is safe; a no-op elsewhere.
pub fn simplify(path: PathBuf) -> PathBuf {
    if cfg!(windows) {
        if let Some(plain) = path.to_str().and_then(strip_verbatim) {
            return PathBuf::from(plain);
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn names(dir: &Path) -> BTreeSet<String> {
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn validation_common_rules() {
        for windows in [false, true] {
            assert_eq!(validate_name("", windows), Err(NameError::Empty));
            assert_eq!(validate_name("   ", windows), Err(NameError::Empty));
            assert_eq!(validate_name("a/b", windows), Err(NameError::Separator));
            assert_eq!(validate_name("a\\b", windows), Err(NameError::Separator));
            assert_eq!(validate_name(".", windows), Err(NameError::DotName));
            assert_eq!(validate_name("..", windows), Err(NameError::DotName));
            assert_eq!(validate_name("a\0b", windows), Err(NameError::InvalidChar('\0')));
            assert_eq!(validate_name("main.rs", windows), Ok(()));
            assert_eq!(validate_name(".gitignore", windows), Ok(()));
            assert_eq!(validate_name("...", windows).is_ok(), !windows);
            assert_eq!(validate_name("with space.txt", windows), Ok(()));
            assert_eq!(validate_name("日本語.txt", windows), Ok(()));
            assert_eq!(validate_name(&"x".repeat(255), windows), Ok(()));
            assert_eq!(validate_name(&"x".repeat(256), windows), Err(NameError::TooLong));
        }
    }

    #[test]
    fn validation_windows_rules() {
        for c in ['<', '>', ':', '"', '|', '?', '*', '\u{1}', '\t'] {
            let name = format!("a{c}b");
            assert_eq!(validate_name(&name, true), Err(NameError::InvalidChar(c)), "{name:?}");
        }
        // The same names are fine elsewhere.
        assert_eq!(validate_name("a:b", false), Ok(()));
        assert_eq!(validate_name("what?.txt", false), Ok(()));

        for reserved in ["CON", "con", "Nul", "PRN", "AUX", "COM1", "com9", "LPT1", "lpt9", "NUL.txt", "con.tar.gz", "COM¹"] {
            assert_eq!(
                validate_name(reserved, true),
                Err(NameError::Reserved(reserved.to_string())),
                "{reserved}"
            );
            assert_eq!(validate_name(reserved, false), Ok(()));
        }
        for fine in ["COM0", "COM10", "LPT", "CONSOLE", "nulls", "icon", "a.con"] {
            assert_eq!(validate_name(fine, true), Ok(()), "{fine}");
        }
        assert_eq!(validate_name("trailing.", true), Err(NameError::TrailingDotOrSpace));
        assert_eq!(validate_name("trailing ", true), Err(NameError::TrailingDotOrSpace));
        assert_eq!(validate_name("trailing.", false), Ok(()));
        // 255 UTF-16 units are fine on Windows even when UTF-8 is longer.
        assert_eq!(validate_name(&"é".repeat(255), true), Ok(()));
        assert_eq!(validate_name(&"é".repeat(255), false), Err(NameError::TooLong));
    }

    #[test]
    fn name_errors_have_messages() {
        for e in [
            NameError::Empty,
            NameError::Separator,
            NameError::DotName,
            NameError::InvalidChar('?'),
            NameError::InvalidChar('\u{1}'),
            NameError::Reserved("NUL".into()),
            NameError::TrailingDotOrSpace,
            NameError::TooLong,
            NameError::Exists("a.txt".into()),
        ] {
            assert!(!e.to_string().is_empty());
        }
        assert!(NameError::Exists("a.txt".into()).to_string().contains("a.txt"));
    }

    #[test]
    fn clashes_respect_case_sensitivity() {
        let siblings = ["README.md", "src", "main.rs"];
        assert_eq!(find_clash("src", siblings, None, false), Some("src"));
        assert_eq!(find_clash("SRC", siblings, None, false), None);
        assert_eq!(find_clash("SRC", siblings, None, true), Some("src"));
        assert_eq!(find_clash("new.rs", siblings, None, true), None);
        // Renaming to its own name, or changing only its case, is no clash.
        assert_eq!(find_clash("main.rs", siblings, Some("main.rs"), false), None);
        assert_eq!(find_clash("Main.rs", siblings, Some("main.rs"), true), None);
        // But another entry's name still is.
        assert_eq!(find_clash("readme.md", siblings, Some("main.rs"), true), Some("README.md"));
        assert_eq!(find_clash("ÉCOLE", ["école"], None, true), Some("école"));
    }

    #[test]
    fn create_refuses_existing() {
        let tmp = tempfile::tempdir().unwrap();
        let f = create_file(tmp.path(), "a.txt").unwrap();
        assert!(f.is_file());
        assert_eq!(create_file(tmp.path(), "a.txt").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let d = create_dir(tmp.path(), "dir").unwrap();
        assert!(d.is_dir());
        assert_eq!(create_dir(tmp.path(), "dir").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(create_dir(tmp.path(), "a.txt").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(create_file(&tmp.path().join("missing"), "x").is_err());
    }

    #[test]
    fn rename_never_overwrites() {
        let tmp = tempfile::tempdir().unwrap();
        let a = create_file(tmp.path(), "a.txt").unwrap();
        fs::write(&a, "A").unwrap();
        let b = create_file(tmp.path(), "b.txt").unwrap();
        fs::write(&b, "B").unwrap();

        assert_eq!(rename(&a, "b.txt").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&b).unwrap(), "B");

        let c = rename(&a, "c.txt").unwrap();
        assert_eq!(c, tmp.path().join("c.txt"));
        assert!(!a.exists());
        assert_eq!(fs::read_to_string(&c).unwrap(), "A");

        // Renaming to the same name is a no-op.
        assert_eq!(rename(&c, "c.txt").unwrap(), c);
        assert!(rename(&tmp.path().join("ghost"), "x").is_err());
    }

    #[test]
    fn rename_case_only() {
        let tmp = tempfile::tempdir().unwrap();
        let a = create_file(tmp.path(), "readme.md").unwrap();
        let b = rename(&a, "README.md").unwrap();
        assert!(names(tmp.path()).contains("README.md"));
        assert!(exists(&b));
        assert_eq!(names(tmp.path()).len(), 1);
    }

    #[test]
    fn rename_folder_keeps_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let d = create_dir(tmp.path(), "old").unwrap();
        create_file(&d, "inner.txt").unwrap();
        let n = rename(&d, "new").unwrap();
        assert!(n.join("inner.txt").is_file());
        assert!(!d.exists());
    }

    #[test]
    fn move_into_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let a = create_file(tmp.path(), "a.txt").unwrap();
        let dir = create_dir(tmp.path(), "dir").unwrap();

        let moved = move_into(&a, &dir, None).unwrap();
        assert_eq!(moved, Some(dir.join("a.txt")));
        assert!(!a.exists() && dir.join("a.txt").is_file());

        // Already there: nothing to do.
        assert!(move_into(&dir.join("a.txt"), &dir, None).unwrap().is_none());
        assert!(move_into(&dir, tmp.path(), None).unwrap().is_none());
    }

    #[test]
    fn move_refuses_folder_into_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = create_dir(tmp.path(), "dir").unwrap();
        let sub = create_dir(&dir, "sub").unwrap();
        let deep = create_dir(&sub, "deep").unwrap();
        assert!(matches!(move_into(&dir, &dir, None), Err(MoveError::IntoItself)));
        assert!(matches!(move_into(&dir, &sub, None), Err(MoveError::IntoItself)));
        assert!(matches!(move_into(&dir, &deep, None), Err(MoveError::IntoItself)));
        assert!(dir.is_dir() && deep.is_dir());
        // A sibling whose name merely starts with the same text is fine.
        let dir2 = create_dir(tmp.path(), "dir2").unwrap();
        assert_eq!(move_into(&dir, &dir2, None).unwrap(), Some(dir2.join("dir")));
        assert!(dir2.join("dir").join("sub").join("deep").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn move_refuses_folder_into_itself_through_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = create_dir(tmp.path(), "dir").unwrap();
        let sub = create_dir(&dir, "sub").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&sub, &link).unwrap();
        assert!(matches!(move_into(&dir, &link, None), Err(MoveError::IntoItself)));
        // Moving the symlink itself into the folder it points into is fine.
        assert_eq!(move_into(&link, &sub, None).unwrap(), Some(sub.join("link")));
    }

    #[test]
    fn move_refuses_to_replace_an_ancestor_of_the_source() {
        let tmp = tempfile::tempdir().unwrap();
        // R/a/x/a moved into R would replace R/a, which contains the source.
        let r = create_dir(tmp.path(), "r").unwrap();
        let a = create_dir(&r, "a").unwrap();
        let x = create_dir(&a, "x").unwrap();
        let src = create_dir(&x, "a").unwrap();
        create_file(&src, "keep.txt").unwrap();
        let trashed = std::cell::RefCell::new(Vec::<PathBuf>::new());
        let dispose = |paths: &[PathBuf]| -> Result<(), String> {
            trashed.borrow_mut().extend(paths.iter().cloned());
            Ok(())
        };
        assert!(matches!(move_into(&src, &r, Some(&dispose)), Err(MoveError::ContainsSource(_))));
        // Without Replace the dialog must not be offered either.
        assert!(matches!(move_into(&src, &r, None), Err(MoveError::ContainsSource(_))));
        assert!(trashed.borrow().is_empty());
        assert!(src.join("keep.txt").is_file());
    }

    #[test]
    fn move_reports_existing_target() {
        let tmp = tempfile::tempdir().unwrap();
        let a = create_file(tmp.path(), "a.txt").unwrap();
        fs::write(&a, "new").unwrap();
        let dir = create_dir(tmp.path(), "dir").unwrap();
        fs::write(dir.join("a.txt"), "old").unwrap();

        match move_into(&a, &dir, None) {
            Err(MoveError::Exists(p)) => assert_eq!(p, dir.join("a.txt")),
            other => panic!("expected Exists, got {other:?}"),
        }
        assert_eq!(fs::read_to_string(&a).unwrap(), "new");
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "old");
        assert!(move_into(&tmp.path().join("ghost"), &dir, None).is_err());
    }

    #[test]
    fn move_can_replace_existing_target() {
        let tmp = tempfile::tempdir().unwrap();
        let a = create_file(tmp.path(), "a.txt").unwrap();
        fs::write(&a, "new").unwrap();
        let dir = create_dir(tmp.path(), "dir").unwrap();
        fs::write(dir.join("a.txt"), "old").unwrap();

        // If the old entry cannot be disposed of, nothing is touched.
        let refuse = |_: &[PathBuf]| -> Result<(), String> { Err("no trash here".into()) };
        match move_into(&a, &dir, Some(&refuse)) {
            Err(MoveError::Io(e)) => assert!(e.to_string().contains("no trash here"), "{e}"),
            other => panic!("expected an IO error, got {other:?}"),
        }
        assert_eq!(fs::read_to_string(&a).unwrap(), "new");
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "old");

        let dispose = |paths: &[PathBuf]| -> Result<(), String> {
            paths.iter().try_for_each(|p| delete_permanently(p).map_err(|e| e.to_string()))
        };
        assert_eq!(move_into(&a, &dir, Some(&dispose)).unwrap(), Some(dir.join("a.txt")));
        assert!(!a.exists());
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "new");
    }

    #[test]
    fn copy_names() {
        let none = |_: &str| false;
        assert_eq!(copy_name("x.txt", false, none), "x copy.txt");
        assert_eq!(copy_name("x copy.txt", false, none), "x copy 2.txt");
        assert_eq!(copy_name("x copy 2.txt", false, none), "x copy 3.txt");
        assert_eq!(copy_name("x copy 9.txt", false, none), "x copy 10.txt");
        assert_eq!(copy_name("noext", false, none), "noext copy");
        assert_eq!(copy_name(".env", false, none), ".env copy");
        assert_eq!(copy_name("archive.tar.gz", false, none), "archive.tar copy.gz");
        assert_eq!(copy_name("my.dir", true, none), "my.dir copy");
        assert_eq!(copy_name("dir copy", true, none), "dir copy 2");
        assert_eq!(copy_name("日本.txt", false, none), "日本 copy.txt");
        // "copy" inside a name is not a copy suffix.
        assert_eq!(copy_name("photocopy.txt", false, none), "photocopy copy.txt");
        assert_eq!(copy_name("x copy b.txt", false, none), "x copy b copy.txt");

        let taken = |n: &str| matches!(n, "x copy.txt" | "x copy 2.txt");
        assert_eq!(copy_name("x.txt", false, taken), "x copy 3.txt");
        assert_eq!(copy_name("x copy.txt", false, taken), "x copy 3.txt");
        // Never loops forever, even when everything is taken.
        let huge = format!("x copy {}.txt", u64::MAX - 1);
        assert_eq!(copy_name(&huge, false, |_| true), format!("x copy {}.txt", u64::MAX));
    }

    #[test]
    fn duplicate_files() {
        let tmp = tempfile::tempdir().unwrap();
        let x = create_file(tmp.path(), "x.txt").unwrap();
        fs::write(&x, "data").unwrap();
        let c1 = duplicate(&x).unwrap();
        let c2 = duplicate(&x).unwrap();
        let c3 = duplicate(&c1).unwrap();
        assert_eq!(c1, tmp.path().join("x copy.txt"));
        assert_eq!(c2, tmp.path().join("x copy 2.txt"));
        assert_eq!(c3, tmp.path().join("x copy 3.txt"));
        assert_eq!(names(tmp.path()), set(&["x.txt", "x copy.txt", "x copy 2.txt", "x copy 3.txt"]));
        assert_eq!(fs::read_to_string(&c3).unwrap(), "data");
        assert!(duplicate(&tmp.path().join("ghost")).is_err());
    }

    #[test]
    fn duplicate_folder_recursively() {
        let tmp = tempfile::tempdir().unwrap();
        let d = create_dir(tmp.path(), "proj").unwrap();
        let sub = create_dir(&d, "sub").unwrap();
        fs::write(sub.join("f.txt"), "hello").unwrap();
        create_dir(&d, "empty").unwrap();
        let copy = duplicate(&d).unwrap();
        assert_eq!(copy, tmp.path().join("proj copy"));
        assert_eq!(fs::read_to_string(copy.join("sub").join("f.txt")).unwrap(), "hello");
        assert!(copy.join("empty").is_dir());
        assert_eq!(duplicate(&d).unwrap(), tmp.path().join("proj copy 2"));
    }

    #[cfg(unix)]
    #[test]
    fn duplicate_keeps_symlinks_and_survives_cycles() {
        let tmp = tempfile::tempdir().unwrap();
        let d = create_dir(tmp.path(), "d").unwrap();
        fs::write(d.join("f"), "x").unwrap();
        // A link back to the folder that contains it.
        std::os::unix::fs::symlink(&d, d.join("loop")).unwrap();
        std::os::unix::fs::symlink("f", d.join("rel")).unwrap();
        let copy = duplicate(&d).unwrap();
        assert!(copy.join("loop").symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(copy.join("rel")).unwrap(), PathBuf::from("f"));
        assert_eq!(fs::read_to_string(copy.join("rel")).unwrap(), "x");

        // Duplicating a symlink duplicates the link.
        let link = duplicate(&d.join("rel")).unwrap();
        assert_eq!(link, d.join("rel copy"));
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    }

    #[test]
    fn permanent_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let f = create_file(tmp.path(), "f").unwrap();
        let d = create_dir(tmp.path(), "d").unwrap();
        create_file(&d, "inner").unwrap();
        delete_permanently(&f).unwrap();
        delete_permanently(&d).unwrap();
        assert!(names(tmp.path()).is_empty());
        assert!(delete_permanently(&f).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn duplicate_refuses_fifos_instead_of_hanging() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = create_dir(tmp.path(), "dir").unwrap();
        create_file(&dir, "file.txt").unwrap();
        let fifo = dir.join("pipe");
        assert!(crate::util::command("mkfifo").arg(&fifo).status().unwrap().success());
        // Opening a FIFO with no writer blocks forever: run off-thread and time out.
        let (tx, rx) = std::sync::mpsc::channel();
        let folder = dir.clone();
        std::thread::spawn(move || {
            let _ = tx.send(duplicate(&folder).is_err());
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(true), "duplicate hung or succeeded");
        // The failed copy is cleaned up.
        assert!(!exists(&tmp.path().join("dir copy")));
        assert!(dir.join("file.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn permanent_delete_of_symlink_keeps_target() {
        let tmp = tempfile::tempdir().unwrap();
        let d = create_dir(tmp.path(), "d").unwrap();
        create_file(&d, "inner").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&d, &link).unwrap();
        delete_permanently(&link).unwrap();
        assert!(!exists(&link));
        assert!(d.join("inner").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn exists_sees_dangling_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let link = tmp.path().join("dangling");
        std::os::unix::fs::symlink(tmp.path().join("nowhere"), &link).unwrap();
        assert!(!link.exists());
        assert!(exists(&link));
        // A dangling link still blocks a rename onto its name.
        let f = create_file(tmp.path(), "f").unwrap();
        assert_eq!(rename(&f, "dangling").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn top_level_drops_nested_and_duplicates() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(
            top_level(vec![p("/a/b/c.txt"), p("/a/b"), p("/x"), p("/a/bc"), p("/a/b"), p("/x/y")]),
            vec![p("/a/b"), p("/x"), p("/a/bc")]
        );
        assert_eq!(top_level(vec![]), Vec::<PathBuf>::new());
        assert_eq!(top_level(vec![p("/a")]), vec![p("/a")]);
    }

    #[test]
    fn relative_paths() {
        let root = Path::new("/work/proj");
        assert_eq!(relative_path(root, Path::new("/work/proj/src/main.rs")), PathBuf::from("src/main.rs"));
        assert_eq!(relative_path(root, root), PathBuf::from("."));
        assert_eq!(relative_path(root, Path::new("/etc/hosts")), PathBuf::from("/etc/hosts"));
    }

    #[test]
    fn verbatim_prefix() {
        assert_eq!(strip_verbatim(r"\\?\C:\Users\me").as_deref(), Some(r"C:\Users\me"));
        assert_eq!(strip_verbatim(r"\\?\C:\").as_deref(), Some(r"C:\"));
        assert_eq!(strip_verbatim(r"\\?\UNC\server\share\dir").as_deref(), Some(r"\\server\share\dir"));
        assert_eq!(strip_verbatim(r"C:\Users\me"), None);
        assert_eq!(strip_verbatim(r"\\?\Volume{1234}\x"), None);
        assert_eq!(strip_verbatim(r"\\?\"), None);
        assert_eq!(strip_verbatim("/home/me"), None);
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        assert_eq!(strip_verbatim(&long), None);
    }

    #[test]
    fn normalize_resolves_and_falls_back() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = create_dir(tmp.path(), "d").unwrap();
        let odd = dir.join("..").join("d");
        assert_eq!(normalize(&odd), normalize(&dir));
        let ghost = tmp.path().join("ghost");
        assert_eq!(normalize(&ghost), ghost);
    }

    #[test]
    fn labels() {
        assert!(file_manager_label().starts_with("Reveal in "));
    }
}

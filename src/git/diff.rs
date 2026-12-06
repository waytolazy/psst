//! Unified diff model and a robust parser for `git diff` output.
//!
//! Line contents are kept as raw bytes (minus the `\n` terminator, but with
//! any `\r` kept) so that patches rebuilt from them apply byte-exactly, also
//! for CRLF and non-UTF-8 files.

/// Kind of a diff body line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Context,
    Add,
    Del,
}

/// One body line of a hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: LineKind,
    /// Content without the prefix character and without the `\n`.
    pub raw: Vec<u8>,
    /// Followed by `\ No newline at end of file`.
    pub no_newline: bool,
    /// 1-based line number in the old file (context/removed lines).
    pub old_no: Option<u32>,
    /// 1-based line number in the new file (context/added lines).
    pub new_no: Option<u32>,
}

/// Longest line we render; the rest is elided (minified files).
pub const MAX_DISPLAY_CHARS: usize = 1000;

impl DiffLine {
    /// Text for display: lossy UTF-8, one trailing `\r` removed, tabs
    /// expanded, capped at [`MAX_DISPLAY_CHARS`].
    pub fn display(&self) -> String {
        display_text(&self.raw)
    }

    /// The line's text (lossy UTF-8, trailing `\r` removed, tabs kept).
    pub fn text(&self) -> String {
        let raw = self.raw.strip_suffix(b"\r").unwrap_or(&self.raw);
        String::from_utf8_lossy(raw).into_owned()
    }
}

/// See [`DiffLine::display`].
pub fn display_text(raw: &[u8]) -> String {
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    let text = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(text.len());
    let mut col = 0usize;
    for ch in text.chars() {
        if col >= MAX_DISPLAY_CHARS {
            out.push('…');
            break;
        }
        match ch {
            '\t' => {
                let n = 4 - col % 4;
                out.extend(std::iter::repeat_n(' ', n));
                col += n;
            }
            c if c.is_control() => {
                out.push('\u{FFFD}');
                col += 1;
            }
            c => {
                out.push(c);
                col += 1;
            }
        }
    }
    out
}

/// Width in columns of [`display_text`]'s output, without building it.
pub fn display_width(raw: &[u8]) -> usize {
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    let mut col = 0usize;
    for ch in String::from_utf8_lossy(raw).chars() {
        if col >= MAX_DISPLAY_CHARS {
            return col + 1;
        }
        col += if ch == '\t' { 4 - col % 4 } else { 1 };
    }
    col
}

/// A hunk: header ranges plus body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    /// Function context after the second `@@` (may be empty).
    pub section: String,
    pub lines: Vec<DiffLine>,
}

impl Hunk {
    /// `@@ -a,b +c,d @@ section`
    pub fn header(&self) -> String {
        let mut s = format!(
            "@@ -{} +{} @@",
            range(self.old_start, self.old_count),
            range(self.new_start, self.new_count)
        );
        if !self.section.is_empty() {
            s.push(' ');
            s.push_str(&self.section);
        }
        s
    }

    /// The hunk as unified-diff text (for copying; lossy UTF-8, no CRs).
    pub fn to_text(&self) -> String {
        let mut out = self.header();
        for l in &self.lines {
            out.push('\n');
            out.push(match l.kind {
                LineKind::Context => ' ',
                LineKind::Add => '+',
                LineKind::Del => '-',
            });
            out.push_str(&l.text());
        }
        out
    }

    /// Whether the hunk has any unchanged (context) lines.
    pub fn has_context(&self) -> bool {
        self.lines.iter().any(|l| l.kind == LineKind::Context)
    }

    /// (added, removed) line counts.
    pub fn stats(&self) -> (usize, usize) {
        let add = self.lines.iter().filter(|l| l.kind == LineKind::Add).count();
        let del = self.lines.iter().filter(|l| l.kind == LineKind::Del).count();
        (add, del)
    }
}

/// `a,b` in a hunk header (`a` alone when b == 1, as git prints it).
pub fn range(start: u32, count: u32) -> String {
    if count == 1 {
        start.to_string()
    } else {
        format!("{start},{count}")
    }
}

/// The diff of one file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileDiff {
    /// Old path (`None` for an added file).
    pub old_path: Option<String>,
    /// New path (`None` for a deleted file).
    pub new_path: Option<String>,
    pub new_file: bool,
    pub deleted_file: bool,
    /// Rename/copy detected (old_path != new_path).
    pub renamed: bool,
    pub old_mode: Option<String>,
    pub new_mode: Option<String>,
    pub binary: bool,
    /// A combined (`diff --cc`) diff, i.e. an unresolved merge conflict.
    pub combined: bool,
    /// Content was cut short (huge untracked file).
    pub truncated: bool,
    pub hunks: Vec<Hunk>,
}

impl FileDiff {
    /// The most relevant path for display.
    pub fn path(&self) -> &str {
        self.new_path.as_deref().or(self.old_path.as_deref()).unwrap_or("")
    }

    /// Whether only the mode changed (no content hunks).
    pub fn mode_change(&self) -> Option<(&str, &str)> {
        match (&self.old_mode, &self.new_mode) {
            (Some(a), Some(b)) => Some((a, b)),
            _ => None,
        }
    }

    /// Hunk-level operations only make sense for plain modifications; for
    /// added/deleted/renamed/binary files the whole file is the unit.
    pub fn hunks_are_partial(&self) -> bool {
        !(self.new_file || self.deleted_file || self.renamed || self.binary || self.combined)
    }

    /// Total (added, removed).
    pub fn stats(&self) -> (usize, usize) {
        self.hunks.iter().fold((0, 0), |(a, d), h| {
            let (x, y) = h.stats();
            (a + x, d + y)
        })
    }
}

/// Undo git's C-style path quoting (`"a\tb\303\251"`). Unquoted input is
/// returned unchanged.
pub fn unquote_path(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"').and_then(|r| r.strip_suffix('"')) else {
        return s.to_string();
    };
    let b = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let c = b[i + 1];
            let simple = match c {
                b'a' => Some(7),
                b'b' => Some(8),
                b't' => Some(b'\t'),
                b'n' => Some(b'\n'),
                b'v' => Some(11),
                b'f' => Some(12),
                b'r' => Some(b'\r'),
                b'"' => Some(b'"'),
                b'\\' => Some(b'\\'),
                _ => None,
            };
            if let Some(v) = simple {
                out.push(v);
                i += 2;
                continue;
            }
            if i + 3 < b.len() && b[i + 1..i + 4].iter().all(|d| (b'0'..=b'7').contains(d)) {
                let v = (b[i + 1] - b'0') as u32 * 64 + (b[i + 2] - b'0') as u32 * 8 + (b[i + 3] - b'0') as u32;
                out.push((v & 0xff) as u8);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Path from a `---`/`+++`/`rename from` value: unquote, strip the `a/` or
/// `b/` prefix (we always pass explicit prefixes), `None` for /dev/null.
fn header_path(v: &str, prefix: &str) -> Option<String> {
    let v = v.strip_suffix('\t').unwrap_or(v);
    if v == "/dev/null" {
        return None;
    }
    let p = unquote_path(v);
    Some(p.strip_prefix(prefix).map(str::to_string).unwrap_or(p))
}

/// Parse `@@ -a[,b] +c[,d] @@ section`.
pub fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32, String)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, section) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let parse = |r: &str| -> Option<(u32, u32)> {
        match r.split_once(',') {
            Some((s, c)) => Some((s.parse().ok()?, c.parse().ok()?)),
            None => Some((r.parse().ok()?, 1)),
        }
    };
    let (os, oc) = parse(old)?;
    let (ns, nc) = parse(new)?;
    Some((os, oc, ns, nc, section.trim().to_string()))
}

/// Parse full `git diff` output (any number of files).
pub fn parse_diff(out: &[u8]) -> Vec<FileDiff> {
    let mut lines: Vec<&[u8]> = out.split(|b| *b == b'\n').collect();
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let mut files = Vec::new();
    let mut i = 0;
    let mut cur: Option<FileDiff> = None;
    while i < lines.len() {
        let line = lines[i];
        let text = String::from_utf8_lossy(line);
        let text = text.strip_suffix('\r').unwrap_or(&text);
        if text.starts_with("diff --git ") || text.starts_with("diff --cc ") || text.starts_with("diff --combined ") {
            if let Some(f) = cur.take() {
                files.push(f);
            }
            let mut f = FileDiff { combined: !text.starts_with("diff --git "), ..Default::default() };
            if f.combined {
                let p = unquote_path(text.split_once(' ').map(|x| x.1).unwrap_or("").split_once(' ').map(|x| x.1).unwrap_or(""));
                f.old_path = Some(p.clone());
                f.new_path = Some(p);
            } else if let Some((a, b)) = split_git_line(text) {
                f.old_path = Some(a);
                f.new_path = Some(b);
            }
            cur = Some(f);
            i += 1;
            continue;
        }
        let Some(f) = cur.as_mut() else {
            i += 1;
            continue;
        };
        if f.combined {
            // We don't render combined diffs; skip to the next file.
            i += 1;
            continue;
        }
        if let Some(v) = text.strip_prefix("--- ") {
            f.old_path = header_path(v, "a/");
            if f.old_path.is_none() {
                f.new_file = true;
            }
        } else if let Some(v) = text.strip_prefix("+++ ") {
            f.new_path = header_path(v, "b/");
            if f.new_path.is_none() {
                f.deleted_file = true;
            }
        } else if let Some(v) = text.strip_prefix("new file mode ") {
            f.new_file = true;
            f.new_mode = Some(v.to_string());
        } else if let Some(v) = text.strip_prefix("deleted file mode ") {
            f.deleted_file = true;
            f.old_mode = Some(v.to_string());
        } else if let Some(v) = text.strip_prefix("old mode ") {
            f.old_mode = Some(v.to_string());
        } else if let Some(v) = text.strip_prefix("new mode ") {
            f.new_mode = Some(v.to_string());
        } else if let Some(v) = text.strip_prefix("rename from ").or_else(|| text.strip_prefix("copy from ")) {
            f.old_path = Some(unquote_path(v));
            f.renamed = true;
        } else if let Some(v) = text.strip_prefix("rename to ").or_else(|| text.strip_prefix("copy to ")) {
            f.new_path = Some(unquote_path(v));
            f.renamed = true;
        } else if text.starts_with("Binary files ") || text == "GIT binary patch" {
            f.binary = true;
        } else if text.starts_with("@@ ") {
            if let Some((os, oc, ns, nc, section)) = parse_hunk_header(text) {
                let (hunk, next) = parse_hunk_body(&lines, i + 1, os, oc, ns, nc, section);
                f.hunks.push(hunk);
                i = next;
                continue;
            }
        }
        i += 1;
    }
    if let Some(f) = cur.take() {
        files.push(f);
    }
    for f in &mut files {
        // new_file/deleted_file headers also come with mode lines; those are
        // not "mode changes".
        if f.new_file {
            f.old_mode = None;
        }
        if f.deleted_file {
            f.new_mode = None;
        }
    }
    files
}

/// `diff --git a/x b/y` → (x, y). Only reliable when unambiguous; the
/// `---`/`+++`/`rename` lines override it when present.
fn split_git_line(text: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix("diff --git ")?;
    if rest.starts_with('"') {
        // Quoted names: find the closing quote of the first one.
        let bytes = rest.as_bytes();
        let mut j = 1;
        while j < bytes.len() {
            if bytes[j] == b'\\' {
                j += 2;
                continue;
            }
            if bytes[j] == b'"' {
                break;
            }
            j += 1;
        }
        let a = rest.get(..=j)?;
        let b = rest.get(j + 1..)?.trim_start();
        return Some((header_path(a, "a/")?, header_path(b, "b/")?));
    }
    // Unquoted: "a/<p> b/<p>". For identical names the split is at the middle.
    let n = rest.len();
    if n % 2 == 1 {
        let mid = n / 2;
        if rest.get(mid..mid + 1) == Some(" ") {
            let (a, b) = (&rest[..mid], &rest[mid + 1..]);
            if a.get(2..) == b.get(2..) {
                return Some((header_path(a, "a/")?, header_path(b, "b/")?));
            }
        }
    }
    let idx = rest.find(" b/")?;
    Some((header_path(&rest[..idx], "a/")?, header_path(&rest[idx + 1..], "b/")?))
}

fn parse_hunk_body(
    lines: &[&[u8]],
    mut i: usize,
    os: u32,
    oc: u32,
    ns: u32,
    nc: u32,
    section: String,
) -> (Hunk, usize) {
    let mut hunk = Hunk { old_start: os, old_count: oc, new_start: ns, new_count: nc, section, lines: Vec::new() };
    let (mut old_left, mut new_left) = (oc, nc);
    let (mut old_no, mut new_no) = (os.max(1), ns.max(1));
    while (old_left > 0 || new_left > 0) && i < lines.len() {
        let l = lines[i];
        let (kind, raw) = match l.first() {
            Some(b' ') => (LineKind::Context, &l[1..]),
            Some(b'-') => (LineKind::Del, &l[1..]),
            Some(b'+') => (LineKind::Add, &l[1..]),
            // `diff.suppressBlankEmpty` prints empty context lines as "".
            None => (LineKind::Context, &l[..0]),
            Some(b'\\') => {
                if let Some(last) = hunk.lines.last_mut() {
                    last.no_newline = true;
                }
                i += 1;
                continue;
            }
            Some(_) => break,
        };
        let ok = match kind {
            LineKind::Context => old_left > 0 && new_left > 0,
            LineKind::Del => old_left > 0,
            LineKind::Add => new_left > 0,
        };
        if !ok {
            break;
        }
        let mut dl = DiffLine { kind, raw: raw.to_vec(), no_newline: false, old_no: None, new_no: None };
        if kind != LineKind::Add {
            dl.old_no = Some(old_no);
            old_no += 1;
            old_left -= 1;
        }
        if kind != LineKind::Del {
            dl.new_no = Some(new_no);
            new_no += 1;
            new_left -= 1;
        }
        hunk.lines.push(dl);
        i += 1;
    }
    while i < lines.len() && lines[i].first() == Some(&b'\\') {
        if let Some(last) = hunk.lines.last_mut() {
            last.no_newline = true;
        }
        i += 1;
    }
    (hunk, i)
}

/// Git's heuristic: a NUL byte in the first 8000 bytes means binary.
pub fn looks_binary(data: &[u8]) -> bool {
    data[..data.len().min(8000)].contains(&0)
}

/// Max bytes of an untracked file shown as a diff.
pub const MAX_UNTRACKED_BYTES: usize = 2 * 1024 * 1024;

/// A synthetic "all added" diff for an untracked file's contents.
pub fn untracked_diff(path: &str, data: &[u8], truncated: bool) -> FileDiff {
    let mut f = FileDiff {
        old_path: None,
        new_path: Some(path.to_string()),
        new_file: true,
        truncated,
        ..Default::default()
    };
    if looks_binary(data) {
        f.binary = true;
        return f;
    }
    if data.is_empty() {
        return f;
    }
    let mut parts: Vec<&[u8]> = data.split(|b| *b == b'\n').collect();
    let ends_with_newline = parts.last().is_some_and(|l| l.is_empty());
    if ends_with_newline {
        parts.pop();
    }
    let n = parts.len() as u32;
    let mut lines: Vec<DiffLine> = parts
        .iter()
        .enumerate()
        .map(|(i, l)| DiffLine {
            kind: LineKind::Add,
            raw: l.to_vec(),
            no_newline: false,
            old_no: None,
            new_no: Some(i as u32 + 1),
        })
        .collect();
    if !ends_with_newline && !truncated {
        if let Some(last) = lines.last_mut() {
            last.no_newline = true;
        }
    }
    f.hunks.push(Hunk { old_start: 0, old_count: 0, new_start: 1, new_count: n, section: String::new(), lines });
    f
}

/// Read at most [`MAX_UNTRACKED_BYTES`] of a file; returns (data, truncated).
/// Truncation happens at a line boundary when possible.
pub fn read_capped(path: &std::path::Path) -> std::io::Result<(Vec<u8>, bool)> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let mut data = Vec::new();
    file.take(MAX_UNTRACKED_BYTES as u64 + 1).read_to_end(&mut data)?;
    if data.len() > MAX_UNTRACKED_BYTES {
        data.truncate(MAX_UNTRACKED_BYTES);
        if let Some(nl) = data.iter().rposition(|b| *b == b'\n') {
            data.truncate(nl + 1);
        }
        Ok((data, true))
    } else {
        Ok((data, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type LineSummary = (LineKind, String, Option<u32>, Option<u32>, bool);

    fn lines_of(h: &Hunk) -> Vec<LineSummary> {
        h.lines
            .iter()
            .map(|l| (l.kind, String::from_utf8_lossy(&l.raw).into_owned(), l.old_no, l.new_no, l.no_newline))
            .collect()
    }

    #[test]
    fn hunk_headers() {
        assert_eq!(parse_hunk_header("@@ -1,3 +1,4 @@ fn main() {"), Some((1, 3, 1, 4, "fn main() {".into())));
        assert_eq!(parse_hunk_header("@@ -5 +5 @@"), Some((5, 1, 5, 1, String::new())));
        assert_eq!(parse_hunk_header("@@ -0,0 +1 @@"), Some((0, 0, 1, 1, String::new())));
        assert_eq!(parse_hunk_header("@@ -1,2 +0,0 @@"), Some((1, 2, 0, 0, String::new())));
        assert_eq!(parse_hunk_header("@@@ -1 -1 +1 @@@"), None);
        assert_eq!(parse_hunk_header("@@ -x +1 @@"), None);
        let h = Hunk { old_start: 3, old_count: 1, new_start: 3, new_count: 0, section: "s".into(), lines: vec![] };
        assert_eq!(h.header(), "@@ -3 +3,0 @@ s");
    }

    #[test]
    fn modified_file_two_hunks() {
        let out = b"diff --git a/src/a.rs b/src/a.rs\nindex 111..222 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n\
@@ -1,3 +1,3 @@ fn x\n a\n-b\n+B\n c\n@@ -10,2 +10,3 @@\n j\n+new\n k\n";
        let files = parse_diff(out);
        assert_eq!(files.len(), 1);
        let f = &files[0];
        assert_eq!(f.path(), "src/a.rs");
        assert!(f.hunks_are_partial());
        assert_eq!(f.hunks.len(), 2);
        assert_eq!(f.hunks[0].section, "fn x");
        assert_eq!(
            lines_of(&f.hunks[0]),
            vec![
                (LineKind::Context, "a".into(), Some(1), Some(1), false),
                (LineKind::Del, "b".into(), Some(2), None, false),
                (LineKind::Add, "B".into(), None, Some(2), false),
                (LineKind::Context, "c".into(), Some(3), Some(3), false),
            ]
        );
        assert_eq!(f.hunks[1].lines[1].new_no, Some(11));
        assert_eq!(f.stats(), (2, 1));
    }

    #[test]
    fn new_deleted_rename_mode() {
        let out = b"diff --git a/n.txt b/n.txt\nnew file mode 100644\nindex 0000000..abc\n--- /dev/null\n+++ b/n.txt\n@@ -0,0 +1,2 @@\n+x\n+y\n\
diff --git a/d.txt b/d.txt\ndeleted file mode 100755\nindex abc..0000000\n--- a/d.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n\
diff --git a/old name.txt b/new name.txt\nsimilarity index 90%\nrename from old name.txt\nrename to new name.txt\nindex 1..2 100644\n--- a/old name.txt\t\n+++ b/new name.txt\t\n@@ -1 +1 @@\n-a\n+b\n\
diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n";
        let f = parse_diff(out);
        assert_eq!(f.len(), 4);
        assert!(f[0].new_file && !f[0].deleted_file && f[0].old_path.is_none());
        assert_eq!(f[0].new_mode.as_deref(), Some("100644"));
        assert_eq!(f[0].mode_change(), None);
        assert_eq!(f[0].hunks[0].lines.len(), 2);
        assert!(!f[0].hunks_are_partial());
        assert!(f[1].deleted_file && f[1].new_path.is_none());
        assert_eq!(f[1].path(), "d.txt");
        assert_eq!(lines_of(&f[1].hunks[0]), vec![(LineKind::Del, "gone".into(), Some(1), None, false)]);
        assert!(f[2].renamed);
        assert_eq!(f[2].old_path.as_deref(), Some("old name.txt"));
        assert_eq!(f[2].new_path.as_deref(), Some("new name.txt"));
        assert_eq!(f[3].mode_change(), Some(("100644", "100755")));
        assert!(f[3].hunks.is_empty());
        assert_eq!(f[3].path(), "run.sh");
    }

    #[test]
    fn no_newline_markers_and_crlf() {
        let out = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n a\r\n-b\r\n\\ No newline at end of file\n+c\r\n\\ No newline at end of file\n";
        let f = &parse_diff(out)[0];
        let h = &f.hunks[0];
        assert_eq!(h.lines.len(), 3);
        assert_eq!(h.lines[0].raw, b"a\r");
        assert_eq!(h.lines[0].display(), "a");
        assert_eq!(h.to_text(), "@@ -1,2 +1,2 @@\n a\n-b\n+c");
        assert!(!h.lines[0].no_newline);
        assert!(h.lines[1].no_newline && h.lines[1].kind == LineKind::Del);
        assert!(h.lines[2].no_newline && h.lines[2].kind == LineKind::Add);
    }

    #[test]
    fn tricky_body_lines() {
        // Body lines that look like headers must not confuse the parser.
        let out = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,4 +1,4 @@\n--- not a header\n++++ neither\n \n-x\n+diff --git a/z b/z\n\n";
        let f = parse_diff(out);
        assert_eq!(f.len(), 1);
        let h = &f[0].hunks[0];
        let kinds: Vec<LineKind> = h.lines.iter().map(|l| l.kind).collect();
        assert_eq!(
            kinds,
            vec![LineKind::Del, LineKind::Add, LineKind::Context, LineKind::Del, LineKind::Add, LineKind::Context]
        );
        assert_eq!(h.lines[0].raw, b"-- not a header");
        assert_eq!(h.lines[5].raw, b"");
    }

    #[test]
    fn unicode_and_quoted_paths() {
        let out = "diff --git \"a/t\\tab.txt\" \"b/t\\tab.txt\"\n--- \"a/t\\tab.txt\"\n+++ \"b/t\\tab.txt\"\n@@ -1 +1 @@\n-é\n+日本\n\
diff --git a/ünï code.txt b/ünï code.txt\n--- a/ünï code.txt\t\n+++ b/ünï code.txt\t\n@@ -1 +1 @@\n-a\n+b\n";
        let f = parse_diff(out.as_bytes());
        assert_eq!(f[0].path(), "t\tab.txt");
        assert_eq!(f[0].hunks[0].lines[1].display(), "日本");
        assert_eq!(f[1].path(), "ünï code.txt");
        assert_eq!(f[1].old_path.as_deref(), Some("ünï code.txt"));
        assert_eq!(unquote_path("\"caf\\303\\251\""), "café");
        assert_eq!(unquote_path("plain"), "plain");
        assert_eq!(unquote_path("\"q\\\"x\\\\\""), "q\"x\\");
        assert_eq!(unquote_path("\"bad\\9\""), "bad\\9");
    }

    #[test]
    fn mode_only_header_path_from_git_line() {
        let f = parse_diff(b"diff --git a/a b c b/a b c\nold mode 100644\nnew mode 100755\n");
        assert_eq!(f[0].path(), "a b c");
        let f = parse_diff(b"diff --git \"a/x\\ty\" \"b/x\\ty\"\nold mode 100644\nnew mode 100755\n");
        assert_eq!(f[0].path(), "x\ty");
    }

    #[test]
    fn binary_and_combined() {
        let f = parse_diff(b"diff --git a/i.png b/i.png\nindex 1..2 100644\nBinary files a/i.png and b/i.png differ\n");
        assert!(f[0].binary);
        let f = parse_diff(b"diff --cc c.txt\nindex 1,2..3\n--- a/c.txt\n+++ b/c.txt\n@@@ -1,1 -1,1 +1,5 @@@\n++<<<<<<< HEAD\n");
        assert!(f[0].combined);
        assert_eq!(f[0].path(), "c.txt");
        assert!(f[0].hunks.is_empty());
    }

    #[test]
    fn garbage_and_truncated() {
        assert!(parse_diff(b"").is_empty());
        assert!(parse_diff(b"warning: something\n").is_empty());
        // Hunk claims more lines than present.
        let f = parse_diff(b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,5 +1,5 @@\n a\n");
        assert_eq!(f[0].hunks[0].lines.len(), 1);
        // Invalid UTF-8 survives byte-exactly.
        let f = parse_diff(b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-\xff\xfe\n+ok\n");
        assert_eq!(f[0].hunks[0].lines[0].raw, b"\xff\xfe");
        assert_eq!(f[0].hunks[0].lines[0].display(), "\u{FFFD}\u{FFFD}");
    }

    #[test]
    fn untracked() {
        let f = untracked_diff("n.txt", b"a\nb", false);
        assert!(f.new_file);
        let h = &f.hunks[0];
        assert_eq!((h.old_start, h.old_count, h.new_start, h.new_count), (0, 0, 1, 2));
        assert!(h.lines[1].no_newline);
        assert!(!h.lines[0].no_newline);
        let f = untracked_diff("n.txt", b"a\n", false);
        assert_eq!(f.hunks[0].lines.len(), 1);
        assert!(!f.hunks[0].lines[0].no_newline);
        assert!(untracked_diff("e", b"", false).hunks.is_empty());
        assert!(untracked_diff("b", b"\x00\x01", false).binary);
    }

    #[test]
    fn read_capped_truncates_at_line() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("big.txt");
        let line = "0123456789\n";
        std::fs::write(&p, line.repeat(MAX_UNTRACKED_BYTES / line.len() + 10)).unwrap();
        let (data, truncated) = read_capped(&p).unwrap();
        assert!(truncated);
        assert!(data.len() <= MAX_UNTRACKED_BYTES);
        assert!(data.ends_with(b"\n"));
        std::fs::write(&p, "small").unwrap();
        assert_eq!(read_capped(&p).unwrap(), (b"small".to_vec(), false));
    }

    #[test]
    fn display_expands_tabs_and_caps() {
        for raw in [&b"\tx"[..], b"ab\tx", b"caf\xc3\xa9\r", b"", b"\xff"] {
            assert_eq!(display_width(raw), display_text(raw).chars().count());
        }
        assert_eq!(display_text(b"\tx"), "    x");
        assert_eq!(display_text(b"ab\tx"), "ab  x");
        assert_eq!(display_text(b"a\x1bb"), "a\u{FFFD}b");
        let long = "é".repeat(MAX_DISPLAY_CHARS + 50);
        assert_eq!(display_text(long.as_bytes()).chars().count(), MAX_DISPLAY_CHARS + 1);
    }
}

//! Building minimal single-hunk patches and applying them with `git apply`
//! (stage / unstage / discard one hunk).

use super::cli::{Git, GitError};
use super::diff::{range, Hunk, LineKind};

/// What to do with a hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkAction {
    /// Worktree hunk → index (`git apply --cached`).
    Stage,
    /// Index hunk → back out of the index (`git apply --cached -R`).
    Unstage,
    /// Worktree hunk → reverted in the working tree (`git apply -R`).
    Discard,
}

impl HunkAction {
    /// Whether the patch is applied in reverse (`-R`).
    pub fn reverse(self) -> bool {
        matches!(self, HunkAction::Unstage | HunkAction::Discard)
    }
    /// Button label.
    pub fn label(self) -> &'static str {
        match self {
            HunkAction::Stage => "Stage Hunk",
            HunkAction::Unstage => "Unstage Hunk",
            HunkAction::Discard => "Discard Hunk",
        }
    }
}

/// Quote a path the way git does in patch headers when it contains special
/// characters (quotes, backslashes, control characters).
pub fn quote_path(prefix: &str, path: &str) -> String {
    let full = format!("{prefix}{path}");
    let needs = full.bytes().any(|b| b == b'"' || b == b'\\' || b < 0x20 || b == 0x7f);
    if !needs {
        return full;
    }
    let mut out = String::from("\"");
    for ch in full.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\{:03o}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Where a range of `to_count` lines starts on the other side of a lone hunk
/// whose own side starts at `start` with `from_count` lines. (A zero-length
/// range is addressed by the line *before* it.)
fn shifted_start(start: u32, from_count: u32, to_count: u32) -> u32 {
    let first = if from_count == 0 { start + 1 } else { start };
    if to_count == 0 {
        first.saturating_sub(1)
    } else {
        first
    }
}

/// Header line for a hunk applied on its own. `git apply` uses the target
/// side's start as its search hint, so the side that will be matched
/// (old side forward, new side in reverse) keeps its real position and the
/// other is recomputed as if this were the only hunk.
pub fn lone_hunk_header(h: &Hunk, reverse: bool) -> String {
    let (old_start, new_start) = if reverse {
        (shifted_start(h.new_start, h.new_count, h.old_count), h.new_start)
    } else {
        (h.old_start, shifted_start(h.old_start, h.old_count, h.new_count))
    };
    let mut s = format!("@@ -{} +{} @@", range(old_start, h.old_count), range(new_start, h.new_count));
    if !h.section.is_empty() {
        s.push(' ');
        s.push_str(&h.section);
    }
    s
}

/// A complete patch that modifies `path` (repo-relative) by `hunk` only.
pub fn build_hunk_patch(path: &str, hunk: &Hunk, reverse: bool) -> Vec<u8> {
    let tab = if path.contains(' ') { "\t" } else { "" };
    let a = quote_path("a/", path);
    let b = quote_path("b/", path);
    let mut p: Vec<u8> = Vec::new();
    p.extend_from_slice(format!("diff --git {a} {b}\n--- {a}{tab}\n+++ {b}{tab}\n").as_bytes());
    p.extend_from_slice(lone_hunk_header(hunk, reverse).as_bytes());
    p.push(b'\n');
    for l in &hunk.lines {
        p.push(match l.kind {
            LineKind::Context => b' ',
            LineKind::Add => b'+',
            LineKind::Del => b'-',
        });
        p.extend_from_slice(&l.raw);
        p.push(b'\n');
        if l.no_newline {
            p.extend_from_slice(b"\\ No newline at end of file\n");
        }
    }
    p
}

/// `git apply` arguments for an action.
pub fn apply_args(action: HunkAction, hunk: &Hunk) -> Vec<&'static str> {
    let mut args = vec!["apply", "--whitespace=nowarn"];
    if action != HunkAction::Discard {
        args.push("--cached");
    }
    if action.reverse() {
        args.push("-R");
    }
    // Without context lines git would insist on matching at the file's
    // beginning/end; only zero-context hunks need the relaxed mode.
    if !hunk.has_context() {
        args.push("--unidiff-zero");
    }
    args.push("-");
    args
}

/// Apply one hunk of `path`'s diff. `git` must run at the repo top level.
pub fn apply_hunk(git: &Git, path: &str, hunk: &Hunk, action: HunkAction) -> Result<(), GitError> {
    let patch = build_hunk_patch(path, hunk, action.reverse());
    git.run_input(apply_args(action, hunk), &patch).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::super::cli::testutil::*;
    use super::super::diff::{parse_diff, FileDiff};
    use super::*;

    fn diff(g: &Git, cached: bool, path: &str) -> FileDiff {
        let mut args = vec!["diff", "--no-color", "--no-ext-diff", "--src-prefix=a/", "--dst-prefix=b/"];
        if cached {
            args.push("--cached");
        }
        args.extend(["--", path]);
        let out = g.run(&args).unwrap();
        parse_diff(&out).into_iter().next().unwrap_or_default()
    }

    fn numbered(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}\n")).collect()
    }

    #[test]
    fn quoting() {
        assert_eq!(quote_path("a/", "plain name.txt"), "a/plain name.txt");
        assert_eq!(quote_path("a/", "ünï.txt"), "a/ünï.txt");
        assert_eq!(quote_path("b/", "t\tx\"y\\z"), "\"b/t\\tx\\\"y\\\\z\"");
        assert_eq!(quote_path("a/", "bell\u{7}"), "\"a/bell\\007\"");
    }

    #[test]
    fn lone_headers() {
        let h = |os, oc, ns, nc| Hunk { old_start: os, old_count: oc, new_start: ns, new_count: nc, section: String::new(), lines: vec![] };
        // Second hunk in a file where the first added 5 lines.
        assert_eq!(lone_hunk_header(&h(20, 3, 25, 4), false), "@@ -20,3 +20,4 @@");
        assert_eq!(lone_hunk_header(&h(20, 3, 25, 4), true), "@@ -25,3 +25,4 @@");
        // Pure insertion / deletion with zero ranges.
        assert_eq!(lone_hunk_header(&h(5, 0, 9, 2), false), "@@ -5,0 +6,2 @@");
        assert_eq!(lone_hunk_header(&h(5, 2, 9, 0), false), "@@ -5,2 +4,0 @@");
        assert_eq!(lone_hunk_header(&h(5, 0, 9, 2), true), "@@ -8,0 +9,2 @@");
        assert_eq!(lone_hunk_header(&h(0, 0, 1, 3), false), "@@ -0,0 +1,3 @@");
        assert_eq!(lone_hunk_header(&h(1, 3, 0, 0), true), "@@ -1,3 +0,0 @@");
    }

    #[test]
    fn stage_unstage_discard_real_repo() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);
        let name = "dir/ünï code.txt";
        write(root, name, &numbered(30));
        commit_all(&g, "init");

        // Two separate hunks: insert 3 lines near the top, change one near the end.
        let mut lines: Vec<String> = numbered(30).lines().map(str::to_string).collect();
        lines.insert(2, "added a".into());
        lines.insert(3, "added b".into());
        lines.insert(4, "added c".into());
        lines[30] = "changed 28".into();
        write(root, name, &(lines.join("\n") + "\n"));

        let d = diff(&g, false, name);
        assert_eq!(d.hunks.len(), 2);

        // Stage only the second hunk (whose new_start is offset by +3).
        apply_hunk(&g, name, &d.hunks[1], HunkAction::Stage).unwrap();
        let cached = diff(&g, true, name);
        assert_eq!(cached.hunks.len(), 1);
        let added: Vec<String> = cached.hunks[0].lines.iter().filter(|l| l.kind == LineKind::Add).map(|l| l.display()).collect();
        assert_eq!(added, vec!["changed 28"]);
        let rest = diff(&g, false, name);
        assert_eq!(rest.hunks.len(), 1);
        assert_eq!(rest.hunks[0].stats(), (3, 0));

        // Stage the first one too, then unstage the second again.
        apply_hunk(&g, name, &rest.hunks[0], HunkAction::Stage).unwrap();
        let cached = diff(&g, true, name);
        assert_eq!(cached.hunks.len(), 2);
        apply_hunk(&g, name, &cached.hunks[1], HunkAction::Unstage).unwrap();
        let cached = diff(&g, true, name);
        assert_eq!(cached.hunks.len(), 1);
        assert_eq!(cached.hunks[0].stats(), (3, 0));
        let unstaged = diff(&g, false, name);
        assert_eq!(unstaged.hunks.len(), 1);
        assert_eq!(unstaged.hunks[0].stats(), (1, 1));

        // Discard the remaining worktree hunk: worktree == index now.
        apply_hunk(&g, name, &unstaged.hunks[0], HunkAction::Discard).unwrap();
        assert!(diff(&g, false, name).hunks.is_empty());
        let content = std::fs::read_to_string(root.join(name)).unwrap();
        assert!(content.contains("added b") && content.contains("line 28") && !content.contains("changed 28"));
    }

    #[test]
    fn repeated_context_lands_on_the_right_copy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);
        // Two identical blocks; change only the second one, and add lines
        // before it so the target position is offset.
        let block = "a\nb\nc\nd\ne\nf\ng\n";
        write(root, "f.txt", &format!("{block}{block}"));
        commit_all(&g, "init");
        write(root, "f.txt", &format!("x\ny\n{block}a\nb\nc\nD\ne\nf\ng\n"));
        let d = diff(&g, false, "f.txt");
        assert_eq!(d.hunks.len(), 2);
        apply_hunk(&g, "f.txt", &d.hunks[1], HunkAction::Stage).unwrap();
        let staged = String::from_utf8(g.run(["show", ":f.txt"]).unwrap()).unwrap();
        assert_eq!(staged, format!("{block}a\nb\nc\nD\ne\nf\ng\n"));
        // And unstage it again with everything else staged.
        g.run(["add", "f.txt"]).unwrap();
        let c = diff(&g, true, "f.txt");
        apply_hunk(&g, "f.txt", &c.hunks[1], HunkAction::Unstage).unwrap();
        let staged = String::from_utf8(g.run(["show", ":f.txt"]).unwrap()).unwrap();
        assert_eq!(staged, format!("x\ny\n{block}{block}"));
    }

    #[test]
    fn crlf_and_no_newline() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);
        write(root, "w.txt", "one\r\ntwo\r\nthree");
        commit_all(&g, "init");
        write(root, "w.txt", "one\r\nTWO\r\nthree\r\nfour");
        let d = diff(&g, false, "w.txt");
        assert_eq!(d.hunks.len(), 1);
        assert!(d.hunks[0].lines.iter().any(|l| l.no_newline));
        apply_hunk(&g, "w.txt", &d.hunks[0], HunkAction::Stage).unwrap();
        assert_eq!(g.run(["show", ":w.txt"]).unwrap(), b"one\r\nTWO\r\nthree\r\nfour");
        let c = diff(&g, true, "w.txt");
        apply_hunk(&g, "w.txt", &c.hunks[0], HunkAction::Unstage).unwrap();
        assert_eq!(g.run(["show", ":w.txt"]).unwrap(), b"one\r\ntwo\r\nthree");
        apply_hunk(&g, "w.txt", &d.hunks[0], HunkAction::Discard).unwrap();
        assert_eq!(std::fs::read(root.join("w.txt")).unwrap(), b"one\r\ntwo\r\nthree");
    }

    #[test]
    fn deletion_at_end_without_trailing_context() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);
        write(root, "e.txt", &numbered(10));
        commit_all(&g, "init");
        let tail: String = (2..=8).map(|i| format!("line {i}\n")).collect();
        write(root, "e.txt", &format!("line 1 changed\n{tail}"));
        let d = diff(&g, false, "e.txt");
        assert_eq!(d.hunks.len(), 2);
        apply_hunk(&g, "e.txt", &d.hunks[1], HunkAction::Stage).unwrap();
        assert_eq!(String::from_utf8(g.run(["show", ":e.txt"]).unwrap()).unwrap(), numbered(8));
    }

    #[cfg(unix)]
    #[test]
    fn special_characters_in_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let g = init_repo(root);
        let name = "we\"ird\\na\tme.txt";
        write(root, name, &numbered(3));
        commit_all(&g, "init");
        write(root, name, "line 1\nLINE 2\nline 3\n");
        let d = diff(&g, false, name);
        assert_eq!(d.path(), name);
        apply_hunk(&g, name, &d.hunks[0], HunkAction::Stage).unwrap();
        assert!(diff(&g, false, name).hunks.is_empty());
    }
}

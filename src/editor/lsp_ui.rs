//! LSP glue: position conversion, completion filtering and application,
//! snippet expansion, formatting edits and diagnostic navigation.

use super::buffer::{is_word_char, Buffer};
use crate::lsp::{CompletionItem, Diagnostic, Pos, Severity, TextEdit as LspEdit};
use fuzzy_matcher::skim::SkimMatcherV2;
use fuzzy_matcher::FuzzyMatcher;
use std::ops::Range;

/// LSP (line, char col) → byte offset (clamped).
pub fn pos_to_offset(buf: &Buffer, p: Pos) -> usize {
    buf.offset_of(p.line as usize, p.col as usize)
}

/// Byte offset → LSP (line, char col).
pub fn offset_to_pos(buf: &Buffer, off: usize) -> Pos {
    let (line, col) = buf.pos_of(off);
    Pos { line: line as u32, col: col as u32 }
}

/// Start of the identifier ending at `cursor`.
pub fn word_start(text: &str, cursor: usize) -> usize {
    let cursor = super::buffer::floor_boundary(text, cursor);
    cursor - text[..cursor].chars().rev().take_while(|c| is_word_char(*c)).map(char::len_utf8).sum::<usize>()
}

/// Expand LSP snippet syntax to plain text. Returns the text and the caret
/// position within it (`$0`, else the first tabstop), if any.
pub fn expand_snippet(s: &str) -> (String, Option<usize>) {
    let mut out = String::with_capacity(s.len());
    let mut stops: Vec<(u32, usize)> = Vec::new();
    expand_into(s, &mut out, &mut stops);
    let caret = stops
        .iter()
        .find(|(n, _)| *n == 0)
        .or_else(|| stops.iter().filter(|(n, _)| *n > 0).min_by_key(|(n, _)| *n))
        .map(|(_, at)| *at);
    (out, caret)
}

fn expand_into(s: &str, out: &mut String, stops: &mut Vec<(u32, usize)>) {
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => match chars.peek() {
                Some(&(_, n @ ('$' | '}' | '\\' | ','| '|'))) => {
                    out.push(n);
                    chars.next();
                }
                _ => out.push('\\'),
            },
            '$' => {
                let rest = &s[i + 1..];
                if let Some(digits) = rest.split(|ch: char| !ch.is_ascii_digit()).next().filter(|d| !d.is_empty()) {
                    stops.push((digits.parse().unwrap_or(0), out.len()));
                    for _ in 0..digits.len() {
                        chars.next();
                    }
                } else if rest.starts_with('{') {
                    // ${N}, ${N:default}, ${N|a,b|}, ${name:default}
                    let Some(close) = matching_brace(rest) else {
                        out.push('$');
                        continue;
                    };
                    let inner = &rest[1..close];
                    let num_len = inner.chars().take_while(char::is_ascii_digit).count();
                    let n: u32 = inner[..num_len].parse().unwrap_or(u32::MAX);
                    let body = &inner[num_len..];
                    if n != u32::MAX {
                        stops.push((n, out.len()));
                    }
                    if let Some(def) = body.strip_prefix(':') {
                        expand_into(def, out, stops);
                    } else if let Some(choices) = body.strip_prefix('|') {
                        let first = choices.trim_end_matches('|').split(',').next().unwrap_or("");
                        out.push_str(first);
                    }
                    // Skip `{...}`.
                    let end = i + 1 + close;
                    while chars.peek().is_some_and(|(j, _)| *j <= end) {
                        chars.next();
                    }
                } else if rest.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_') {
                    // Variable like $TM_FILENAME: drop it.
                    let n = rest.chars().take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_').count();
                    for _ in 0..n {
                        chars.next();
                    }
                } else {
                    out.push('$');
                }
            }
            _ => out.push(c),
        }
    }
}

/// Index of the `}` matching the `{` at `s[0]` (honoring nesting and escapes).
fn matching_brace(s: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// The edit that accepting `item` performs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionEdit {
    pub range: Range<usize>,
    pub text: String,
    /// Caret after applying (offset in the new text).
    pub caret: usize,
}

/// Compute the edit for accepting a completion at `cursor`. A server-provided
/// range is extended to the cursor if the user typed more since the request.
pub fn completion_edit(buf: &Buffer, cursor: usize, item: &CompletionItem) -> CompletionEdit {
    let raw = if item.insert_text.is_empty() { &item.label } else { &item.insert_text };
    let (text, caret_rel) = expand_snippet(raw);
    let cursor_line = buf.line_of(cursor);
    let fallback = word_start(buf.text(), cursor)..cursor;
    let range = match item.replace {
        Some((s, e)) => {
            let start = pos_to_offset(buf, s);
            let end = pos_to_offset(buf, e);
            if start <= cursor && buf.line_of(start) == cursor_line && end >= start {
                let end = if buf.line_of(end) == cursor_line { end.max(cursor) } else { cursor };
                start..end
            } else {
                fallback
            }
        }
        None => fallback,
    };
    let caret = range.start + caret_rel.unwrap_or(text.len());
    CompletionEdit { range, text, caret }
}

/// Indices of `items` matching `prefix`, best first. An empty prefix keeps the
/// server's order.
pub fn filter_items(items: &[CompletionItem], prefix: &str) -> Vec<usize> {
    if prefix.is_empty() {
        return (0..items.len()).collect();
    }
    let m = SkimMatcherV2::default().ignore_case();
    let lower = prefix.to_lowercase();
    let mut scored: Vec<(i64, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            let mut score = m.fuzzy_match(&it.label, prefix)?;
            if it.label.to_lowercase().starts_with(&lower) {
                score += 1000;
            }
            if it.label.starts_with(prefix) {
                score += 100;
            }
            Some((score, i))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(items[a.1].label.len().cmp(&items[b.1].label.len())).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, i)| i).collect()
}

/// Convert server formatting edits into buffer edits (sorted, overlaps dropped).
pub fn convert_edits(buf: &Buffer, edits: &[LspEdit]) -> Vec<(Range<usize>, String)> {
    let mut v: Vec<(Range<usize>, String)> = edits
        .iter()
        .map(|e| {
            let s = pos_to_offset(buf, e.start);
            let t = pos_to_offset(buf, e.end);
            (s.min(t)..s.max(t), e.new_text.replace("\r\n", "\n"))
        })
        .collect();
    v.sort_by_key(|e| (e.0.start, e.0.end));
    let mut out: Vec<(Range<usize>, String)> = Vec::with_capacity(v.len());
    for e in v {
        if out.last().is_some_and(|l| l.0.end > e.0.start) {
            continue;
        }
        out.push(e);
    }
    out
}

/// Should typing `typed` (just inserted before the caret) auto-trigger completion?
pub fn auto_trigger(line_before_caret: &str, typed: &str) -> bool {
    let mut it = typed.chars();
    let (Some(c), None) = (it.next(), it.next()) else { return false };
    let token_before = |s: &str| -> bool {
        let t = &s[word_start(s, s.len())..];
        !t.is_empty() && t.chars().all(|ch| ch.is_ascii_digit())
    };
    match c {
        // Not after a number like `1.`.
        '.' => !token_before(line_before_caret.strip_suffix('.').unwrap_or(line_before_caret)),
        ':' => line_before_caret.ends_with("::"),
        '>' => line_before_caret.ends_with("->"),
        c if is_word_char(c) => !token_before(line_before_caret),
        _ => false,
    }
}

/// Error and warning counts.
pub fn diag_counts(diags: &[Diagnostic]) -> (usize, usize) {
    let e = diags.iter().filter(|d| d.severity == Severity::Error).count();
    let w = diags.iter().filter(|d| d.severity == Severity::Warning).count();
    (e, w)
}

/// Next (or previous) diagnostic relative to `at`, wrapping around.
pub fn next_diagnostic(diags: &[Diagnostic], at: Pos, forward: bool) -> Option<&Diagnostic> {
    let mut sorted: Vec<&Diagnostic> = diags.iter().collect();
    sorted.sort_by_key(|d| d.start);
    if forward {
        sorted.iter().find(|d| d.start > at).or(sorted.first()).copied()
    } else {
        sorted.iter().rev().find(|d| d.start < at).or(sorted.last()).copied()
    }
}

/// Most severe diagnostic touching `line`.
pub fn line_severity(diags: &[Diagnostic], line: u32) -> Option<Severity> {
    let rank = |s: Severity| match s {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Info => 2,
        Severity::Hint => 3,
    };
    diags
        .iter()
        .filter(|d| d.start.line <= line && line <= d.end.line)
        .map(|d| d.severity)
        .min_by_key(|s| rank(*s))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, insert: &str, replace: Option<((u32, u32), (u32, u32))>) -> CompletionItem {
        CompletionItem {
            label: label.into(),
            detail: None,
            insert_text: insert.into(),
            replace: replace.map(|(a, b)| (Pos { line: a.0, col: a.1 }, Pos { line: b.0, col: b.1 })),
        }
    }

    fn apply(text: &str, e: &CompletionEdit) -> String {
        let mut s = text.to_string();
        s.replace_range(e.range.clone(), &e.text);
        s
    }

    #[test]
    fn char_column_conversions() {
        let b = Buffer::new("aé😀x\nü".into());
        assert_eq!(offset_to_pos(&b, 7), Pos { line: 0, col: 3 });
        assert_eq!(pos_to_offset(&b, Pos { line: 0, col: 3 }), 7);
        assert_eq!(pos_to_offset(&b, Pos { line: 0, col: 99 }), 8);
        assert_eq!(pos_to_offset(&b, Pos { line: 1, col: 1 }), 11);
        assert_eq!(pos_to_offset(&b, Pos { line: 9, col: 0 }), b.len());
        assert_eq!(offset_to_pos(&b, b.len()), Pos { line: 1, col: 1 });
    }

    #[test]
    fn completion_without_range_replaces_prefix() {
        let t = "let x = foo.ba";
        let b = Buffer::new(t.into());
        let e = completion_edit(&b, t.len(), &item("bar", "", None));
        assert_eq!(apply(t, &e), "let x = foo.bar");
        assert_eq!(e.caret, 15);
    }

    #[test]
    fn completion_with_range_extends_to_cursor() {
        // Requested at "foo.b" (range 4..5), user typed "a" since.
        let t = "foo.ba";
        let b = Buffer::new(t.into());
        let e = completion_edit(&b, 6, &item("bar", "bar", Some(((0, 4), (0, 5)))));
        assert_eq!(apply(t, &e), "foo.bar");
        // Range beyond the cursor (replace a whole word).
        let t = "foo.bxyz";
        let b = Buffer::new(t.into());
        let e = completion_edit(&b, 5, &item("bar", "bar", Some(((0, 4), (0, 8)))));
        assert_eq!(apply(t, &e), "foo.bar");
        assert_eq!(e.caret, 7);
        // Unicode columns.
        let t = "é.ü";
        let b = Buffer::new(t.into());
        let e = completion_edit(&b, t.len(), &item("über", "über", Some(((0, 2), (0, 3)))));
        assert_eq!(apply(t, &e), "é.über");
        // Bogus range (after the cursor) falls back to the prefix.
        let t = "ab";
        let b = Buffer::new(t.into());
        let e = completion_edit(&b, 2, &item("abc", "abc", Some(((3, 0), (3, 1)))));
        assert_eq!(apply(t, &e), "abc");
    }

    #[test]
    fn snippets() {
        assert_eq!(expand_snippet("foo($1)$0"), ("foo()".into(), Some(5)));
        assert_eq!(expand_snippet("foo(${1:x}, ${2:y})"), ("foo(x, y)".into(), Some(4)));
        assert_eq!(expand_snippet("plain"), ("plain".into(), None));
        assert_eq!(expand_snippet("a\\$b"), ("a$b".into(), None));
        assert_eq!(expand_snippet("${1|one,two|}"), ("one".into(), Some(0)));
        assert_eq!(expand_snippet("${1:outer ${2:inner}}"), ("outer inner".into(), Some(0)));
        assert_eq!(expand_snippet("x$TM_FILENAME"), ("x".into(), None));
        assert_eq!(expand_snippet("cost $"), ("cost $".into(), None));
        assert_eq!(expand_snippet("${unterminated"), ("${unterminated".into(), None));
        assert_eq!(expand_snippet("fn ${1:name}() {\n\t$0\n}"), ("fn name() {\n\t\n}".into(), Some(13)));
        let t = "x.";
        let b = Buffer::new(t.into());
        let e = completion_edit(&b, 2, &item("len", "len()$0", None));
        assert_eq!(apply(t, &e), "x.len()");
        assert_eq!(e.caret, 7);
    }

    #[test]
    fn filtering() {
        let items = vec![item("foo_bar", "", None), item("bar", "", None), item("barrier", "", None), item("Baz", "", None)];
        let f = filter_items(&items, "bar");
        assert_eq!(f[0], 1);
        assert_eq!(f[1], 2);
        assert!(f.contains(&0));
        assert!(!f.contains(&3));
        assert_eq!(filter_items(&items, "").len(), 4);
        assert_eq!(filter_items(&items, "ba")[..3], [1, 3, 2]);
    }

    #[test]
    fn formatting_edits() {
        let b = Buffer::new("a  =  1\nb".into());
        let edits = vec![
            LspEdit { start: Pos { line: 0, col: 1 }, end: Pos { line: 0, col: 3 }, new_text: " ".into() },
            LspEdit { start: Pos { line: 0, col: 4 }, end: Pos { line: 0, col: 6 }, new_text: " ".into() },
            LspEdit { start: Pos { line: 0, col: 2 }, end: Pos { line: 0, col: 5 }, new_text: "x".into() },
        ];
        let c = convert_edits(&b, &edits);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0], (1..3, " ".into()));
        assert_eq!(c[1], (4..6, " ".into()));
    }

    #[test]
    fn triggers() {
        assert!(auto_trigger("foo.", "."));
        assert!(!auto_trigger("1.", "."));
        assert!(auto_trigger("a1.", "."));
        assert!(auto_trigger("std::", ":"));
        assert!(!auto_trigger("a:", ":"));
        assert!(auto_trigger("p->", ">"));
        assert!(auto_trigger("fo", "o"));
        assert!(!auto_trigger("x ", " "));
        assert!(!auto_trigger("12", "2"));
        assert!(auto_trigger("x1", "1"));
        assert!(!auto_trigger("ab", "ab"));
    }

    #[test]
    fn diagnostics_navigation() {
        let d = |l: u32, c: u32, s: Severity| Diagnostic {
            start: Pos { line: l, col: c },
            end: Pos { line: l, col: c + 1 },
            severity: s,
            message: String::new(),
            source: None,
        };
        let diags = vec![d(5, 0, Severity::Warning), d(1, 2, Severity::Error), d(9, 0, Severity::Hint)];
        assert_eq!(diag_counts(&diags), (1, 1));
        let p = |l, c| Pos { line: l, col: c };
        assert_eq!(next_diagnostic(&diags, p(0, 0), true).map(|d| d.start.line), Some(1));
        assert_eq!(next_diagnostic(&diags, p(1, 2), true).map(|d| d.start.line), Some(5));
        assert_eq!(next_diagnostic(&diags, p(9, 0), true).map(|d| d.start.line), Some(1));
        assert_eq!(next_diagnostic(&diags, p(1, 2), false).map(|d| d.start.line), Some(9));
        assert_eq!(next_diagnostic(&[], p(0, 0), true), None);
        assert_eq!(line_severity(&diags, 1), Some(Severity::Error));
        assert_eq!(line_severity(&diags, 2), None);
    }
}

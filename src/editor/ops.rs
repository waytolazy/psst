//! Pure editing operations: each takes the buffer and selection and returns an
//! [`EditPlan`] (edits against the current text + the selection afterwards).

use super::buffer::{is_word_char, next_boundary, prev_boundary, Buffer, Selection};
use super::lang::CommentStyle;
use std::ops::Range;

/// Edits (ranges in the current text, non-overlapping) and the selection to set
/// afterwards (offsets in the new text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditPlan {
    pub edits: Vec<(Range<usize>, String)>,
    pub sel: Selection,
}

/// Indentation style.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indent {
    pub use_tabs: bool,
    /// Tab size / number of spaces per level (>= 1).
    pub width: usize,
}

impl Indent {
    /// Text for one indentation level.
    pub fn unit(&self) -> String {
        if self.use_tabs {
            "\t".into()
        } else {
            " ".repeat(self.width.max(1))
        }
    }
}

/// Display column of the end of `prefix`, expanding tabs.
pub fn display_col(prefix: &str, tab: usize) -> usize {
    let tab = tab.max(1);
    prefix.chars().fold(0, |col, c| if c == '\t' { col + tab - col % tab } else { col + 1 })
}

/// Lines touched by the selection. A multi-line selection ending at column 0
/// does not include that last line.
pub fn selected_lines(buf: &Buffer, sel: Selection) -> Range<usize> {
    let r = sel.range();
    let first = buf.line_of(r.start);
    let mut last = buf.line_of(r.end);
    if last > first && r.end == buf.line_start(last) {
        last -= 1;
    }
    first..last + 1
}

/// Map an offset through sorted, non-overlapping edits. An insertion exactly at
/// `off` pushes it right unless `stick_left`.
pub fn map_offset(off: usize, edits: &[(Range<usize>, String)], stick_left: bool) -> usize {
    let mut shift: isize = 0;
    for (r, t) in edits {
        let grow = t.len() as isize - r.len() as isize;
        if r.start == r.end && r.start == off {
            if !stick_left {
                shift += grow;
            }
            continue;
        }
        if r.end <= off {
            shift += grow;
        } else if r.start < off {
            return (r.start as isize + shift).max(0) as usize;
        } else {
            break;
        }
    }
    (off as isize + shift).max(0) as usize
}

/// Map a selection through edits: a non-empty selection keeps insertions at its
/// start outside (so whole-line selections stay whole).
pub fn map_selection(sel: Selection, edits: &[(Range<usize>, String)]) -> Selection {
    let mut sorted: Vec<(Range<usize>, String)> = edits.to_vec();
    sorted.sort_by_key(|e| e.0.start);
    if sel.is_empty() {
        return Selection::caret(map_offset(sel.head, &sorted, false));
    }
    let lo_is_anchor = sel.anchor < sel.head;
    let r = sel.range();
    let lo = map_offset(r.start, &sorted, true);
    let hi = map_offset(r.end, &sorted, false);
    if lo_is_anchor {
        Selection::new(lo, hi)
    } else {
        Selection::new(hi, lo)
    }
}

fn plan(edits: Vec<(Range<usize>, String)>, sel: Selection) -> Option<EditPlan> {
    if edits.is_empty() {
        return None;
    }
    let sel = map_selection(sel, &edits);
    Some(EditPlan { edits, sel })
}

/// Indent every selected line by one level (blank lines are skipped unless it
/// is the only line).
pub fn indent(buf: &Buffer, sel: Selection, ind: Indent) -> Option<EditPlan> {
    let lines = selected_lines(buf, sel);
    let single = lines.len() == 1;
    let unit = ind.unit();
    let edits = lines
        .filter(|&l| single || !buf.line(l).trim().is_empty())
        .map(|l| {
            let s = buf.line_start(l);
            (s..s, unit.clone())
        })
        .collect();
    plan(edits, sel)
}

/// Bytes of leading indentation removable by one outdent step.
fn outdent_len(line: &str, width: usize) -> usize {
    if line.starts_with('\t') {
        return 1;
    }
    let spaces = line.bytes().take(width.max(1)).take_while(|b| *b == b' ').count();
    if spaces < width && line[spaces..].starts_with('\t') {
        spaces + 1
    } else {
        spaces
    }
}

/// Remove one indentation level from every selected line.
pub fn outdent(buf: &Buffer, sel: Selection, ind: Indent) -> Option<EditPlan> {
    let edits = selected_lines(buf, sel)
        .filter_map(|l| {
            let n = outdent_len(buf.line(l), ind.width);
            let s = buf.line_start(l);
            (n > 0).then(|| (s..s + n, String::new()))
        })
        .collect();
    plan(edits, sel)
}

/// Tab key: indent a multi-line selection, otherwise insert one level
/// (spaces up to the next tab stop).
pub fn tab(buf: &Buffer, sel: Selection, ind: Indent) -> Option<EditPlan> {
    let r = sel.range();
    if buf.line_of(r.start) != buf.line_of(r.end) {
        return indent(buf, sel, ind);
    }
    let text = if ind.use_tabs {
        "\t".to_string()
    } else {
        let line = buf.line_of(r.start);
        let col = display_col(&buf.text()[buf.line_start(line)..r.start], ind.width);
        " ".repeat(ind.width - col % ind.width.max(1))
    };
    let caret = r.start + text.len();
    Some(EditPlan { edits: vec![(r, text)], sel: Selection::caret(caret) })
}

fn closer_for(c: char) -> Option<char> {
    match c {
        '{' => Some('}'),
        '[' => Some(']'),
        '(' => Some(')'),
        _ => None,
    }
}

/// Enter: newline keeping the current indentation, one more level after an
/// opening bracket (or `:` when `colon_indents`), splitting `{|}` onto three lines.
pub fn newline(buf: &Buffer, sel: Selection, ind: Indent, colon_indents: bool) -> EditPlan {
    let text = buf.text();
    let r = sel.range();
    let line = buf.line_of(r.start);
    let ls = buf.line_start(line);
    let before = &text[ls..r.start];
    let end_line_end = buf.line_end(buf.line_of(r.end));
    let after = &text[r.end..end_line_end];
    let base: String = before.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
    let opener = before.trim_end().chars().last();
    let extra = opener.is_some_and(|c| closer_for(c).is_some() || (colon_indents && c == ':'));
    let closer_follows = opener
        .and_then(closer_for)
        .is_some_and(|close| after.trim_start().starts_with(close));
    let in_indent = before.trim().is_empty();
    // Whitespace right after the caret would otherwise end up before the new
    // line's content (unless the caret is inside the indentation, where the
    // rest of the indentation moves down with the text).
    let after_ws = if in_indent { 0 } else { after.len() - after.trim_start_matches([' ', '\t']).len() };
    let mut start = r.start;
    if in_indent {
        // Don't leave trailing whitespace on the line we leave.
        start = ls;
    }
    let range = start..r.end + after_ws;
    let (ins, caret_off) = if extra {
        let inner = format!("{base}{}", ind.unit());
        if closer_follows {
            (format!("\n{inner}\n{base}"), 1 + inner.len())
        } else {
            let s = format!("\n{inner}");
            let n = s.len();
            (s, n)
        }
    } else {
        let s = format!("\n{base}");
        let n = s.len();
        (s, n)
    };
    EditPlan { edits: vec![(range, ins)], sel: Selection::caret(start + caret_off) }
}

/// Type `ch`, replacing the selection. A closing bracket typed on a
/// whitespace-only line removes one indentation level first.
pub fn type_char(buf: &Buffer, sel: Selection, ch: char, ind: Indent) -> EditPlan {
    let r = sel.range();
    let line = buf.line_of(r.start);
    let ls = buf.line_start(line);
    let before = &buf.text()[ls..r.start];
    if matches!(ch, '}' | ']' | ')') && !before.is_empty() && before.trim().is_empty() {
        let n = outdent_len(before, ind.width);
        if n > 0 {
            let new_indent = &before[n..];
            let ins = format!("{new_indent}{ch}");
            let caret = ls + ins.len();
            return EditPlan { edits: vec![(ls..r.end, ins)], sel: Selection::caret(caret) };
        }
    }
    let s = ch.to_string();
    EditPlan { edits: vec![(r.clone(), s)], sel: Selection::caret(r.start + ch.len_utf8()) }
}

/// Backspace: deletes the selection, or back to the previous tab stop inside
/// space indentation, or the previous char.
pub fn backspace(buf: &Buffer, sel: Selection, ind: Indent) -> Option<EditPlan> {
    let r = sel.range();
    if !r.is_empty() {
        return Some(EditPlan { edits: vec![(r.clone(), String::new())], sel: Selection::caret(r.start) });
    }
    if r.start == 0 {
        return None;
    }
    let ls = buf.line_start(buf.line_of(r.start));
    let before = &buf.text()[ls..r.start];
    let start = if !ind.use_tabs && !before.is_empty() && before.bytes().all(|b| b == b' ') {
        let col = before.len();
        let n = match col % ind.width.max(1) {
            0 => ind.width.max(1),
            m => m,
        };
        r.start - n.min(col)
    } else {
        prev_boundary(buf.text(), r.start)
    };
    Some(EditPlan { edits: vec![(start..r.start, String::new())], sel: Selection::caret(start) })
}

/// Delete key: the selection or the next char.
pub fn delete_forward(buf: &Buffer, sel: Selection) -> Option<EditPlan> {
    let r = sel.range();
    let end = if r.is_empty() { next_boundary(buf.text(), r.start) } else { r.end };
    if end == r.start {
        return None;
    }
    Some(EditPlan { edits: vec![(r.start..end, String::new())], sel: Selection::caret(r.start) })
}

/// Delete from `to` to the caret (word/line deletes), or the selection.
pub fn delete_to(buf: &Buffer, sel: Selection, to: usize) -> Option<EditPlan> {
    let r = if sel.is_empty() {
        let to = buf.clamp(to);
        sel.head.min(to)..sel.head.max(to)
    } else {
        sel.range()
    };
    if r.is_empty() {
        return None;
    }
    Some(EditPlan { edits: vec![(r.clone(), String::new())], sel: Selection::caret(r.start) })
}

/// Toggle line comments on the selected lines (block comments per line for
/// languages without line comments).
pub fn toggle_comment(buf: &Buffer, sel: Selection, style: &CommentStyle) -> Option<EditPlan> {
    let lines: Vec<usize> = selected_lines(buf, sel).collect();
    let non_blank: Vec<usize> = lines.iter().copied().filter(|&l| !buf.line(l).trim().is_empty()).collect();
    // Same notion of indent as the `trim*` checks below (Unicode whitespace),
    // so the edit offsets always land on the token or the first non-space char.
    let indent_len = |l: usize| {
        let line = buf.line(l);
        line.len() - line.trim_start().len()
    };
    let mut edits = Vec::new();
    if let Some(tok) = style.line {
        if non_blank.is_empty() {
            let l = lines[0];
            let at = buf.line_start(l) + indent_len(l);
            edits.push((at..at, format!("{tok} ")));
            return plan(edits, sel);
        }
        let commented = non_blank.iter().all(|&l| buf.line(l).trim_start().starts_with(tok));
        if commented {
            for &l in &non_blank {
                let at = buf.line_start(l) + indent_len(l);
                let rest = buf.text().get(at + tok.len()..buf.line_end(l)).unwrap_or("");
                let n = tok.len() + usize::from(rest.starts_with(' '));
                edits.push((at..at + n, String::new()));
            }
        } else {
            let min = non_blank.iter().map(|&l| indent_len(l)).min().unwrap_or(0);
            for &l in &non_blank {
                let at = buf.line_start(l) + min;
                edits.push((at..at, format!("{tok} ")));
            }
        }
        return plan(edits, sel);
    }
    let (open, close) = style.block?;
    if non_blank.is_empty() {
        return None;
    }
    let commented = non_blank.iter().all(|&l| {
        let t = buf.line(l).trim();
        t.len() >= open.len() + close.len() && t.starts_with(open) && t.ends_with(close)
    });
    for &l in &non_blank {
        let line = buf.line(l);
        let ls = buf.line_start(l);
        let at = ls + indent_len(l);
        let end = ls + line.trim_end().len();
        if commented {
            let inner = &buf.text()[at + open.len()..end - close.len()];
            let lead = usize::from(inner.starts_with(' '));
            let trail = usize::from(inner.len() > lead && inner.ends_with(' '));
            edits.push((at..at + open.len() + lead, String::new()));
            edits.push((end - close.len() - trail..end, String::new()));
        } else {
            edits.push((at..at, format!("{open} ")));
            edits.push((end..end, format!(" {close}")));
        }
    }
    plan(edits, sel)
}

/// Move the selected lines up or down by one line.
pub fn move_lines(buf: &Buffer, sel: Selection, up: bool) -> Option<EditPlan> {
    let lines = selected_lines(buf, sel);
    let (a, b) = (lines.start, lines.end - 1);
    let text = buf.text();
    let block = &text[buf.line_start(a)..buf.line_end(b)];
    let (range, new, shift): (Range<usize>, String, isize) = if up {
        if a == 0 {
            return None;
        }
        let prev = buf.line(a - 1);
        (buf.line_start(a - 1)..buf.line_end(b), format!("{block}\n{prev}"), -(prev.len() as isize + 1))
    } else {
        if b + 1 >= buf.line_count() {
            return None;
        }
        let next = buf.line(b + 1);
        (buf.line_start(a)..buf.line_end(b + 1), format!("{next}\n{block}"), next.len() as isize + 1)
    };
    let mv = |o: usize| (o as isize + shift).max(0) as usize;
    Some(EditPlan { edits: vec![(range, new)], sel: Selection::new(mv(sel.anchor), mv(sel.head)) })
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Class {
    Space,
    Word,
    Punct,
}

fn class(c: char) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if is_word_char(c) {
        Class::Word
    } else {
        Class::Punct
    }
}

/// Range of the word (or whitespace/punctuation run) at `off` (double-click).
pub fn word_range_at(text: &str, off: usize) -> Range<usize> {
    let off = super::buffer::floor_boundary(text, off);
    let at = text[off..].chars().next().filter(|c| *c != '\n');
    let before = text[..off].chars().next_back().filter(|c| *c != '\n');
    let cls = match (at, before) {
        (Some(c), Some(b)) if class(c) != Class::Word && class(b) == Class::Word => Class::Word,
        (Some(c), _) => class(c),
        (None, Some(b)) => class(b),
        (None, None) => return off..off,
    };
    let same = |c: char| c != '\n' && class(c) == cls;
    let start = off - text[..off].chars().rev().take_while(|c| same(*c)).map(char::len_utf8).sum::<usize>();
    let end = off + text[off..].chars().take_while(|c| same(*c)).map(char::len_utf8).sum::<usize>();
    start..end
}

/// Ctrl/Alt+Left: start of the previous word.
pub fn word_left(text: &str, off: usize) -> usize {
    let off = super::buffer::floor_boundary(text, off);
    let mut it = text[..off].char_indices().rev().peekable();
    // Skip whitespace (one newline at most counts as a stop).
    let mut pos = off;
    while let Some(&(i, c)) = it.peek() {
        if c == '\n' {
            if pos == off {
                return i;
            }
            return pos;
        }
        if !c.is_whitespace() {
            break;
        }
        pos = i;
        it.next();
    }
    let Some(&(_, first)) = it.peek() else { return pos };
    let cls = class(first);
    while let Some(&(i, c)) = it.peek() {
        if class(c) != cls || c == '\n' {
            break;
        }
        pos = i;
        it.next();
    }
    pos
}

/// Ctrl/Alt+Right: end of the next word.
pub fn word_right(text: &str, off: usize) -> usize {
    let off = super::buffer::floor_boundary(text, off);
    let mut it = text[off..].char_indices().peekable();
    let mut pos = off;
    while let Some(&(i, c)) = it.peek() {
        if c == '\n' {
            if pos == off {
                return off + i + 1;
            }
            return pos;
        }
        if !c.is_whitespace() {
            break;
        }
        pos = off + i + c.len_utf8();
        it.next();
    }
    let Some(&(_, first)) = it.peek() else { return pos };
    let cls = class(first);
    while let Some(&(i, c)) = it.peek() {
        if class(c) != cls || c == '\n' {
            break;
        }
        pos = off + i + c.len_utf8();
        it.next();
    }
    pos
}

/// Smart Home: first non-blank of the line, or column 0 if already there.
pub fn smart_home(buf: &Buffer, off: usize) -> usize {
    let line = buf.line_of(off);
    let ls = buf.line_start(line);
    let first = ls + buf.indent_of(line).len();
    if off == first {
        ls
    } else {
        first
    }
}

/// Detect the indentation style of a text (`None` if it has no indented lines).
pub fn detect_indent(text: &str) -> Option<Indent> {
    let (mut tabs, mut spaces) = (0usize, 0usize);
    let mut widths = [0usize; 9];
    let mut prev = 0usize;
    for line in text.lines().take(10_000) {
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with('\t') {
            tabs += 1;
            prev = 0;
            continue;
        }
        let n = line.bytes().take_while(|b| *b == b' ').count();
        if n > 0 && !line[n..].starts_with('*') {
            spaces += 1;
        }
        let d = n.abs_diff(prev);
        if (2..=8).contains(&d) {
            widths[d] += 1;
        }
        prev = n;
    }
    if tabs == 0 && spaces == 0 {
        return None;
    }
    if tabs > spaces {
        return Some(Indent { use_tabs: true, width: 4 });
    }
    let width = [2usize, 4, 8, 3]
        .into_iter()
        .max_by_key(|w| (widths[*w], usize::from(*w == 4)))
        .filter(|w| widths[*w] > 0)
        .unwrap_or(4);
    Some(Indent { use_tabs: false, width })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SP4: Indent = Indent { use_tabs: false, width: 4 };
    const TAB: Indent = Indent { use_tabs: true, width: 4 };

    fn apply(text: &str, p: &EditPlan) -> String {
        let mut s = text.to_string();
        let mut edits = p.edits.clone();
        edits.sort_by_key(|e| std::cmp::Reverse(e.0.start));
        for (r, t) in edits {
            s.replace_range(r, &t);
        }
        s
    }

    fn run(text: &str, sel: Selection, f: impl Fn(&Buffer, Selection) -> Option<EditPlan>) -> (String, Selection) {
        let b = Buffer::new(text.into());
        let p = f(&b, sel).expect("plan");
        (apply(text, &p), p.sel)
    }

    #[test]
    fn indent_selection() {
        let t = "a\n\nb\nc";
        // a..b selected (ends at col 0 of line "c": excluded)
        let (s, sel) = run(t, Selection::new(0, 5), |b, s| indent(b, s, SP4));
        assert_eq!(s, "    a\n\n    b\nc");
        assert_eq!(sel, Selection::new(0, 13));
        let (s, sel) = run(t, Selection::caret(1), |b, s| indent(b, s, TAB));
        assert_eq!(s, "\ta\n\nb\nc");
        assert_eq!(sel, Selection::caret(2));
    }

    #[test]
    fn outdent_selection() {
        let t = "    a\n  b\n\tc\nd";
        let (s, sel) = run(t, Selection::new(0, t.len()), |b, s| outdent(b, s, SP4));
        assert_eq!(s, "a\nb\nc\nd");
        assert_eq!(sel, Selection::new(0, 7));
        // Caret inside removed indentation clamps to line start.
        let (s, sel) = run("      x", Selection::caret(2), |b, s| outdent(b, s, SP4));
        assert_eq!(s, "  x");
        assert_eq!(sel, Selection::caret(0));
        let b = Buffer::new("x".into());
        assert!(outdent(&b, Selection::caret(0), SP4).is_none());
        // Reversed selection keeps its direction.
        let (_, sel) = run("    a\n    b", Selection::new(11, 0), |b, s| outdent(b, s, SP4));
        assert_eq!(sel, Selection::new(3, 0));
    }

    #[test]
    fn tab_inserts_to_next_stop() {
        let (s, sel) = run("ab", Selection::caret(2), |b, s| tab(b, s, SP4));
        assert_eq!(s, "ab  ");
        assert_eq!(sel, Selection::caret(4));
        let (s, _) = run("\tx", Selection::caret(2), |b, s| tab(b, s, SP4));
        assert_eq!(s, "\tx   ");
        let (s, _) = run("ab", Selection::caret(1), |b, s| tab(b, s, TAB));
        assert_eq!(s, "a\tb");
        let (s, _) = run("a\nb", Selection::new(0, 3), |b, s| tab(b, s, SP4));
        assert_eq!(s, "    a\n    b");
    }

    #[test]
    fn newline_indents() {
        let b = Buffer::new("    foo".into());
        let p = newline(&b, Selection::caret(7), SP4, false);
        assert_eq!(apply("    foo", &p), "    foo\n    ");
        assert_eq!(p.sel, Selection::caret(12));

        let t = "fn x() {}";
        let b = Buffer::new(t.into());
        let p = newline(&b, Selection::caret(8), SP4, false);
        assert_eq!(apply(t, &p), "fn x() {\n    \n}");
        assert_eq!(p.sel, Selection::caret(13));

        let t = "if x:";
        let b = Buffer::new(t.into());
        assert_eq!(apply(t, &newline(&b, Selection::caret(5), SP4, true)), "if x:\n    ");
        assert_eq!(apply(t, &newline(&b, Selection::caret(5), SP4, false)), "if x:\n");

        // Whitespace-only line is cleared.
        let t = "  a\n    ";
        let b = Buffer::new(t.into());
        let p = newline(&b, Selection::caret(8), SP4, false);
        assert_eq!(apply(t, &p), "  a\n\n    ");
        assert_eq!(p.sel, Selection::caret(9));

        // Whitespace after the caret is dropped; selection replaced.
        let t = "a   b";
        let b = Buffer::new(t.into());
        assert_eq!(apply(t, &newline(&b, Selection::caret(1), SP4, false)), "a\nb");
        assert_eq!(apply(t, &newline(&b, Selection::new(0, 5), SP4, false)), "\n");
        // Caret inside the indentation: the text keeps its indentation.
        let t = "    foo";
        let b = Buffer::new(t.into());
        let p = newline(&b, Selection::caret(0), SP4, false);
        assert_eq!(apply(t, &p), "\n    foo");
        assert_eq!(p.sel, Selection::caret(1));
        let p = newline(&b, Selection::caret(2), SP4, false);
        assert_eq!(apply(t, &p), "\n    foo");
        assert_eq!(p.sel, Selection::caret(3));
    }

    #[test]
    fn closing_bracket_outdents() {
        let t = "{\n        ";
        let b = Buffer::new(t.into());
        let p = type_char(&b, Selection::caret(t.len()), '}', SP4);
        assert_eq!(apply(t, &p), "{\n    }");
        assert_eq!(p.sel, Selection::caret(7));
        let b = Buffer::new("x".into());
        let p = type_char(&b, Selection::caret(1), '}', SP4);
        assert_eq!(apply("x", &p), "x}");
        let b = Buffer::new("é".into());
        let p = type_char(&b, Selection::new(0, 2), 'ü', SP4);
        assert_eq!(apply("é", &p), "ü");
        assert_eq!(p.sel, Selection::caret(2));
    }

    #[test]
    fn backspace_rules() {
        let (s, sel) = run("        x", Selection::caret(8), |b, s| backspace(b, s, SP4));
        assert_eq!(s, "    x");
        assert_eq!(sel, Selection::caret(4));
        let (s, _) = run("      x", Selection::caret(6), |b, s| backspace(b, s, SP4));
        assert_eq!(s, "    x");
        let (s, sel) = run("aé", Selection::caret(3), |b, s| backspace(b, s, SP4));
        assert_eq!(s, "a");
        assert_eq!(sel, Selection::caret(1));
        let b = Buffer::new("x".into());
        assert!(backspace(&b, Selection::caret(0), SP4).is_none());
        let (s, _) = run("a\nb", Selection::caret(2), |b, s| backspace(b, s, SP4));
        assert_eq!(s, "ab");
        let (s, _) = run("éa", Selection::caret(0), delete_forward);
        assert_eq!(s, "a");
        let (s, _) = run("foo bar", Selection::caret(7), |b, s| delete_to(b, s, word_left(b.text(), 7)));
        assert_eq!(s, "foo ");
    }

    #[test]
    fn comment_toggle_line() {
        let rust = CommentStyle { line: Some("//"), block: Some(("/*", "*/")) };
        let t = "fn a() {\n    x();\n\n    y();\n}";
        let b = Buffer::new(t.into());
        let sel = Selection::new(9, 28);
        let p = toggle_comment(&b, sel, &rust).unwrap();
        let s = apply(t, &p);
        assert_eq!(s, "fn a() {\n    // x();\n\n    // y();\n}");
        let b2 = Buffer::new(s.clone());
        let p2 = toggle_comment(&b2, p.sel, &rust).unwrap();
        assert_eq!(apply(&s, &p2), t);

        // Mixed indentation comments at the minimum indent.
        let t = "  a\n    b";
        let (s, _) = run(t, Selection::new(0, t.len()), |b, s| toggle_comment(b, s, &rust));
        assert_eq!(s, "  // a\n  //   b");

        let py = CommentStyle { line: Some("#"), block: None };
        let (s, sel) = run("x = 1", Selection::caret(0), |b, s| toggle_comment(b, s, &py));
        assert_eq!(s, "# x = 1");
        assert_eq!(sel, Selection::caret(2));
        let (s, _) = run("#x", Selection::caret(0), |b, s| toggle_comment(b, s, &py));
        assert_eq!(s, "x");
        // Partially commented → comment all.
        let (s, _) = run("# a\nb", Selection::new(0, 5), |b, s| toggle_comment(b, s, &py));
        assert_eq!(s, "# # a\n# b");
        // Blank line.
        let (s, _) = run("    ", Selection::caret(4), |b, s| toggle_comment(b, s, &py));
        assert_eq!(s, "    # ");
    }

    #[test]
    fn comment_toggle_unicode_indent() {
        // Unicode whitespace before the token must not split a char or misplace the edit.
        let rust = CommentStyle { line: Some("//"), block: Some(("/*", "*/")) };
        let (s, _) = run("\u{3000}// foo", Selection::caret(0), |b, s| toggle_comment(b, s, &rust));
        assert_eq!(s, "\u{3000}foo");
        let (s, _) = run("\u{a0}foo", Selection::caret(0), |b, s| toggle_comment(b, s, &rust));
        assert_eq!(s, "\u{a0}// foo");
        let css = CommentStyle { line: None, block: Some(("/*", "*/")) };
        let (s, _) = run("\u{3000}/* a */", Selection::caret(0), |b, s| toggle_comment(b, s, &css));
        assert_eq!(s, "\u{3000}a");
        let (s, _) = run("\u{a0}a", Selection::caret(0), |b, s| toggle_comment(b, s, &css));
        assert_eq!(s, "\u{a0}/* a */");
    }

    #[test]
    fn comment_toggle_block() {
        let css = CommentStyle { line: None, block: Some(("/*", "*/")) };
        let t = "a {}\n  b: c;";
        let (s, _) = run(t, Selection::new(0, t.len()), |b, s| toggle_comment(b, s, &css));
        assert_eq!(s, "/* a {} */\n  /* b: c; */");
        let (s2, _) = run(&s, Selection::new(0, s.len()), |b, s| toggle_comment(b, s, &css));
        assert_eq!(s2, t);
        let html = CommentStyle { line: None, block: Some(("<!--", "-->")) };
        let (s, _) = run("<p>", Selection::caret(0), |b, s| toggle_comment(b, s, &html));
        assert_eq!(s, "<!-- <p> -->");
        let none = CommentStyle { line: None, block: None };
        let b = Buffer::new("x".into());
        assert!(toggle_comment(&b, Selection::caret(0), &none).is_none());
    }

    #[test]
    fn move_lines_up_down() {
        let t = "a\nb\nc";
        let (s, sel) = run(t, Selection::caret(2), |b, s| move_lines(b, s, true));
        assert_eq!(s, "b\na\nc");
        assert_eq!(sel, Selection::caret(0));
        let (s, sel) = run(t, Selection::caret(2), |b, s| move_lines(b, s, false));
        assert_eq!(s, "a\nc\nb");
        assert_eq!(sel, Selection::caret(4));
        let b = Buffer::new(t.into());
        assert!(move_lines(&b, Selection::caret(0), true).is_none());
        assert!(move_lines(&b, Selection::caret(4), false).is_none());
        let (s, sel) = run("x\nab\ncd\ny", Selection::new(2, 7), |b, s| move_lines(b, s, true));
        assert_eq!(s, "ab\ncd\nx\ny");
        assert_eq!(sel, Selection::new(0, 5));
    }

    #[test]
    fn words() {
        let t = "foo.bar  baz\nqux";
        assert_eq!(word_range_at(t, 1), 0..3);
        assert_eq!(word_range_at(t, 3), 0..3);
        assert_eq!(word_range_at(t, 4), 4..7);
        assert_eq!(word_range_at(t, 8), 7..9);
        assert_eq!(word_range_at("héllo wörld", 8), 7..13);
        assert_eq!(word_range_at("", 0), 0..0);
        assert_eq!(word_right(t, 0), 3);
        assert_eq!(word_right(t, 3), 4);
        assert_eq!(word_right(t, 7), 12);
        assert_eq!(word_right(t, 12), 13);
        assert_eq!(word_left(t, 12), 9);
        assert_eq!(word_left(t, 9), 4);
        assert_eq!(word_left(t, 13), 12);
        assert_eq!(word_left(t, 0), 0);
        assert_eq!(word_left("ab", 2), 0);
    }

    #[test]
    fn home_and_cols() {
        let b = Buffer::new("x\n   abc".into());
        assert_eq!(smart_home(&b, 8), 5);
        assert_eq!(smart_home(&b, 5), 2);
        assert_eq!(display_col("\tab", 4), 6);
        assert_eq!(display_col("a\tb", 4), 5);
    }

    #[test]
    fn indent_detection() {
        assert_eq!(detect_indent("a\n\tb\n\tc"), Some(TAB));
        assert_eq!(detect_indent("a\n  b\n    c\n  d"), Some(Indent { use_tabs: false, width: 2 }));
        assert_eq!(detect_indent("a\n    b\n        c"), Some(SP4));
        assert_eq!(detect_indent("a\nb"), None);
    }

    #[test]
    fn mapping() {
        let edits = vec![(0..0, "xx".to_string()), (3..5, String::new())];
        assert_eq!(map_offset(0, &edits, true), 0);
        assert_eq!(map_offset(0, &edits, false), 2);
        assert_eq!(map_offset(4, &edits, false), 5);
        assert_eq!(map_offset(6, &edits, false), 6);
    }
}

//! Text storage: an LF-normalized `String` with a line index, selection type,
//! char-column ↔ byte conversions and an undo/redo history.
//!
//! All offsets are byte offsets into the text and are always kept on UTF-8
//! char boundaries. Columns exposed to LSP are *char* columns.

use std::ops::Range;

/// A selection; `anchor` is where it started, `head` is the caret. Byte offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn caret(at: usize) -> Self {
        Self { anchor: at, head: at }
    }
    pub fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head }
    }
    /// Ordered byte range.
    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

/// Which lines an edit touched: lines `line..line + old_lines` of the old text
/// became lines `line..line + new_lines` of the new text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineDelta {
    pub line: usize,
    pub old_lines: usize,
    pub new_lines: usize,
}

/// Largest char boundary `<= i` (clamped to the text length).
pub fn floor_boundary(text: &str, i: usize) -> usize {
    let mut i = i.min(text.len());
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Convert CRLF and lone CR line endings to LF (the buffer is LF-only).
pub fn normalize_newlines(s: &str) -> String {
    if s.contains('\r') {
        s.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        s.to_owned()
    }
}

/// Boundary of the char after the one starting at `i` (or `text.len()`).
pub fn next_boundary(text: &str, i: usize) -> usize {
    let i = floor_boundary(text, i);
    text[i..].chars().next().map_or(text.len(), |c| i + c.len_utf8())
}

/// Boundary of the char before `i` (or 0).
pub fn prev_boundary(text: &str, i: usize) -> usize {
    let i = floor_boundary(text, i);
    text[..i].chars().next_back().map_or(0, |c| i - c.len_utf8())
}

/// Identifier characters (Unicode aware).
pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The text with a line index.
#[derive(Clone, Debug, Default)]
pub struct Buffer {
    text: String,
    /// Byte offset of the start of every line; always starts with 0.
    line_starts: Vec<usize>,
}

impl Buffer {
    pub fn new(text: String) -> Self {
        let mut b = Buffer { text, line_starts: Vec::new() };
        b.reindex();
        b
    }

    fn reindex(&mut self) {
        self.line_starts.clear();
        self.line_starts.push(0);
        self.line_starts
            .extend(self.text.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i + 1));
    }

    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn len(&self) -> usize {
        self.text.len()
    }
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
    /// Number of lines (an empty text has one empty line; a trailing newline
    /// starts a final empty line).
    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }
    /// Byte offset where `line` starts (clamped).
    pub fn line_start(&self, line: usize) -> usize {
        self.line_starts.get(line).copied().unwrap_or(self.text.len())
    }
    /// Byte offset of the end of `line`, excluding its newline.
    pub fn line_end(&self, line: usize) -> usize {
        match self.line_starts.get(line + 1) {
            Some(next) => next - 1,
            None => self.text.len(),
        }
    }
    /// Byte length of `line` without its newline.
    pub fn line_len(&self, line: usize) -> usize {
        self.line_end(line).saturating_sub(self.line_start(line))
    }
    pub fn line_range(&self, line: usize) -> Range<usize> {
        self.line_start(line)..self.line_end(line)
    }
    /// Text of `line` without the newline.
    pub fn line(&self, line: usize) -> &str {
        if line >= self.line_count() {
            return "";
        }
        &self.text[self.line_range(line)]
    }
    /// Line containing byte `offset`.
    pub fn line_of(&self, offset: usize) -> usize {
        self.line_starts.partition_point(|&s| s <= offset).saturating_sub(1)
    }
    /// Clamp to the text and to a char boundary.
    pub fn clamp(&self, offset: usize) -> usize {
        floor_boundary(&self.text, offset)
    }
    /// (line, char column) of a byte offset.
    pub fn pos_of(&self, offset: usize) -> (usize, usize) {
        let offset = self.clamp(offset);
        let line = self.line_of(offset);
        let start = self.line_start(line);
        (line, self.text[start..offset].chars().count())
    }
    /// Byte offset of (line, char column), clamped to the line's end.
    pub fn offset_of(&self, line: usize, col: usize) -> usize {
        if line >= self.line_count() {
            return self.text.len();
        }
        let range = self.line_range(line);
        let s = &self.text[range.clone()];
        match s.char_indices().nth(col) {
            Some((i, _)) => range.start + i,
            None => range.end,
        }
    }
    /// Leading whitespace of `line`.
    pub fn indent_of(&self, line: usize) -> &str {
        let l = self.line(line);
        &l[..l.len() - l.trim_start_matches([' ', '\t']).len()]
    }

    /// Replace `range` (clamped to char boundaries) by `new`.
    pub fn replace(&mut self, range: Range<usize>, new: &str) -> LineDelta {
        let start = self.clamp(range.start.min(range.end));
        let end = self.clamp(range.end.max(range.start));
        let first = self.line_of(start);
        let last = self.line_of(end);
        self.text.replace_range(start..end, new);
        let delta = new.len() as isize - (end - start) as isize;
        let inserted: Vec<usize> =
            new.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| start + i + 1).collect();
        let new_lines = inserted.len() + 1;
        self.line_starts.splice(first + 1..last + 1, inserted);
        for s in &mut self.line_starts[first + new_lines..] {
            *s = (*s as isize + delta) as usize;
        }
        LineDelta { line: first, old_lines: last - first + 1, new_lines }
    }
}

/// How an edit should coalesce with the previous one in the undo history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    /// Typed characters merge with adjacent typing.
    Typing,
    /// Backspace/delete merge with adjacent deletes.
    Deleting,
    /// Never merges.
    Other,
}

/// One primitive replacement as applied (offsets valid at the time it was applied).
#[derive(Clone, Debug, PartialEq, Eq)]
struct EditRecord {
    start: usize,
    removed: String,
    inserted: String,
}

#[derive(Clone, Debug)]
struct Txn {
    edits: Vec<EditRecord>,
    before: Selection,
    after: Selection,
    kind: EditKind,
    time: f64,
    rev_before: u64,
    rev_after: u64,
    sealed: bool,
}

const MERGE_WINDOW_S: f64 = 1.2;
const MAX_UNDO: usize = 5000;

/// Undo/redo stacks plus a revision counter used for dirty tracking.
#[derive(Debug, Default)]
struct History {
    undo: Vec<Txn>,
    redo: Vec<Txn>,
    rev: u64,
    next_rev: u64,
    group_depth: usize,
    /// The top undo entry belongs to the currently open group.
    group_open_txn: bool,
}

impl History {
    fn fresh_rev(&mut self) -> u64 {
        self.next_rev += 1;
        self.next_rev
    }

    fn record(&mut self, rec: EditRecord, before: Selection, after: Selection, kind: EditKind, time: f64) {
        self.redo.clear();
        let rev = self.fresh_rev();
        if self.group_depth > 0 && self.group_open_txn {
            if let Some(top) = self.undo.last_mut() {
                top.edits.push(rec);
                top.after = after;
                top.rev_after = rev;
                self.rev = rev;
                return;
            }
        }
        if self.group_depth == 0 {
            if let Some(top) = self.undo.last_mut() {
                if !top.sealed && top.kind == kind && kind != EditKind::Other && time - top.time < MERGE_WINDOW_S {
                    if let Some(last) = top.edits.last() {
                        let mergeable = match kind {
                            EditKind::Typing => {
                                rec.removed.is_empty()
                                    && last.start + last.inserted.len() == rec.start
                                    && !rec.inserted.contains('\n')
                            }
                            EditKind::Deleting => {
                                rec.inserted.is_empty()
                                    && last.inserted.is_empty()
                                    && (rec.start + rec.removed.len() == last.start || rec.start == last.start)
                                    && !rec.removed.contains('\n')
                            }
                            EditKind::Other => false,
                        };
                        if mergeable {
                            top.edits.push(rec);
                            top.after = after;
                            top.time = time;
                            top.rev_after = rev;
                            self.rev = rev;
                            return;
                        }
                    }
                }
            }
        }
        self.undo.push(Txn {
            edits: vec![rec],
            before,
            after,
            kind,
            time,
            rev_before: self.rev,
            rev_after: rev,
            sealed: false,
        });
        if self.group_depth > 0 {
            self.group_open_txn = true;
        }
        self.rev = rev;
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
    }

    fn seal(&mut self) {
        if let Some(t) = self.undo.last_mut() {
            t.sealed = true;
        }
    }
}

/// A buffer plus selection and undo history. All mutations go through here so
/// caches can follow them via [`Document::take_deltas`].
#[derive(Debug, Default)]
pub struct Document {
    buf: Buffer,
    history: History,
    pub sel: Selection,
    deltas: Vec<LineDelta>,
    /// Bumped on every text change.
    version: u64,
    saved_rev: u64,
}

impl Document {
    pub fn new(text: String) -> Self {
        Document { buf: Buffer::new(text), ..Default::default() }
    }

    pub fn buf(&self) -> &Buffer {
        &self.buf
    }
    pub fn text(&self) -> &str {
        self.buf.text()
    }
    pub fn version(&self) -> u64 {
        self.version
    }
    /// Line changes since the last call (in order).
    pub fn take_deltas(&mut self) -> Vec<LineDelta> {
        std::mem::take(&mut self.deltas)
    }
    /// Differs from the last [`Document::mark_saved`] state.
    pub fn is_modified(&self) -> bool {
        self.history.rev != self.saved_rev
    }
    pub fn mark_saved(&mut self) {
        self.saved_rev = self.history.rev;
        self.history.seal();
    }
    /// Stop the next edit from merging with the previous undo step.
    pub fn seal_undo(&mut self) {
        self.history.seal();
    }

    pub fn set_selection(&mut self, sel: Selection) {
        self.sel = Selection::new(self.buf.clamp(sel.anchor), self.buf.clamp(sel.head));
    }
    pub fn set_caret(&mut self, at: usize) {
        self.set_selection(Selection::caret(at));
    }

    /// Replace the whole text (reload), dropping history. The caret is kept at
    /// the same line/column where possible.
    pub fn reset(&mut self, text: String) {
        let (line, col) = self.buf.pos_of(self.sel.head);
        let old_lines = self.buf.line_count();
        self.buf = Buffer::new(text);
        self.history = History::default();
        self.saved_rev = 0;
        let at = self.buf.offset_of(line.min(self.buf.line_count() - 1), col);
        self.sel = Selection::caret(at);
        self.deltas.push(LineDelta { line: 0, old_lines, new_lines: self.buf.line_count() });
        self.version += 1;
    }

    /// Replace the whole text as one undoable edit (keeps history).
    pub fn replace_all(&mut self, text: &str, time: f64) {
        let (line, col) = self.buf.pos_of(self.sel.head);
        let len = self.buf.len();
        let before = self.sel;
        self.raw_replace(0..len, text, before, EditKind::Other, time, None);
        let at = self.buf.offset_of(line.min(self.buf.line_count() - 1), col);
        self.sel = Selection::caret(at);
        if let Some(t) = self.history.undo.last_mut() {
            t.after = self.sel;
        }
    }

    fn raw_replace(
        &mut self,
        range: Range<usize>,
        text: &str,
        before: Selection,
        kind: EditKind,
        time: f64,
        after: Option<Selection>,
    ) {
        let start = self.buf.clamp(range.start.min(range.end));
        let end = self.buf.clamp(range.end.max(range.start));
        if start == end && text.is_empty() {
            return;
        }
        let removed = self.buf.text()[start..end].to_string();
        if removed == text {
            return;
        }
        let d = self.buf.replace(start..end, text);
        self.deltas.push(d);
        self.version += 1;
        let after = after.unwrap_or(Selection::caret(start + text.len()));
        self.history.record(EditRecord { start, removed, inserted: text.to_string() }, before, after, kind, time);
    }

    /// Apply non-overlapping `edits` (ranges in the *current* text) as one
    /// undo step, then set the selection to `sel_after` (offsets in the new text).
    pub fn apply(&mut self, mut edits: Vec<(Range<usize>, String)>, sel_after: Selection, kind: EditKind, time: f64) {
        edits.sort_by_key(|e| std::cmp::Reverse(e.0.start));
        let before = self.sel;
        let multi = edits.len() > 1;
        if multi {
            self.begin_group();
        }
        for (range, text) in edits {
            self.raw_replace(range, &text, before, kind, time, Some(sel_after));
        }
        if multi {
            self.end_group();
        }
        self.set_selection(sel_after);
        if let Some(t) = self.history.undo.last_mut() {
            t.after = self.sel;
        }
    }

    /// Replace `range` with `text` and put the caret after the inserted text.
    pub fn replace(&mut self, range: Range<usize>, text: &str, kind: EditKind, time: f64) {
        let start = self.buf.clamp(range.start.min(range.end));
        let after = Selection::caret(start + text.len());
        self.apply(vec![(range, text.to_string())], after, kind, time);
    }

    /// Open an undo group: all edits until the matching [`Document::end_group`]
    /// undo as one step. Groups nest.
    pub fn begin_group(&mut self) {
        if self.history.group_depth == 0 {
            self.history.group_open_txn = false;
            self.history.seal();
        }
        self.history.group_depth += 1;
    }
    pub fn end_group(&mut self) {
        if self.history.group_depth > 0 {
            self.history.group_depth -= 1;
            if self.history.group_depth == 0 {
                if self.history.group_open_txn {
                    self.history.seal();
                }
                self.history.group_open_txn = false;
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.history.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.history.redo.is_empty()
    }

    /// Undo one step; returns false if there was nothing to undo.
    pub fn undo(&mut self) -> bool {
        // Close any open group so a half-finished change undoes as a unit.
        self.history.group_depth = 0;
        self.history.group_open_txn = false;
        let Some(txn) = self.history.undo.pop() else { return false };
        for rec in txn.edits.iter().rev() {
            let d = self.buf.replace(rec.start..rec.start + rec.inserted.len(), &rec.removed);
            self.deltas.push(d);
        }
        self.version += 1;
        self.history.rev = txn.rev_before;
        self.set_selection(txn.before);
        let mut txn = txn;
        txn.sealed = true;
        self.history.redo.push(txn);
        true
    }

    pub fn redo(&mut self) -> bool {
        self.history.group_depth = 0;
        self.history.group_open_txn = false;
        let Some(txn) = self.history.redo.pop() else { return false };
        for rec in &txn.edits {
            let d = self.buf.replace(rec.start..rec.start + rec.removed.len(), &rec.inserted);
            self.deltas.push(d);
        }
        self.version += 1;
        self.history.rev = txn.rev_after;
        self.set_selection(txn.after);
        self.history.undo.push(txn);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_newlines_to_lf() {
        assert_eq!(normalize_newlines("a\r\nb\rc\n"), "a\nb\nc\n");
        assert_eq!(normalize_newlines("plain"), "plain");
    }

    #[test]
    fn line_index() {
        let b = Buffer::new("ab\ncd\n\nü".into());
        assert_eq!(b.line_count(), 4);
        assert_eq!(b.line(0), "ab");
        assert_eq!(b.line(1), "cd");
        assert_eq!(b.line(2), "");
        assert_eq!(b.line(3), "ü");
        assert_eq!(b.line(9), "");
        assert_eq!(b.line_of(0), 0);
        assert_eq!(b.line_of(2), 0);
        assert_eq!(b.line_of(3), 1);
        assert_eq!(b.line_of(7), 3);
        assert_eq!(b.line_of(100), 3);
        let e = Buffer::new(String::new());
        assert_eq!(e.line_count(), 1);
        assert_eq!(e.line(0), "");
        let t = Buffer::new("x\n".into());
        assert_eq!(t.line_count(), 2);
        assert_eq!(t.line(1), "");
    }

    #[test]
    fn char_columns() {
        let b = Buffer::new("aé😀b\nx".into());
        assert_eq!(b.pos_of(0), (0, 0));
        assert_eq!(b.pos_of(1), (0, 1));
        assert_eq!(b.pos_of(3), (0, 2));
        assert_eq!(b.pos_of(7), (0, 3));
        assert_eq!(b.pos_of(8), (0, 4));
        // Inside a multibyte char: floors to its start.
        assert_eq!(b.pos_of(5), (0, 2));
        assert_eq!(b.pos_of(9), (1, 0));
        assert_eq!(b.offset_of(0, 3), 7);
        assert_eq!(b.offset_of(0, 99), 8);
        assert_eq!(b.offset_of(1, 1), 10);
        assert_eq!(b.offset_of(5, 0), b.len());
        for off in [0, 1, 3, 7, 8, 9, 10] {
            let (l, c) = b.pos_of(off);
            assert_eq!(b.offset_of(l, c), off);
        }
    }

    #[test]
    fn replace_updates_index() {
        let mut b = Buffer::new("one\ntwo\nthree".into());
        let d = b.replace(4..7, "2\n2b");
        assert_eq!(b.text(), "one\n2\n2b\nthree");
        assert_eq!(d, LineDelta { line: 1, old_lines: 1, new_lines: 2 });
        assert_eq!(b.line(3), "three");
        let d = b.replace(2..8, "");
        assert_eq!(b.text(), "on\nthree");
        assert_eq!(d, LineDelta { line: 0, old_lines: 3, new_lines: 1 });
        assert_eq!(b.line_count(), 2);
        assert_eq!(b.line(1), "three");
        // Index must equal a fresh rebuild.
        let fresh = Buffer::new(b.text().to_string());
        assert_eq!(fresh.line_starts, b.line_starts);
    }

    #[test]
    fn boundaries() {
        let s = "aé😀";
        assert_eq!(next_boundary(s, 0), 1);
        assert_eq!(next_boundary(s, 1), 3);
        assert_eq!(next_boundary(s, 3), 7);
        assert_eq!(next_boundary(s, 7), 7);
        assert_eq!(prev_boundary(s, 7), 3);
        assert_eq!(prev_boundary(s, 2), 0);
        assert_eq!(prev_boundary(s, 0), 0);
        assert_eq!(floor_boundary(s, 5), 3);
    }

    #[test]
    fn undo_redo_and_dirty() {
        let mut d = Document::new("hello".into());
        assert!(!d.is_modified());
        d.replace(5..5, "!", EditKind::Typing, 0.0);
        assert_eq!(d.text(), "hello!");
        assert!(d.is_modified());
        assert!(d.undo());
        assert_eq!(d.text(), "hello");
        assert!(!d.is_modified());
        assert!(d.redo());
        assert_eq!(d.text(), "hello!");
        d.mark_saved();
        assert!(!d.is_modified());
        assert!(d.undo());
        assert!(d.is_modified());
        assert!(!d.undo());
    }

    #[test]
    fn typing_coalesces() {
        let mut d = Document::new(String::new());
        for (i, c) in "abc".chars().enumerate() {
            let at = d.text().len();
            d.replace(at..at, &c.to_string(), EditKind::Typing, i as f64 * 0.1);
        }
        assert_eq!(d.text(), "abc");
        d.undo();
        assert_eq!(d.text(), "");
        // A pause breaks the group.
        d.replace(0..0, "a", EditKind::Typing, 10.0);
        d.replace(1..1, "b", EditKind::Typing, 20.0);
        d.undo();
        assert_eq!(d.text(), "a");
    }

    #[test]
    fn multi_edit_is_one_step() {
        let mut d = Document::new("a\nb\nc".into());
        d.apply(
            vec![(0..0, "  ".into()), (2..2, "  ".into()), (4..4, "  ".into())],
            Selection::new(0, 13),
            EditKind::Other,
            0.0,
        );
        assert_eq!(d.text(), "  a\n  b\n  c");
        assert_eq!(d.sel, Selection::new(0, 11));
        d.undo();
        assert_eq!(d.text(), "a\nb\nc");
        d.redo();
        assert_eq!(d.text(), "  a\n  b\n  c");
    }

    #[test]
    fn groups() {
        let mut d = Document::new("x".into());
        d.begin_group();
        d.replace(0..1, "", EditKind::Other, 0.0);
        d.replace(0..0, "yy", EditKind::Typing, 0.0);
        d.replace(2..2, "z", EditKind::Typing, 0.0);
        d.end_group();
        assert_eq!(d.text(), "yyz");
        d.undo();
        assert_eq!(d.text(), "x");
        let deltas = d.take_deltas();
        assert!(!deltas.is_empty());
        assert!(d.take_deltas().is_empty());
    }

    #[test]
    fn reset_keeps_caret_line() {
        let mut d = Document::new("aa\nbb\ncc".into());
        d.set_caret(7);
        d.reset("aa\nbb\ncc\ndd".into());
        assert_eq!(d.sel.head, 7);
        assert!(!d.is_modified());
        d.reset("a".into());
        assert_eq!(d.sel.head, 1);
    }
}

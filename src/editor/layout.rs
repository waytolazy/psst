//! Display layout helpers: tab expansion, row breaking (soft wrap and hard
//! chunking of very long lines) and per-line row metrics with prefix sums.

use super::buffer::{Buffer, LineDelta};

/// Lines are never laid out wider than this many chars per visual row, even
/// without word wrap (keeps minified files fast).
pub const MAX_ROW_CHARS: usize = 2000;

/// A line with tabs expanded to spaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayLine {
    pub text: String,
    /// (buffer byte of a tab, extra bytes it expanded to beyond 1).
    tabs: Vec<(usize, usize)>,
}

impl DisplayLine {
    pub fn new(line: &str, tab: usize) -> Self {
        let tab = tab.max(1);
        if !line.contains('\t') {
            return DisplayLine { text: line.to_string(), tabs: Vec::new() };
        }
        let mut text = String::with_capacity(line.len() + 16);
        let mut tabs = Vec::new();
        let mut col = 0usize;
        for (i, c) in line.char_indices() {
            if c == '\t' {
                let n = tab - col % tab;
                text.extend(std::iter::repeat_n(' ', n));
                tabs.push((i, n - 1));
                col += n;
            } else {
                text.push(c);
                col += 1;
            }
        }
        DisplayLine { text, tabs }
    }

    /// Buffer byte (within the line) → display byte.
    pub fn to_display(&self, b: usize) -> usize {
        b + self.tabs.iter().take_while(|(t, _)| *t < b).map(|(_, e)| e).sum::<usize>()
    }

    /// Display byte → buffer byte. Positions inside an expanded tab snap to the
    /// nearer edge of the tab.
    pub fn to_buffer(&self, d: usize) -> usize {
        let mut shift = 0usize;
        for &(t, extra) in &self.tabs {
            let ds = t + shift; // display start of this tab
            if d <= ds {
                break;
            }
            if d < ds + extra + 1 {
                return if d - ds > extra.div_ceil(2) { t + 1 } else { t };
            }
            shift += extra;
        }
        d - shift
    }
}

/// Break `text` into visual rows. Returns the byte offset of each row start
/// (always starting with 0). Breaks after whitespace when possible.
pub fn row_starts(text: &str, max_width: f32, max_chars: usize, width: &mut dyn FnMut(char) -> f32) -> Vec<usize> {
    let mut rows = vec![0usize];
    let mut row_w = 0.0f32;
    let mut row_chars = 0usize;
    let mut row_start = 0usize;
    // Byte offset just after the last whitespace in the current row.
    let mut last_break: Option<usize> = None;
    let mut iter = text.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        let w = width(c);
        let overflow = (row_w + w > max_width && row_chars > 0) || row_chars >= max_chars;
        if overflow {
            let at = match last_break {
                Some(b) if b > row_start && b <= i && row_chars < max_chars => b,
                _ => i,
            };
            rows.push(at);
            row_start = at;
            // Re-measure the carried-over part.
            row_w = 0.0;
            row_chars = 0;
            for ch in text[at..i].chars() {
                row_w += width(ch);
                row_chars += 1;
            }
            last_break = None;
        }
        row_w += w;
        row_chars += 1;
        if c == ' ' {
            last_break = iter.peek().map(|(j, _)| *j).or(Some(text.len()));
        }
    }
    rows
}

/// Per-line visual row counts and widths, kept in sync with the buffer via
/// [`LineDelta`]s, plus row prefix sums for fast y ↔ line mapping.
#[derive(Default)]
pub struct LineMetrics {
    /// Visual rows per line (`0` = unknown, needs measuring).
    rows: Vec<u32>,
    /// Display columns per line (approximate width for horizontal scrolling).
    cols: Vec<u32>,
    /// `prefix[i]` = rows before line `i` (`len = lines + 1`).
    prefix: Vec<u32>,
    dirty: bool,
    max_cols: u32,
    /// Layout parameters the counts were computed with.
    key: Option<(u32, usize, u32)>,
}

impl LineMetrics {
    /// Follow an edit.
    pub fn apply_delta(&mut self, d: LineDelta) {
        let end = (d.line + d.old_lines).min(self.rows.len());
        let start = d.line.min(end);
        self.rows.splice(start..end, std::iter::repeat_n(0, d.new_lines));
        self.cols.splice(start..end, std::iter::repeat_n(0, d.new_lines));
        self.dirty = true;
    }

    /// Recompute unknown lines. `wrap_width` is `None` without word wrap.
    pub fn refresh(&mut self, buf: &Buffer, wrap_width: Option<f32>, tab: usize, width: &mut dyn FnMut(char) -> f32) {
        let key = (wrap_width.map_or(0, |w| w.max(1.0).to_bits()), tab, width('m').to_bits());
        let n = buf.line_count();
        if self.key != Some(key) || self.rows.len() != n {
            self.key = Some(key);
            self.rows = vec![0; n];
            self.cols = vec![0; n];
            self.dirty = true;
        }
        if !self.dirty {
            return;
        }
        let max_w = wrap_width.unwrap_or(f32::INFINITY);
        for (i, r) in self.rows.iter_mut().enumerate() {
            if *r != 0 {
                continue;
            }
            let line = buf.line(i);
            let tabs = if line.len() * tab.max(1) <= MAX_ROW_CHARS && wrap_width.is_none() {
                // Fast path: can't need more than one row.
                *r = 1;
                self.cols[i] = (line.len() + line.bytes().filter(|b| *b == b'\t').count() * (tab.max(1) - 1)) as u32;
                continue;
            } else {
                DisplayLine::new(line, tab)
            };
            *r = row_starts(&tabs.text, max_w, MAX_ROW_CHARS, width).len() as u32;
            self.cols[i] = tabs.text.chars().count().min(MAX_ROW_CHARS) as u32;
        }
        self.prefix.clear();
        self.prefix.reserve(n + 1);
        let mut acc = 0u32;
        self.prefix.push(0);
        for r in &self.rows {
            acc += r;
            self.prefix.push(acc);
        }
        self.max_cols = self.cols.iter().copied().max().unwrap_or(0);
        self.dirty = false;
    }

    pub fn total_rows(&self) -> usize {
        self.prefix.last().copied().unwrap_or(1).max(1) as usize
    }

    /// First visual row of `line`.
    pub fn line_top(&self, line: usize) -> usize {
        self.prefix.get(line).copied().unwrap_or_else(|| self.prefix.last().copied().unwrap_or(0)) as usize
    }

    pub fn rows_of(&self, line: usize) -> usize {
        self.rows.get(line).copied().unwrap_or(1).max(1) as usize
    }

    /// (line, row within line) of a visual row (clamped).
    pub fn locate(&self, row: usize) -> (usize, usize) {
        if self.prefix.len() < 2 {
            return (0, 0);
        }
        let row = row.min(self.total_rows() - 1) as u32;
        let line = self.prefix.partition_point(|&p| p <= row).saturating_sub(1).min(self.rows.len() - 1);
        (line, (row - self.prefix[line]) as usize)
    }

    /// Widest line in display columns.
    pub fn max_cols(&self) -> usize {
        self.max_cols as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mono(_: char) -> f32 {
        1.0
    }

    #[test]
    fn tabs_expand_and_map() {
        let d = DisplayLine::new("\ta\tb", 4);
        assert_eq!(d.text, "    a   b");
        assert_eq!(d.to_display(0), 0);
        assert_eq!(d.to_display(1), 4);
        assert_eq!(d.to_display(2), 5);
        assert_eq!(d.to_display(3), 8);
        assert_eq!(d.to_buffer(0), 0);
        assert_eq!(d.to_buffer(1), 0);
        assert_eq!(d.to_buffer(3), 1);
        assert_eq!(d.to_buffer(4), 1);
        assert_eq!(d.to_buffer(5), 2);
        assert_eq!(d.to_buffer(8), 3);
        assert_eq!(d.to_buffer(9), 4);
        for b in 0..=4 {
            assert_eq!(d.to_buffer(d.to_display(b)), b);
        }
        let plain = DisplayLine::new("héllo", 4);
        assert_eq!(plain.to_display(3), 3);
        assert_eq!(plain.to_buffer(3), 3);
        let u = DisplayLine::new("é\tx", 4);
        assert_eq!(u.text, "é   x");
        assert_eq!(u.to_display(3), 5);
        assert_eq!(u.to_buffer(5), 3);
    }

    #[test]
    fn rows_wrap_at_spaces() {
        let t = "aaa bbb ccc";
        assert_eq!(row_starts(t, 100.0, 1000, &mut mono), vec![0]);
        assert_eq!(row_starts(t, 5.0, 1000, &mut mono), vec![0, 4, 8]);
        assert_eq!(row_starts(t, 8.0, 1000, &mut mono), vec![0, 8]);
        // No spaces: hard break.
        assert_eq!(row_starts("abcdefgh", 3.0, 1000, &mut mono), vec![0, 3, 6]);
        // Char limit.
        assert_eq!(row_starts("abcdef", f32::INFINITY, 2, &mut mono), vec![0, 2, 4]);
        assert_eq!(row_starts("", 3.0, 10, &mut mono), vec![0]);
        // Multibyte boundaries.
        let u = "ééé ééé";
        let rows = row_starts(u, 4.0, 1000, &mut mono);
        for r in &rows {
            assert!(u.is_char_boundary(*r));
        }
        assert_eq!(rows, vec![0, 7]);
        // Wide chars.
        let mut w = |c: char| if c == '日' { 2.0 } else { 1.0 };
        assert_eq!(row_starts("日日日", 4.0, 1000, &mut w), vec![0, 6]);
    }

    #[test]
    fn metrics_follow_edits() {
        let mut buf = Buffer::new("a\nbb\nccc".into());
        let mut m = LineMetrics::default();
        m.refresh(&buf, None, 4, &mut mono);
        assert_eq!(m.total_rows(), 3);
        assert_eq!(m.max_cols(), 3);
        assert_eq!(m.locate(1), (1, 0));
        let d = buf.replace(0..0, "x\ny\n");
        m.apply_delta(d);
        m.refresh(&buf, None, 4, &mut mono);
        assert_eq!(m.total_rows(), 5);
        assert_eq!(m.line_top(4), 4);
        // Wrapping.
        m.refresh(&buf, Some(2.0), 4, &mut mono);
        assert_eq!(m.rows_of(4), 2);
        assert_eq!(m.total_rows(), 6);
        assert_eq!(m.locate(5), (4, 1));
        assert_eq!(m.locate(99), (4, 1));
        // Long lines are chunked even without wrap.
        let long = Buffer::new("x".repeat(MAX_ROW_CHARS * 2 + 1));
        m.refresh(&long, None, 4, &mut mono);
        assert_eq!(m.rows_of(0), 3);
    }
}

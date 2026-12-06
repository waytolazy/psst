//! Position conversion between the editor's char columns and the code units
//! a language server counts in (UTF-16 by default, UTF-8 or UTF-32 when
//! negotiated), plus the language-id table.

use super::types::{Pos, TextEdit};
use std::sync::Arc;

/// The unit a server counts `character` offsets in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Encoding {
    Utf8,
    #[default]
    Utf16,
    Utf32,
}

impl Encoding {
    /// Parse `capabilities.positionEncoding`; absent or unknown means UTF-16,
    /// the protocol default.
    pub(crate) fn from_lsp(name: Option<&str>) -> Encoding {
        match name {
            Some("utf-8") => Encoding::Utf8,
            Some("utf-32") => Encoding::Utf32,
            _ => Encoding::Utf16,
        }
    }

    fn units(self, c: char) -> usize {
        match self {
            Encoding::Utf8 => c.len_utf8(),
            Encoding::Utf16 => c.len_utf16(),
            Encoding::Utf32 => 1,
        }
    }
}

/// A position as it appears on the wire: line plus code-unit offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct WirePos {
    pub(crate) line: u32,
    pub(crate) character: u32,
}

/// Code units before char column `col` of `line`. Columns past the end of
/// the line map to its end.
pub(crate) fn col_to_units(line: &str, col: u32, encoding: Encoding) -> u32 {
    let col = col as usize;
    let units = if line.is_ascii() {
        col.min(line.len())
    } else {
        line.chars().take(col).map(|c| encoding.units(c)).sum()
    };
    saturate(units)
}

/// Char column of the code-unit offset `units` in `line`. Offsets past the
/// end map to the end of the line; offsets inside a character (between the
/// halves of a surrogate pair, say) map to the start of that character.
pub(crate) fn units_to_col(line: &str, units: u32, encoding: Encoding) -> u32 {
    let units = units as usize;
    if line.is_ascii() {
        return saturate(units.min(line.len()));
    }
    let mut seen = 0;
    let mut col = 0;
    for c in line.chars() {
        seen += encoding.units(c);
        if seen > units {
            break;
        }
        col += 1;
    }
    saturate(col)
}

fn saturate(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// A document's text plus the byte offset of every line start, so positions
/// convert without rescanning the whole text.
#[derive(Clone, Debug)]
pub(crate) struct DocText {
    text: Arc<str>,
    line_starts: Vec<usize>,
}

impl DocText {
    pub(crate) fn new(text: &str) -> Self {
        let line_starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        Self {
            text: Arc::from(text),
            line_starts,
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    /// The text, shared without copying.
    pub(crate) fn shared(&self) -> Arc<str> {
        Arc::clone(&self.text)
    }

    /// Index of the last line (a text always has at least one line).
    fn last_line(&self) -> u32 {
        saturate(self.line_starts.len() - 1)
    }

    /// Byte range of `line` without its terminator (`\n` or `\r\n`).
    fn line_span(&self, line: u32) -> Option<(usize, usize)> {
        let i = line as usize;
        let start = *self.line_starts.get(i)?;
        let end = match self.line_starts.get(i + 1) {
            Some(&next) => {
                let end = next - 1;
                if end > start && self.text.as_bytes()[end - 1] == b'\r' {
                    end - 1
                } else {
                    end
                }
            }
            None => self.text.len(),
        };
        Some((start, end))
    }

    /// Content of `line` without its terminator.
    pub(crate) fn line(&self, line: u32) -> Option<&str> {
        self.line_span(line)
            .map(|(start, end)| &self.text[start..end])
    }

    /// Clamp `line` into the document; `true` if it was out of range.
    fn clamp_line(&self, line: u32) -> (u32, bool) {
        let last = self.last_line();
        (line.min(last), line > last)
    }

    /// Convert an editor position to the wire. Positions outside the text
    /// clamp to the end of the line or document.
    pub(crate) fn pos_to_wire(&self, pos: Pos, encoding: Encoding) -> WirePos {
        let (line, past_end) = self.clamp_line(pos.line);
        let content = self.line(line).unwrap_or("");
        let col = if past_end { u32::MAX } else { pos.col };
        WirePos {
            line,
            character: col_to_units(content, col, encoding),
        }
    }

    /// Convert a wire position to an editor position, with the same clamping.
    pub(crate) fn wire_to_pos(&self, pos: WirePos, encoding: Encoding) -> Pos {
        let (line, past_end) = self.clamp_line(pos.line);
        let content = self.line(line).unwrap_or("");
        let units = if past_end { u32::MAX } else { pos.character };
        Pos {
            line,
            col: units_to_col(content, units, encoding),
        }
    }

    /// Byte offset of `pos`, clamped like [`DocText::pos_to_wire`].
    fn offset(&self, pos: Pos) -> usize {
        let (line, past_end) = self.clamp_line(pos.line);
        let Some((start, end)) = self.line_span(line) else {
            return self.text.len();
        };
        if past_end {
            return end;
        }
        let content = &self.text[start..end];
        let within = content
            .char_indices()
            .nth(pos.col as usize)
            .map_or(content.len(), |(i, _)| i);
        start + within
    }
}

/// Apply `edits` (as delivered in [`crate::lsp::LspResponse::Formatting`]) to
/// `text` and return the result.
///
/// All edits refer to positions in the original `text`. Edits that overlap an
/// earlier one are skipped rather than corrupting the text; several inserts
/// at the same position keep their order.
pub fn apply_text_edits(text: &str, edits: &[TextEdit]) -> String {
    let doc = DocText::new(text);
    let mut spans: Vec<(usize, usize, &str)> = edits
        .iter()
        .map(|e| {
            let (a, b) = (doc.offset(e.start), doc.offset(e.end));
            (a.min(b), a.max(b), e.new_text.as_str())
        })
        .collect();
    spans.sort_by_key(|&(start, end, _)| (start, end));
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, new_text) in spans {
        if start < cursor {
            continue;
        }
        out.push_str(&text[cursor..start]);
        out.push_str(new_text);
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// LSP `languageId` for a file extension (without the dot, any case).
/// `fallback` is the configured language of the server handling the file.
pub(crate) fn language_id(extension: &str, fallback: &str) -> String {
    let id = match extension.to_ascii_lowercase().as_str() {
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "py" | "pyi" | "pyw" => "python",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ino" => "cpp",
        "m" => "objective-c",
        "mm" => "objective-cpp",
        "cs" => "csharp",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "rb" => "ruby",
        "php" => "php",
        "lua" => "lua",
        "zig" => "zig",
        "dart" => "dart",
        "ex" | "exs" => "elixir",
        "erl" | "hrl" => "erlang",
        "hs" => "haskell",
        "ml" | "mli" => "ocaml",
        "scala" | "sc" => "scala",
        "sh" | "bash" | "zsh" => "shellscript",
        "ps1" | "psm1" | "psd1" => "powershell",
        "html" | "htm" => "html",
        "css" => "css",
        "scss" => "scss",
        "less" => "less",
        "vue" => "vue",
        "svelte" => "svelte",
        "json" => "json",
        "jsonc" => "jsonc",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "xml" => "xml",
        "md" | "markdown" => "markdown",
        "sql" => "sql",
        "tex" => "latex",
        "nix" => "nix",
        "tf" => "terraform",
        _ => fallback,
    };
    id.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Encoding; 3] = [Encoding::Utf8, Encoding::Utf16, Encoding::Utf32];

    fn pos(line: u32, col: u32) -> Pos {
        Pos { line, col }
    }
    fn wire(line: u32, character: u32) -> WirePos {
        WirePos { line, character }
    }

    #[test]
    fn encoding_names() {
        assert_eq!(Encoding::from_lsp(None), Encoding::Utf16);
        assert_eq!(Encoding::from_lsp(Some("utf-16")), Encoding::Utf16);
        assert_eq!(Encoding::from_lsp(Some("utf-8")), Encoding::Utf8);
        assert_eq!(Encoding::from_lsp(Some("utf-32")), Encoding::Utf32);
        assert_eq!(Encoding::from_lsp(Some("latin-1")), Encoding::Utf16);
    }

    #[test]
    fn ascii_columns_are_identical_in_every_encoding() {
        for enc in ALL {
            assert_eq!(col_to_units("hello", 3, enc), 3);
            assert_eq!(units_to_col("hello", 3, enc), 3);
            assert_eq!(col_to_units("hello", 99, enc), 5);
            assert_eq!(units_to_col("hello", 99, enc), 5);
            assert_eq!(col_to_units("", 0, enc), 0);
            assert_eq!(units_to_col("", 7, enc), 0);
        }
    }

    #[test]
    fn emoji_and_cjk() {
        // 'a' (1/1/1), '😀' (4/2/1), '漢' (3/1/1), 'é' (2/1/1), 'z'
        let line = "a😀漢éz";
        let expect = [
            (Encoding::Utf8, [0, 1, 5, 8, 10, 11]),
            (Encoding::Utf16, [0, 1, 3, 4, 5, 6]),
            (Encoding::Utf32, [0, 1, 2, 3, 4, 5]),
        ];
        for (enc, units) in expect {
            for (col, &u) in units.iter().enumerate() {
                assert_eq!(col_to_units(line, col as u32, enc), u, "{enc:?} col {col}");
                assert_eq!(units_to_col(line, u, enc), col as u32, "{enc:?} units {u}");
            }
            // Past the end clamps.
            assert_eq!(col_to_units(line, 50, enc), units[5]);
            assert_eq!(units_to_col(line, 500, enc), 5);
            assert_eq!(units_to_col(line, u32::MAX, enc), 5);
        }
    }

    #[test]
    fn offsets_inside_a_character_round_down() {
        // Between the surrogates of '😀'.
        assert_eq!(units_to_col("a😀b", 2, Encoding::Utf16), 1);
        // Inside the UTF-8 sequences.
        assert_eq!(units_to_col("a😀b", 3, Encoding::Utf8), 1);
        assert_eq!(units_to_col("漢b", 2, Encoding::Utf8), 0);
        assert_eq!(units_to_col("漢b", 3, Encoding::Utf8), 1);
    }

    #[test]
    fn combining_marks_and_zwj_sequences_count_scalar_values() {
        // "e" + combining acute, then a family emoji (3 emoji joined by 2 ZWJ).
        let line = "e\u{301}👨\u{200d}👩\u{200d}👧!";
        assert_eq!(line.chars().count(), 8);
        assert_eq!(
            col_to_units(line, 7, Encoding::Utf16),
            2 + 2 + 1 + 2 + 1 + 2
        );
        assert_eq!(units_to_col(line, 10, Encoding::Utf16), 7);
        assert_eq!(col_to_units(line, 7, Encoding::Utf32), 7);
    }

    #[test]
    fn lines_split_on_lf_and_crlf() {
        let doc = DocText::new("ab\r\ncd\n\r\nlast");
        assert_eq!(doc.line(0), Some("ab"));
        assert_eq!(doc.line(1), Some("cd"));
        assert_eq!(doc.line(2), Some(""));
        assert_eq!(doc.line(3), Some("last"));
        assert_eq!(doc.line(4), None);

        let doc = DocText::new("");
        assert_eq!(doc.line(0), Some(""));
        assert_eq!(doc.line(1), None);

        // A trailing newline starts a final empty line.
        let doc = DocText::new("x\n");
        assert_eq!(doc.line(1), Some(""));
        assert_eq!(doc.line(2), None);

        // A lone `\r` is content, not a line break.
        let doc = DocText::new("a\rb\r");
        assert_eq!(doc.line(0), Some("a\rb\r"));
    }

    #[test]
    fn document_positions_round_trip() {
        let doc = DocText::new("fn 😀() {}\r\nlet 漢字 = \"é\";\n\nend");
        for enc in ALL {
            for line in 0..4u32 {
                let chars = doc.line(line).unwrap().chars().count() as u32;
                for col in 0..=chars {
                    let p = pos(line, col);
                    assert_eq!(
                        doc.wire_to_pos(doc.pos_to_wire(p, enc), enc),
                        p,
                        "{enc:?} {p:?}"
                    );
                }
            }
        }
        assert_eq!(doc.pos_to_wire(pos(0, 4), Encoding::Utf16), wire(0, 5));
        assert_eq!(doc.pos_to_wire(pos(1, 7), Encoding::Utf8), wire(1, 11));
        assert_eq!(doc.wire_to_pos(wire(1, 11), Encoding::Utf8), pos(1, 7));
    }

    #[test]
    fn out_of_range_positions_clamp() {
        let doc = DocText::new("ab😀\r\ncd");
        for enc in ALL {
            // Past the end of a CRLF line: never lands on the `\r`.
            assert_eq!(doc.wire_to_pos(wire(0, 100), enc), pos(0, 3));
            assert_eq!(doc.pos_to_wire(pos(0, 100), enc).line, 0);
            // Past the last line: end of document.
            assert_eq!(doc.wire_to_pos(wire(9, 0), enc), pos(1, 2));
            assert_eq!(doc.pos_to_wire(pos(9, 0), enc), wire(1, 2));
            assert_eq!(doc.wire_to_pos(wire(u32::MAX, u32::MAX), enc), pos(1, 2));
        }
        assert_eq!(doc.pos_to_wire(pos(0, 100), Encoding::Utf16), wire(0, 4));
        assert_eq!(doc.pos_to_wire(pos(0, 100), Encoding::Utf8), wire(0, 6));

        let empty = DocText::new("");
        assert_eq!(empty.wire_to_pos(wire(3, 3), Encoding::Utf16), pos(0, 0));
        assert_eq!(empty.pos_to_wire(pos(3, 3), Encoding::Utf16), wire(0, 0));
    }

    fn edit(start: (u32, u32), end: (u32, u32), new_text: &str) -> TextEdit {
        TextEdit {
            start: pos(start.0, start.1),
            end: pos(end.0, end.1),
            new_text: new_text.into(),
        }
    }

    #[test]
    fn applies_edits_against_the_original_text() {
        let text = "fn main(){\r\n  let 漢 = 1;\r\n}\r\n";
        let edits = [
            edit((1, 0), (1, 2), "    "),
            edit((0, 9), (0, 9), " "),
            edit((1, 6), (1, 7), "x"),
        ];
        assert_eq!(
            apply_text_edits(text, &edits),
            "fn main() {\r\n    let x = 1;\r\n}\r\n"
        );
        assert_eq!(apply_text_edits(text, &[]), text);
    }

    #[test]
    fn same_position_inserts_keep_order_and_overlaps_are_skipped() {
        assert_eq!(
            apply_text_edits(
                "ac",
                &[edit((0, 1), (0, 1), "b1"), edit((0, 1), (0, 1), "b2")]
            ),
            "ab1b2c"
        );
        // An insert at the start of a replaced range goes in front of it.
        assert_eq!(
            apply_text_edits(
                "abc",
                &[edit((0, 1), (0, 2), "X"), edit((0, 1), (0, 1), "+")]
            ),
            "a+Xc"
        );
        // The second edit overlaps the first and is dropped.
        assert_eq!(
            apply_text_edits(
                "abcdef",
                &[edit((0, 0), (0, 4), "X"), edit((0, 2), (0, 5), "Y")]
            ),
            "Xef"
        );
        // Reversed and out-of-range ranges are tolerated.
        assert_eq!(apply_text_edits("abc", &[edit((0, 2), (0, 1), "-")]), "a-c");
        assert_eq!(
            apply_text_edits("abc", &[edit((5, 0), (9, 9), "!")]),
            "abc!"
        );
        // Replacing across a line break, whole-document replace.
        assert_eq!(
            apply_text_edits("a\nb\nc", &[edit((0, 1), (2, 0), " ")]),
            "a c"
        );
        assert_eq!(
            apply_text_edits("a\nb", &[edit((0, 0), (99, 0), "new")]),
            "new"
        );
    }

    #[test]
    fn language_ids() {
        assert_eq!(language_id("rs", "x"), "rust");
        assert_eq!(language_id("TSX", "typescript"), "typescriptreact");
        assert_eq!(language_id("ts", "typescript"), "typescript");
        assert_eq!(language_id("jsx", "typescript"), "javascriptreact");
        assert_eq!(language_id("mjs", "typescript"), "javascript");
        assert_eq!(language_id("py", "python"), "python");
        assert_eq!(language_id("go", "go"), "go");
        assert_eq!(language_id("h", "c"), "c");
        assert_eq!(language_id("hpp", "c"), "cpp");
        assert_eq!(language_id("cc", "c"), "cpp");
        assert_eq!(language_id("gleam", "gleam"), "gleam");
    }
}

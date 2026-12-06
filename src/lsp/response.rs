//! Conversion of server payloads (diagnostics and request results) into the
//! module's public types.
//!
//! Payloads are walked as raw JSON on purpose: servers disagree on details,
//! and one malformed item must cost that item, not the whole response.

use super::convert::{DocText, Encoding, WirePos};
use super::types::{CompletionItem, Diagnostic, Severity, TextEdit};
use serde_json::Value;

/// `insertTextFormat` value marking snippet syntax.
const SNIPPET_FORMAT: u64 = 2;
/// Nesting depth after which snippet placeholders are no longer expanded.
const MAX_SNIPPET_DEPTH: usize = 32;

/// A non-negative integer, tolerating floats and negative numbers (clamped).
fn uint(value: &Value) -> Option<u32> {
    if let Some(n) = value.as_u64() {
        return Some(u32::try_from(n).unwrap_or(u32::MAX));
    }
    // Float-to-int `as` saturates, and NaN becomes 0.
    value.as_f64().map(|f| f as u32)
}

fn position(value: &Value) -> Option<WirePos> {
    Some(WirePos {
        line: uint(value.get("line")?)?,
        character: uint(value.get("character")?)?,
    })
}

fn range(value: &Value) -> Option<(WirePos, WirePos)> {
    Some((position(value.get("start")?)?, position(value.get("end")?)?))
}

/// A range converted to editor positions, ordered start ≤ end.
fn doc_range(value: &Value, doc: &DocText, encoding: Encoding) -> Option<(super::Pos, super::Pos)> {
    let (start, end) = range(value)?;
    let (start, end) = (
        doc.wire_to_pos(start, encoding),
        doc.wire_to_pos(end, encoding),
    );
    Some((start.min(end), start.max(end)))
}

fn string(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// Convert the `diagnostics` array of a `publishDiagnostics` notification,
/// sorted by position.
pub(crate) fn diagnostics(items: &Value, doc: &DocText, encoding: Encoding) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = items
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| diagnostic(item, doc, encoding))
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|d| (d.start, d.end, severity_rank(d.severity)));
    out
}

fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Info => 2,
        Severity::Hint => 3,
    }
}

fn diagnostic(item: &Value, doc: &DocText, encoding: Encoding) -> Option<Diagnostic> {
    let (start, end) = doc_range(item.get("range")?, doc, encoding)?;
    // Plain string, or MarkupContent in newer protocol versions.
    let message = match item.get("message")? {
        Value::String(s) => s.as_str(),
        other => string(other.get("value"))?,
    };
    let severity = match item.get("severity").and_then(Value::as_u64) {
        Some(2) => Severity::Warning,
        Some(3) => Severity::Info,
        Some(4) => Severity::Hint,
        // Unspecified severities are the client's call; assume the worst.
        _ => Severity::Error,
    };
    let code = match item.get("code") {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };
    let source = match (string(item.get("source")).filter(|s| !s.is_empty()), code) {
        (Some(source), Some(code)) => Some(format!("{source}({code})")),
        (Some(source), None) => Some(source.to_string()),
        (None, code) => code,
    };
    Some(Diagnostic {
        start,
        end,
        severity,
        message: message.trim_end().to_string(),
        source,
    })
}

/// Convert a `textDocument/completion` result (`CompletionItem[]`,
/// `CompletionList` or null), ordered the way the server ranks the items.
pub(crate) fn completion(result: &Value, doc: &DocText, encoding: Encoding) -> Vec<CompletionItem> {
    let (items, defaults) = match result {
        Value::Array(items) => (items.as_slice(), None),
        Value::Object(list) => (
            list.get("items")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice),
            list.get("itemDefaults"),
        ),
        _ => (&[][..], None),
    };
    let default_range = defaults
        .and_then(|d| d.get("editRange"))
        .and_then(|r| edit_range(r, doc, encoding));
    let default_format = defaults
        .and_then(|d| d.get("insertTextFormat"))
        .and_then(Value::as_u64);

    let mut out: Vec<(String, CompletionItem)> = items
        .iter()
        .filter_map(|item| {
            let label = string(item.get("label"))?;
            let text_edit = item.get("textEdit").and_then(|edit| {
                Some((
                    string(edit.get("newText"))?,
                    edit_range(edit, doc, encoding)?,
                ))
            });
            let (text, replace) = match (text_edit, default_range) {
                (Some((text, range)), _) => (text, Some(range)),
                (None, Some(range)) => (
                    string(item.get("textEditText")).unwrap_or(label),
                    Some(range),
                ),
                (None, None) => (string(item.get("insertText")).unwrap_or(label), None),
            };
            let format = item
                .get("insertTextFormat")
                .and_then(Value::as_u64)
                .or(default_format);
            let mut insert_text = if format == Some(SNIPPET_FORMAT) {
                strip_snippet(text)
            } else {
                text.to_string()
            };
            if insert_text.is_empty() && replace.is_none() {
                insert_text = label.to_string();
            }
            let detail = string(item.get("detail"))
                .or_else(|| string(item.get("labelDetails").and_then(|d| d.get("description"))))
                .filter(|d| !d.is_empty())
                .map(str::to_string);
            let sort_key = string(item.get("sortText")).unwrap_or(label).to_string();
            Some((
                sort_key,
                CompletionItem {
                    label: label.to_string(),
                    detail,
                    insert_text,
                    replace,
                },
            ))
        })
        .collect();
    // Stable, so equal keys keep the order the server sent them in.
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.into_iter().map(|(_, item)| item).collect()
}

/// The range of a `TextEdit` (`range`), an `InsertReplaceEdit` (`insert`:
/// text after the cursor is kept), or a bare range object.
fn edit_range(edit: &Value, doc: &DocText, encoding: Encoding) -> Option<(super::Pos, super::Pos)> {
    let range = edit
        .get("range")
        .or_else(|| edit.get("insert"))
        .unwrap_or(edit);
    doc_range(range, doc, encoding)
}

/// Reduce snippet syntax to the plain text it would insert: tab stops vanish,
/// placeholders become their default text, choices their first option, and
/// variables their default (or nothing). Anything that is not well-formed
/// snippet syntax is kept literally.
pub(crate) fn strip_snippet(snippet: &str) -> String {
    let mut parser = SnippetParser {
        chars: snippet.chars().collect(),
        unterminated: false,
    };
    let mut out = String::with_capacity(snippet.len());
    let mut i = 0;
    parser.text(&mut i, &mut out, 0);
    out
}

struct SnippetParser {
    chars: Vec<char>,
    /// Set once an element ran into the end of the input looking for its
    /// closing brace. From then on no element that needs such a scan is
    /// attempted, which keeps malformed input linear instead of rescanning
    /// the tail for every unclosed `${`.
    unterminated: bool,
}

impl SnippetParser {
    fn at(&self, i: usize) -> Option<char> {
        self.chars.get(i).copied()
    }

    /// Length of the tab stop number or variable name starting at `from`.
    fn name_len(&self, from: usize) -> usize {
        let rest = &self.chars[from.min(self.chars.len())..];
        match rest.first() {
            Some(c) if c.is_ascii_digit() => rest.iter().take_while(|c| c.is_ascii_digit()).count(),
            Some(c) if c.is_ascii_alphabetic() || *c == '_' => rest
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                .count(),
            _ => 0,
        }
    }

    /// Expand snippet text starting at `*i`. At `depth > 0` we are inside a
    /// placeholder default and stop at its closing brace.
    fn text(&mut self, i: &mut usize, out: &mut String, depth: usize) {
        while let Some(c) = self.at(*i) {
            match (c, self.at(*i + 1)) {
                ('\\', Some(escaped @ ('$' | '}' | '\\'))) => {
                    out.push(escaped);
                    *i += 2;
                }
                ('}', _) if depth > 0 => return,
                ('$', _) => {
                    if !self.element(i, out, depth) {
                        out.push('$');
                        *i += 1;
                    }
                }
                _ => {
                    out.push(c);
                    *i += 1;
                }
            }
        }
        if depth > 0 {
            self.unterminated = true;
        }
    }

    /// Try to consume one `$…` element at `*i`. Returns `false`, leaving `i`
    /// and `out` untouched, if this is not well-formed snippet syntax.
    fn element(&mut self, i: &mut usize, out: &mut String, depth: usize) -> bool {
        let mut j = *i + 1;
        if self.at(j) != Some('{') {
            // `$1` or `$name`: both insert nothing.
            let len = self.name_len(j);
            if len > 0 {
                *i = j + len;
            }
            return len > 0;
        }
        j += 1;
        let len = self.name_len(j);
        if len == 0 {
            return false;
        }
        j += len;
        let mut body = String::new();
        match self.at(j) {
            Some('}') => {}
            Some(':' | '|' | '/') if self.unterminated || depth >= MAX_SNIPPET_DEPTH => {
                return false
            }
            Some(':') => {
                // `${1:default}`; the default may itself contain snippets.
                j += 1;
                self.text(&mut j, &mut body, depth + 1);
            }
            Some('|') => {
                j += 1;
                self.first_choice(&mut j, &mut body);
            }
            Some('/') => self.skip_transform(&mut j),
            _ => return false,
        }
        if self.at(j) != Some('}') {
            return false;
        }
        out.push_str(&body);
        *i = j + 1;
        true
    }

    /// `${1|first,second|}` inserts the first choice. Leaves `*j` at the
    /// closing brace, or at the end of the input if there is none.
    fn first_choice(&mut self, j: &mut usize, body: &mut String) {
        let mut first_done = false;
        loop {
            match (self.at(*j), self.at(*j + 1)) {
                (Some('|'), Some('}')) => {
                    *j += 1;
                    return;
                }
                (Some('\\'), Some(escaped)) => {
                    if !first_done {
                        body.push(escaped);
                    }
                    *j += 2;
                }
                (Some(c), _) => {
                    first_done |= c == ',';
                    if !first_done {
                        body.push(c);
                    }
                    *j += 1;
                }
                (None, _) => {
                    self.unterminated = true;
                    return;
                }
            }
        }
    }

    /// `${name/regex/format/options}`: a transform inserts nothing we could
    /// know. Skip to its closing brace, honouring escapes and the braces of
    /// nested format elements.
    fn skip_transform(&mut self, j: &mut usize) {
        let mut nesting = 0usize;
        loop {
            match self.at(*j) {
                Some('\\') => *j += 1,
                Some('{') => nesting += 1,
                Some('}') if nesting == 0 => return,
                Some('}') => nesting -= 1,
                Some(_) => {}
                None => {
                    self.unterminated = true;
                    return;
                }
            }
            *j += 1;
        }
    }
}

/// Convert a `textDocument/hover` result into one markdown string (empty if
/// there is nothing to show).
pub(crate) fn hover(result: &Value) -> String {
    let Some(contents) = result.get("contents") else {
        return String::new();
    };
    let parts: Vec<String> = match contents {
        Value::Array(items) => items.iter().filter_map(hover_part).collect(),
        single => hover_part(single).into_iter().collect(),
    };
    parts.join("\n\n")
}

/// One `MarkedString` or `MarkupContent`, as markdown.
fn hover_part(part: &Value) -> Option<String> {
    let text = match part {
        Value::String(markdown) => markdown.trim().to_string(),
        Value::Object(map) => {
            let value = string(map.get("value"))?;
            if let Some(language) = string(map.get("language")) {
                // MarkedString code block.
                if value.trim().is_empty() {
                    return None;
                }
                code_block(language, value)
            } else if string(map.get("kind")) == Some("plaintext") {
                escape_markdown(value.trim())
            } else {
                value.trim().to_string()
            }
        }
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

/// Fence `code`, with a fence longer than any backtick run inside it.
fn code_block(language: &str, code: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in code.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat((longest + 1).max(3));
    format!(
        "{fence}{language}\n{}\n{fence}",
        code.trim_end_matches(['\r', '\n'])
    )
}

/// Make plain text render literally as markdown, keeping its line breaks.
fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for line in text.lines() {
        if !out.is_empty() {
            // Two trailing spaces force a line break.
            out.push_str("  \n");
        }
        for c in line.chars() {
            if matches!(
                c,
                '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|' | '~'
            ) {
                out.push('\\');
            }
            out.push(c);
        }
    }
    out
}

/// A definition target as sent by the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WireLocation {
    pub(crate) uri: String,
    pub(crate) pos: WirePos,
}

/// Convert a `textDocument/definition` result: `Location`, `Location[]`,
/// `LocationLink[]` or null. Duplicates are removed.
pub(crate) fn definition(result: &Value) -> Vec<WireLocation> {
    let items = match result {
        Value::Array(items) => items.as_slice(),
        Value::Object(_) => std::slice::from_ref(result),
        _ => &[],
    };
    let mut out: Vec<WireLocation> = Vec::new();
    for location in items.iter().filter_map(location) {
        if !out.contains(&location) {
            out.push(location);
        }
    }
    out
}

fn location(item: &Value) -> Option<WireLocation> {
    if let Some(uri) = string(item.get("targetUri")) {
        // LocationLink: prefer the symbol's name over its whole body.
        let target = item
            .get("targetSelectionRange")
            .and_then(range)
            .or_else(|| item.get("targetRange").and_then(range))?;
        return Some(WireLocation {
            uri: uri.to_string(),
            pos: target.0,
        });
    }
    let (start, _) = range(item.get("range")?)?;
    Some(WireLocation {
        uri: string(item.get("uri"))?.to_string(),
        pos: start,
    })
}

/// Convert a `textDocument/formatting` result (`TextEdit[]` or null), sorted
/// by position; edits at the same position keep the server's order.
pub(crate) fn text_edits(result: &Value, doc: &DocText, encoding: Encoding) -> Vec<TextEdit> {
    let mut out: Vec<TextEdit> = result
        .as_array()
        .map(|edits| {
            edits
                .iter()
                .filter_map(|edit| {
                    let (start, end) = doc_range(edit.get("range")?, doc, encoding)?;
                    let new_text = string(edit.get("newText"))?.to_string();
                    Some(TextEdit {
                        start,
                        end,
                        new_text,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|e| (e.start, e.end));
    out
}

#[cfg(test)]
mod tests {
    use super::super::types::Pos;
    use super::*;
    use serde_json::json;

    const UTF16: Encoding = Encoding::Utf16;

    fn pos(line: u32, col: u32) -> Pos {
        Pos { line, col }
    }
    fn wire(line: u32, character: u32) -> WirePos {
        WirePos { line, character }
    }
    fn doc() -> DocText {
        DocText::new("let 😀x = foo.ba;\r\nsecond line\n")
    }
    fn rng(l1: u32, c1: u32, l2: u32, c2: u32) -> Value {
        json!({"start": {"line": l1, "character": c1}, "end": {"line": l2, "character": c2}})
    }

    #[test]
    fn diagnostics_are_converted_and_sorted() {
        let items = json!([
            {"range": rng(1, 0, 1, 6), "severity": 2, "message": "unused\n", "source": "rustc", "code": "unused_variables"},
            // Columns are UTF-16: the emoji takes two units.
            {"range": rng(0, 6, 0, 7), "severity": 1, "message": "bad x", "code": 308},
            {"range": rng(0, 6, 0, 7), "severity": 4, "message": {"kind": "markdown", "value": "hint"}, "source": "clippy"},
            {"range": rng(0, 0, 0, 3), "message": "no severity"},
            {"range": rng(0, 4, 0, 4), "severity": 3, "message": "info", "source": ""},
        ]);
        let got = diagnostics(&items, &doc(), UTF16);
        let d = |start, end, severity, message: &str, source: Option<&str>| Diagnostic {
            start,
            end,
            severity,
            message: message.into(),
            source: source.map(str::to_string),
        };
        assert_eq!(
            got,
            vec![
                d(pos(0, 0), pos(0, 3), Severity::Error, "no severity", None),
                d(pos(0, 4), pos(0, 4), Severity::Info, "info", None),
                d(pos(0, 5), pos(0, 6), Severity::Error, "bad x", Some("308")),
                d(pos(0, 5), pos(0, 6), Severity::Hint, "hint", Some("clippy")),
                d(
                    pos(1, 0),
                    pos(1, 6),
                    Severity::Warning,
                    "unused",
                    Some("rustc(unused_variables)")
                ),
            ]
        );
    }

    #[test]
    fn diagnostics_tolerate_garbage() {
        let items = json!([
            null,
            42,
            {"message": "no range"},
            {"range": rng(0, 0, 0, 1)},
            {"range": {"start": {"line": 0}, "end": {"line": 0, "character": 1}}, "message": "half a range"},
            // Reversed, out of range, float and negative numbers.
            {"range": {"start": {"line": 99, "character": 5.0}, "end": {"line": -1, "character": -3}}, "message": "odd", "severity": 9},
        ]);
        let got = diagnostics(&items, &doc(), UTF16);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].start, got[0].end), (pos(0, 0), pos(2, 0)));
        assert_eq!(got[0].severity, Severity::Error);

        assert!(diagnostics(&Value::Null, &doc(), UTF16).is_empty());
        assert!(diagnostics(&json!({"not": "an array"}), &doc(), UTF16).is_empty());
    }

    #[test]
    fn diagnostics_honour_the_encoding() {
        let items = json!([{"range": rng(0, 8, 0, 9), "message": "x"}]);
        let at = |enc| diagnostics(&items, &doc(), enc)[0].start;
        assert_eq!(at(Encoding::Utf8), pos(0, 5));
        assert_eq!(at(Encoding::Utf16), pos(0, 7));
        assert_eq!(at(Encoding::Utf32), pos(0, 8));
    }

    fn item(label: &str, insert_text: &str, replace: Option<(Pos, Pos)>) -> CompletionItem {
        CompletionItem {
            label: label.into(),
            detail: None,
            insert_text: insert_text.into(),
            replace,
        }
    }

    #[test]
    fn completion_from_array() {
        let result = json!([
            {"label": "bar", "detail": "fn bar()", "sortText": "b"},
            {"label": "baz", "insertText": "baz()", "sortText": "a"},
            {"label": "skipped", "insertText": 5},
            {"no_label": true},
            "garbage",
        ]);
        assert_eq!(
            completion(&result, &doc(), UTF16),
            vec![
                item("baz", "baz()", None),
                CompletionItem {
                    detail: Some("fn bar()".into()),
                    ..item("bar", "bar", None)
                },
                item("skipped", "skipped", None),
            ]
        );
    }

    #[test]
    fn completion_from_list_with_text_edits() {
        let result = json!({
            "isIncomplete": true,
            "items": [
                // Plain TextEdit; range in UTF-16 units after the emoji.
                {"label": "bar", "textEdit": {"range": rng(0, 14, 0, 16), "newText": "bar"}},
                // InsertReplaceEdit: the insert range is used.
                {"label": "baz", "insertText": "ignored", "textEdit": {
                    "insert": rng(0, 14, 0, 16), "replace": rng(0, 14, 0, 17), "newText": "baz"}},
                // A broken textEdit falls back to insertText.
                {"label": "qux", "insertText": "qux!", "textEdit": {"newText": "x"}},
            ]
        });
        let span = Some((pos(0, 13), pos(0, 15)));
        assert_eq!(
            completion(&result, &doc(), UTF16),
            vec![
                item("bar", "bar", span),
                item("baz", "baz", span),
                item("qux", "qux!", None)
            ]
        );
    }

    #[test]
    fn completion_item_defaults() {
        let result = json!({
            "isIncomplete": false,
            "itemDefaults": {"editRange": {"insert": rng(1, 0, 1, 3), "replace": rng(1, 0, 1, 6)}, "insertTextFormat": 2},
            "items": [
                {"label": "one", "textEditText": "one($1)"},
                {"label": "two"},
                {"label": "three", "insertTextFormat": 1, "textEditText": "$three"},
                {"label": "four", "textEdit": {"range": rng(1, 7, 1, 11), "newText": "four${0}"}},
            ]
        });
        let default = Some((pos(1, 0), pos(1, 3)));
        assert_eq!(
            completion(&result, &doc(), UTF16),
            vec![
                item("four", "four", Some((pos(1, 7), pos(1, 11)))),
                item("one", "one()", default),
                item("three", "$three", default),
                item("two", "two", default),
            ]
        );
        // A bare range as the default.
        let result =
            json!({"itemDefaults": {"editRange": rng(1, 0, 1, 6)}, "items": [{"label": "x"}]});
        assert_eq!(
            completion(&result, &doc(), UTF16),
            vec![item("x", "x", Some((pos(1, 0), pos(1, 6))))]
        );
    }

    #[test]
    fn completion_snippets_details_and_order() {
        let result = json!({"isIncomplete": false, "items": [
            {"label": "println!(…)", "insertText": "println!(\"$1\")$0", "insertTextFormat": 2,
             "labelDetails": {"description": "macro"}},
            {"label": "for", "insertText": "for ${1:item} in ${2:items} {\n\t$0\n}", "insertTextFormat": 2, "detail": ""},
            // `$` is literal unless the item says it is a snippet.
            {"label": "$_GET", "insertText": "$_GET", "insertTextFormat": 1},
            {"label": "$price"},
            // A snippet that expands to nothing falls back to the label.
            {"label": "empty", "insertText": "$0", "insertTextFormat": 2},
            // Without sortText the label is the key; equal keys keep order.
            {"label": "a", "sortText": "zz"},
            {"label": "b", "sortText": "zz"},
        ]});
        let got = completion(&result, &doc(), UTF16);
        let labels: Vec<_> = got
            .iter()
            .map(|c| (c.label.as_str(), c.insert_text.as_str()))
            .collect();
        assert_eq!(
            labels,
            vec![
                ("$_GET", "$_GET"),
                ("$price", "$price"),
                ("empty", "empty"),
                ("for", "for item in items {\n\t\n}"),
                ("println!(…)", "println!(\"\")"),
                ("a", "a"),
                ("b", "b"),
            ]
        );
        assert_eq!(got[3].detail, None);
        assert_eq!(got[4].detail.as_deref(), Some("macro"));
    }

    #[test]
    fn completion_empty_results() {
        for result in [
            Value::Null,
            json!([]),
            json!({"isIncomplete": false, "items": []}),
            json!({}),
            json!(7),
        ] {
            assert!(completion(&result, &doc(), UTF16).is_empty(), "{result}");
        }
    }

    #[test]
    fn snippets_are_stripped() {
        let cases = [
            ("plain", "plain"),
            ("$1", ""),
            ("foo($1, $2)$0", "foo(, )"),
            ("${1:foo}", "foo"),
            ("${1}", ""),
            (
                "fn ${1:name}(${2:args}) -> ${3:()} {$0}",
                "fn name(args) -> () {}",
            ),
            ("${1:outer ${2:inner} tail}", "outer inner tail"),
            ("${1|one,two,three|}", "one"),
            ("${1|a\\,b,c|}", "a,b"),
            ("${1||}", ""),
            ("$TM_FILENAME", ""),
            ("${TM_SELECTED_TEXT}", ""),
            ("${TM_SELECTED_TEXT:fallback}", "fallback"),
            ("${TM_FILENAME/(.*)\\..+$/$1/}", ""),
            ("${1/(.*)/${1:/upcase}/}!", "!"),
            ("cost: \\$5 \\} \\\\ done", "cost: $5 } \\ done"),
            ("a\\nb", "a\\nb"),
            ("${1:a\\}b}", "a}b"),
            // Not snippet syntax: left alone.
            ("$", "$"),
            ("100$ and $ {x}", "100$ and $ {x}"),
            ("${", "${"),
            ("${1:unterminated", "${1:unterminated"),
            ("${1|a,b", "${1|a,b"),
            ("${}", "${}"),
            ("${1?x}", "${1?x}"),
            ("}{", "}{"),
            ("漢字 ${1:é😀} $2", "漢字 é😀 "),
        ];
        for (snippet, expected) in cases {
            assert_eq!(strip_snippet(snippet), expected, "{snippet:?}");
        }
    }

    #[test]
    fn deeply_nested_snippets_do_not_overflow() {
        let depth = 10_000;
        let snippet = "${1:".repeat(depth) + "x" + &"}".repeat(depth);
        // Too deep to expand fully; what matters is that it terminates.
        assert!(strip_snippet(&snippet).contains('x'));
    }

    #[test]
    fn unterminated_snippets_stay_linear() {
        for opener in ["${1:", "${1|", "${1/", "${1:${2|a${3/"] {
            let snippet = opener.repeat(20_000);
            let started = std::time::Instant::now();
            assert_eq!(strip_snippet(&snippet), snippet);
            assert!(
                started.elapsed() < std::time::Duration::from_secs(5),
                "{opener}"
            );
        }
    }

    #[test]
    fn hover_variants() {
        // MarkupContent, markdown.
        assert_eq!(
            hover(
                &json!({"contents": {"kind": "markdown", "value": "\n```rust\nfn f()\n```\n---\ndocs *here*\n"}})
            ),
            "```rust\nfn f()\n```\n---\ndocs *here*"
        );
        // MarkupContent, plain text: escaped, line breaks kept.
        assert_eq!(
            hover(&json!({"contents": {"kind": "plaintext", "value": "a_b *c*\n<T> [x] #1"}})),
            "a\\_b \\*c\\*  \n\\<T\\> \\[x\\] \\#1"
        );
        // MarkedString: bare string and code block.
        assert_eq!(
            hover(&json!({"contents": "just **text**"})),
            "just **text**"
        );
        assert_eq!(
            hover(&json!({"contents": {"language": "go", "value": "func F()\n"}})),
            "```go\nfunc F()\n```"
        );
        // Array of MarkedStrings; empty ones are dropped.
        assert_eq!(
            hover(
                &json!({"contents": [{"language": "ts", "value": "const x: number"}, "", "The docs.", {"language": "ts", "value": " "}, 5], "range": rng(0, 0, 0, 1)})
            ),
            "```ts\nconst x: number\n```\n\nThe docs."
        );
        // Code containing a fence gets a longer one.
        assert_eq!(
            hover(&json!({"contents": {"language": "md", "value": "```\ncode\n```"}})),
            "````md\n```\ncode\n```\n````"
        );
    }

    #[test]
    fn hover_empty_results() {
        for result in [
            Value::Null,
            json!({}),
            json!({"contents": null}),
            json!({"contents": []}),
            json!({"contents": ""}),
            json!({"contents": {"kind": "markdown", "value": "  \n"}}),
            json!({"contents": {"kind": "markdown"}}),
            json!("text outside contents"),
        ] {
            assert_eq!(hover(&result), "", "{result}");
        }
    }

    #[test]
    fn definition_variants() {
        let loc = |uri: &str, line, character| WireLocation {
            uri: uri.into(),
            pos: wire(line, character),
        };
        // Location.
        assert_eq!(
            definition(&json!({"uri": "file:///a.rs", "range": rng(3, 4, 3, 9)})),
            vec![loc("file:///a.rs", 3, 4)]
        );
        // Location[], with a duplicate and garbage.
        assert_eq!(
            definition(&json!([
                {"uri": "file:///a.rs", "range": rng(3, 4, 3, 9)},
                {"uri": "file:///b.rs", "range": rng(0, 0, 0, 0)},
                {"uri": "file:///a.rs", "range": rng(3, 4, 5, 0)},
                {"uri": "file:///c.rs"},
                {"range": rng(1, 1, 1, 1)},
                null,
            ])),
            vec![loc("file:///a.rs", 3, 4), loc("file:///b.rs", 0, 0)]
        );
        // LocationLink[]: the selection range wins over the full range.
        assert_eq!(
            definition(&json!([
                {"originSelectionRange": rng(9, 9, 9, 9), "targetUri": "file:///a.rs",
                 "targetRange": rng(10, 0, 20, 1), "targetSelectionRange": rng(10, 7, 10, 11)},
                {"targetUri": "file:///b.rs", "targetRange": rng(2, 0, 4, 0)},
                {"targetUri": "file:///c.rs"},
            ])),
            vec![loc("file:///a.rs", 10, 7), loc("file:///b.rs", 2, 0)]
        );
        for result in [Value::Null, json!([]), json!({}), json!("x")] {
            assert!(definition(&result).is_empty(), "{result}");
        }
    }

    #[test]
    fn formatting_edits_are_converted_and_sorted() {
        let result = json!([
            {"range": rng(1, 0, 1, 6), "newText": "SECOND"},
            {"range": rng(0, 7, 0, 7), "newText": "b"},
            {"range": rng(0, 7, 0, 7), "newText": "a"},
            {"range": rng(0, 0, 0, 3), "newText": "const"},
            {"range": rng(0, 0, 0, 3)},
            {"newText": "no range"},
        ]);
        let e = |start, end, new_text: &str| TextEdit {
            start,
            end,
            new_text: new_text.into(),
        };
        assert_eq!(
            text_edits(&result, &doc(), UTF16),
            vec![
                e(pos(0, 0), pos(0, 3), "const"),
                e(pos(0, 6), pos(0, 6), "b"),
                e(pos(0, 6), pos(0, 6), "a"),
                e(pos(1, 0), pos(1, 6), "SECOND"),
            ]
        );
        assert!(text_edits(&Value::Null, &doc(), UTF16).is_empty());
        assert!(text_edits(&json!({}), &doc(), UTF16).is_empty());
    }
}

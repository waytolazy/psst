//! Find / replace logic (regex, case, whole word) and the find bar state.

use super::buffer::is_word_char;
use regex::{Regex, RegexBuilder};
use std::ops::Range;

/// Most matches kept for highlighting / counting.
pub const MATCH_LIMIT: usize = 50_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

/// Compile the query. Plain queries are escaped; case-insensitivity is
/// Unicode-aware.
pub fn build_regex(query: &str, opts: FindOptions) -> Result<Regex, String> {
    let pat = if opts.regex { query.to_string() } else { regex::escape(query) };
    RegexBuilder::new(&pat)
        .case_insensitive(!opts.case_sensitive)
        .multi_line(true)
        .size_limit(50 * 1024 * 1024)
        .build()
        .map_err(|e| match e {
            regex::Error::Syntax(s) => s.lines().last().unwrap_or("invalid pattern").trim().to_string(),
            regex::Error::CompiledTooBig(_) => "pattern too large".into(),
            _ => "invalid pattern".into(),
        })
}

/// Whether `r` is delimited by non-word characters (or text edges).
pub fn is_whole_word(text: &str, r: &Range<usize>) -> bool {
    let before = text[..r.start].chars().next_back();
    let after = text[r.end..].chars().next();
    !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char)
}

/// All non-empty matches (at most `limit`).
pub fn find_all(text: &str, re: &Regex, whole_word: bool, limit: usize) -> Vec<Range<usize>> {
    re.find_iter(text)
        .map(|m| m.range())
        .filter(|r| !r.is_empty() && (!whole_word || is_whole_word(text, r)))
        .take(limit)
        .collect()
}

/// Interpret `\n`, `\t` and `\\` in a regex replacement string.
fn unescape(rep: &str) -> String {
    let mut out = String::with_capacity(rep.len());
    let mut it = rep.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some(o) => {
                    out.push('\\');
                    out.push(o);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Replacement text for the match at `m`: literal, or with `$1`/`${name}`
/// expanded in regex mode.
pub fn replacement_for(text: &str, m: &Range<usize>, re: &Regex, rep: &str, regex_mode: bool) -> String {
    if !regex_mode {
        return rep.to_string();
    }
    let rep = unescape(rep);
    match re.captures_at(text, m.start) {
        Some(caps) if caps.get(0).is_some_and(|c| c.range() == *m) => {
            let mut dst = String::new();
            caps.expand(&rep, &mut dst);
            dst
        }
        _ => rep,
    }
}

/// Replace all `matches` (sorted, non-overlapping). Returns one edit spanning
/// the first to last match, so huge replace-alls stay cheap to apply and undo.
pub fn replace_all(
    text: &str,
    matches: &[Range<usize>],
    re: &Regex,
    rep: &str,
    regex_mode: bool,
) -> Option<(Range<usize>, String)> {
    let first = matches.first()?.start;
    let last = matches.last()?.end;
    let mut out = String::with_capacity(last - first);
    let mut pos = first;
    for m in matches {
        out.push_str(&text[pos..m.start]);
        out.push_str(&replacement_for(text, m, re, rep, regex_mode));
        pos = m.end;
    }
    Some((first..last, out))
}

/// Find bar state.
#[derive(Default)]
pub struct FindState {
    pub open: bool,
    pub replace_open: bool,
    pub query: String,
    pub replacement: String,
    pub opts: FindOptions,
    pub matches: Vec<Range<usize>>,
    /// Index of the current match.
    pub current: Option<usize>,
    pub error: Option<String>,
    /// Focus (and select) the query field next frame.
    pub focus_query: bool,
    /// More matches exist than [`MATCH_LIMIT`].
    pub truncated: bool,
    key: Option<(String, FindOptions, u64)>,
    regex: Option<Regex>,
}

impl FindState {
    /// Recompute matches if the query, options or text changed.
    pub fn refresh(&mut self, text: &str, version: u64) {
        let key = (self.query.clone(), self.opts, version);
        if self.key.as_ref() == Some(&key) {
            return;
        }
        self.key = Some(key);
        self.matches.clear();
        self.error = None;
        self.regex = None;
        self.truncated = false;
        if self.query.is_empty() {
            self.current = None;
            return;
        }
        match build_regex(&self.query, self.opts) {
            Ok(re) => {
                self.matches = find_all(text, &re, self.opts.whole_word, MATCH_LIMIT + 1);
                self.truncated = self.matches.len() > MATCH_LIMIT;
                self.matches.truncate(MATCH_LIMIT);
                self.regex = Some(re);
            }
            Err(e) => self.error = Some(e),
        }
        if self.current.is_some_and(|c| c >= self.matches.len()) {
            self.current = None;
        }
    }

    pub fn regex(&self) -> Option<&Regex> {
        self.regex.as_ref()
    }

    /// First match starting at or after `offset` (wrapping).
    pub fn next_from(&self, offset: usize) -> Option<usize> {
        if self.matches.is_empty() {
            return None;
        }
        let i = self.matches.partition_point(|m| m.start < offset);
        Some(if i >= self.matches.len() { 0 } else { i })
    }

    /// Last match starting before `offset` (wrapping).
    pub fn prev_from(&self, offset: usize) -> Option<usize> {
        if self.matches.is_empty() {
            return None;
        }
        let i = self.matches.partition_point(|m| m.start < offset);
        Some(if i == 0 { self.matches.len() - 1 } else { i - 1 })
    }

    /// Matches intersecting `range` (for painting).
    pub fn matches_in(&self, range: Range<usize>) -> &[Range<usize>] {
        let a = self.matches.partition_point(|m| m.end <= range.start);
        let b = self.matches.partition_point(|m| m.start < range.end);
        &self.matches[a..b.max(a)]
    }

    /// Forget cached results (e.g. after replace).
    pub fn invalidate(&mut self) {
        self.key = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(case: bool, word: bool, re: bool) -> FindOptions {
        FindOptions { case_sensitive: case, whole_word: word, regex: re }
    }

    fn find(text: &str, q: &str, o: FindOptions) -> Vec<Range<usize>> {
        find_all(text, &build_regex(q, o).unwrap(), o.whole_word, usize::MAX)
    }

    #[test]
    fn plain_and_case() {
        let t = "Foo foo FOO food";
        assert_eq!(find(t, "foo", opts(false, false, false)).len(), 4);
        assert_eq!(find(t, "foo", opts(true, false, false)), vec![4..7, 12..15]);
        assert_eq!(find(t, "foo", opts(false, true, false)).len(), 3);
        // Special characters are literal without regex mode.
        assert_eq!(find("a.b axb", "a.b", opts(true, false, false)), vec![0..3]);
        assert_eq!(find("a.b axb", "a.b", opts(true, false, true)).len(), 2);
    }

    #[test]
    fn unicode() {
        let t = "Straße STRASSE straße ÄÖÜ äöü";
        assert_eq!(find(t, "straße", opts(false, false, false)).len(), 2);
        assert_eq!(find(t, "äöü", opts(false, false, false)).len(), 2);
        // Whole word with non-ASCII word chars.
        assert_eq!(find("xé é éx", "é", opts(true, true, false)), vec![4..6]);
        let r = find("日本語 本", "本", opts(true, false, false));
        assert_eq!(r, vec![3..6, 10..13]);
        for m in r {
            assert!("日本語 本".is_char_boundary(m.start) && "日本語 本".is_char_boundary(m.end));
        }
    }

    #[test]
    fn regex_mode_and_errors() {
        assert_eq!(find("a1 b22 c333", r"\d+", opts(true, false, true)), vec![1..2, 4..6, 8..11]);
        assert_eq!(find("ab\ncd", "^c", opts(true, false, true)), vec![3..4]);
        // Empty matches are skipped.
        assert!(find("abc", "x*", opts(true, false, true)).is_empty());
        assert!(build_regex("(", opts(true, false, true)).is_err());
        assert!(build_regex("(", opts(true, false, false)).is_ok());
    }

    #[test]
    fn replace_literal_and_regex() {
        let t = "foo bar foo";
        let o = opts(true, false, false);
        let re = build_regex("foo", o).unwrap();
        let ms = find_all(t, &re, false, usize::MAX);
        let (r, s) = replace_all(t, &ms, &re, "$1x", false).unwrap();
        assert_eq!(r, 0..11);
        assert_eq!(s, "$1x bar $1x");

        let o = opts(true, false, true);
        let re = build_regex(r"(\w+)=(\d+)", o).unwrap();
        let t = "a=1, bb=22";
        let ms = find_all(t, &re, false, usize::MAX);
        let (r, s) = replace_all(t, &ms, &re, "$2:$1", true).unwrap();
        let mut out = t.to_string();
        out.replace_range(r, &s);
        assert_eq!(out, "1:a, 22:bb");
        assert_eq!(replacement_for(t, &ms[0], &re, r"${1}\n\t\\", true), "a\n\t\\");
        assert!(replace_all(t, &[], &re, "", true).is_none());
    }

    #[test]
    fn replace_respects_context_anchors() {
        let o = opts(true, false, true);
        let re = build_regex(r"\bx", o).unwrap();
        let t = "x ax x";
        let ms = find_all(t, &re, false, usize::MAX);
        assert_eq!(ms, vec![0..1, 5..6]);
        let (r, s) = replace_all(t, &ms, &re, "y", true).unwrap();
        let mut out = t.to_string();
        out.replace_range(r, &s);
        assert_eq!(out, "y ax y");
    }

    #[test]
    fn state_navigation() {
        let mut f = FindState { query: "a".into(), ..Default::default() };
        f.refresh("a_a_a", 1);
        assert_eq!(f.matches.len(), 3);
        assert_eq!(f.next_from(0), Some(0));
        assert_eq!(f.next_from(1), Some(1));
        assert_eq!(f.next_from(5), Some(0));
        assert_eq!(f.prev_from(0), Some(2));
        assert_eq!(f.prev_from(3), Some(1));
        assert_eq!(f.matches_in(1..3).to_vec(), vec![Range { start: 2, end: 3 }]);
        assert_eq!(f.matches_in(0..5).len(), 3);
        f.query = "(".into();
        f.opts.regex = true;
        f.refresh("a_a_a", 1);
        assert!(f.error.is_some());
        assert!(f.matches.is_empty());
        assert_eq!(f.next_from(0), None);
        f.query.clear();
        f.refresh("a", 2);
        assert!(f.error.is_none());
    }
}

//! Vim emulation as a pure state machine over a [`VimHost`] (text + cursor +
//! undo). Insert-mode typing is passed through to the editor (so auto-indent,
//! completion and IME keep working) and only recorded for `.` repeat.

use super::buffer::{floor_boundary, is_word_char, next_boundary, prev_boundary, Buffer};
use super::ops::{self, Indent};
use super::find;
use std::ops::Range;

/// What the engine needs from the editor.
pub trait VimHost {
    fn buf(&self) -> &Buffer;
    /// Caret (byte offset).
    fn cursor(&self) -> usize;
    /// Collapse the selection to `at`.
    fn set_cursor(&mut self, at: usize);
    /// Show a selection `anchor..head` (head is where the caret is drawn).
    fn set_selection(&mut self, anchor: usize, head: usize);
    fn replace(&mut self, range: Range<usize>, text: &str);
    fn undo(&mut self) -> bool;
    fn redo(&mut self) -> bool;
    fn begin_group(&mut self);
    fn end_group(&mut self);
    fn indent(&self) -> Indent;
    /// Visible lines (for Ctrl+D/U/F/B).
    fn page_lines(&self) -> usize {
        20
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Insert,
    Visual,
    VisualLine,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Visual => "VISUAL",
            Mode::VisualLine => "V-LINE",
        }
    }
}

/// A key as the engine sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VimKey {
    Char(char),
    /// Text inserted by the editor in insert mode (paste, IME, completion).
    Text(String),
    Esc,
    Enter,
    Backspace,
    Delete,
    Tab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    /// Ctrl + lower-case letter.
    Ctrl(char),
}

/// App-level actions requested by ex commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VimRequest {
    Save,
    Close,
    SaveClose,
    /// `:q!`: close discarding changes.
    ForceClose,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct KeyResult {
    /// False: the editor should process the key itself (insert mode).
    pub handled: bool,
    pub requests: Vec<VimRequest>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Delete,
    Change,
    Yank,
    Indent,
    Outdent,
    Lower,
    Upper,
    ToggleCase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    None,
    G,
    Z,
    /// f F t T
    Find(char),
    Replace,
    /// Text object; `true` = inner.
    Object(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Exclusive,
    Inclusive,
    Linewise,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    Up,
    Down,
    LineStart,
    FirstNonBlank,
    LineEnd,
    WordFwd(bool),
    WordBack(bool),
    WordEnd(bool),
    /// `G` (count = line).
    LastLine,
    /// `gg`
    FirstLine,
    Find(char, char, bool),
    RepeatFind(bool),
    MatchPair,
    ParaFwd,
    ParaBack,
    SearchNext(bool),
    NextLineStart,
    PrevLineStart,
    HalfPageDown,
    HalfPageUp,
    PageDown,
    PageUp,
}

impl Motion {
    fn vertical(self) -> bool {
        matches!(
            self,
            Motion::Up
                | Motion::Down
                | Motion::HalfPageDown
                | Motion::HalfPageUp
                | Motion::PageDown
                | Motion::PageUp
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Register {
    text: String,
    linewise: bool,
}

/// The vim state machine.
pub struct Vim {
    mode: Mode,
    count: Option<usize>,
    op: Option<(Op, Option<usize>)>,
    pending: Pending,
    vanchor: usize,
    vhead: usize,
    cmdline: Option<(char, String)>,
    /// Keys of the command in progress.
    keys: Vec<VimKey>,
    /// Keys of the change being recorded through insert mode.
    rec: Vec<VimKey>,
    recording: bool,
    last_change: Vec<VimKey>,
    last_find: Option<(char, char)>,
    last_search: Option<(String, bool)>,
    register: Register,
    desired_col: Option<usize>,
    replaying: bool,
    group_open: bool,
    /// Status message (errors like "Pattern not found").
    pub message: Option<String>,
}

impl Default for Vim {
    fn default() -> Self {
        Self::new()
    }
}

const MAX_COUNT: usize = 99_999;

fn char_at(text: &str, i: usize) -> Option<char> {
    text.get(i..).and_then(|s| s.chars().next())
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Cls {
    Space,
    Word,
    Punct,
}

fn cls(c: char, big: bool) -> Cls {
    if c.is_whitespace() {
        Cls::Space
    } else if big || is_word_char(c) {
        Cls::Word
    } else {
        Cls::Punct
    }
}

fn first_non_blank(buf: &Buffer, line: usize) -> usize {
    buf.line_start(line) + buf.indent_of(line).len()
}

/// Valid normal-mode cursor: on a char, never on the newline of a non-empty line.
fn clamp_normal(buf: &Buffer, off: usize) -> usize {
    let off = buf.clamp(off);
    let line = buf.line_of(off);
    let (ls, le) = (buf.line_start(line), buf.line_end(line));
    if off >= le && le > ls {
        prev_boundary(buf.text(), le)
    } else {
        off.max(ls)
    }
}

fn word_fwd(text: &str, mut p: usize, big: bool) -> usize {
    let Some(c) = char_at(text, p) else { return text.len() };
    let k = cls(c, big);
    if k != Cls::Space {
        while let Some(c) = char_at(text, p) {
            if c == '\n' || cls(c, big) != k {
                break;
            }
            p += c.len_utf8();
        }
    }
    while let Some(c) = char_at(text, p) {
        if c == '\n' {
            p += 1;
            if char_at(text, p) == Some('\n') {
                return p;
            }
            continue;
        }
        if !c.is_whitespace() {
            break;
        }
        p += c.len_utf8();
    }
    p
}

fn word_back(text: &str, p: usize, big: bool) -> usize {
    if p == 0 {
        return 0;
    }
    let mut p = prev_boundary(text, p);
    loop {
        let Some(c) = char_at(text, p) else { return p };
        if c == '\n' && (p == 0 || text.as_bytes()[p - 1] == b'\n') {
            return p;
        }
        if !c.is_whitespace() {
            break;
        }
        if p == 0 {
            return 0;
        }
        p = prev_boundary(text, p);
    }
    let k = char_at(text, p).map_or(Cls::Space, |c| cls(c, big));
    while p > 0 {
        let q = prev_boundary(text, p);
        match char_at(text, q) {
            Some(c) if c != '\n' && cls(c, big) == k => p = q,
            _ => break,
        }
    }
    p
}

fn word_end(text: &str, p: usize, big: bool) -> usize {
    let mut p = next_boundary(text, p);
    while let Some(c) = char_at(text, p) {
        if !c.is_whitespace() {
            break;
        }
        p += c.len_utf8();
    }
    if p >= text.len() {
        return prev_boundary(text, text.len());
    }
    run_end(text, p, big)
}

/// Last char of the class run starting at `p`.
fn run_end(text: &str, mut p: usize, big: bool) -> usize {
    let Some(c) = char_at(text, p) else { return p };
    let k = cls(c, big);
    loop {
        let q = next_boundary(text, p);
        match char_at(text, q) {
            Some(c) if c != '\n' && cls(c, big) == k => p = q,
            _ => return p,
        }
    }
}

/// Offset of the `close` matching the `open` at `o`.
fn scan_forward(text: &str, o: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0i32;
    for (i, ch) in text[o..].char_indices() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some(o + i);
            }
        }
    }
    None
}

/// Offset of the `open` matching the `close` at `c`.
fn scan_back(text: &str, c: usize, open: char, close: char) -> Option<usize> {
    let end = next_boundary(text, c);
    let mut depth = 0i32;
    for (i, ch) in text[..end].char_indices().rev() {
        if ch == close {
            depth += 1;
        } else if ch == open {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// `%`: the bracket matching the one at `pos`.
fn match_pair(text: &str, pos: usize) -> Option<usize> {
    match char_at(text, pos)? {
        '(' => scan_forward(text, pos, '(', ')'),
        '[' => scan_forward(text, pos, '[', ']'),
        '{' => scan_forward(text, pos, '{', '}'),
        ')' => scan_back(text, pos, '(', ')'),
        ']' => scan_back(text, pos, '[', ']'),
        '}' => scan_back(text, pos, '{', '}'),
        _ => None,
    }
}

/// The `count`-th bracket pair enclosing `pos` (a bracket under the cursor
/// counts as enclosing): (open, close) offsets.
fn enclosing_pair(text: &str, pos: usize, open: char, close: char, count: usize) -> Option<(usize, usize)> {
    let at = char_at(text, pos);
    let mut found: Option<(usize, usize)> = None;
    for round in 0..count.max(1) {
        let o = if round == 0 && at == Some(open) {
            pos
        } else if round == 0 && at == Some(close) {
            scan_back(text, pos, open, close)?
        } else {
            let upto = found.map_or(pos, |f| f.0);
            let mut depth = 0i32;
            let mut o = None;
            for (i, ch) in text[..upto].char_indices().rev() {
                if ch == close {
                    depth += 1;
                } else if ch == open {
                    if depth == 0 {
                        o = Some(i);
                        break;
                    }
                    depth -= 1;
                }
            }
            o?
        };
        found = Some((o, scan_forward(text, o, open, close)?));
    }
    found
}

fn is_blank_line(buf: &Buffer, l: usize) -> bool {
    buf.line(l).trim().is_empty()
}

impl Vim {
    pub fn new() -> Self {
        Vim {
            mode: Mode::Normal,
            count: None,
            op: None,
            pending: Pending::None,
            vanchor: 0,
            vhead: 0,
            cmdline: None,
            keys: Vec::new(),
            rec: Vec::new(),
            recording: false,
            last_change: Vec::new(),
            last_find: None,
            last_search: None,
            register: Register::default(),
            desired_col: None,
            replaying: false,
            group_open: false,
            message: None,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Where to draw the block cursor (the visual head in visual modes).
    pub fn block_cursor(&self, host_cursor: usize) -> usize {
        match self.mode {
            Mode::Visual | Mode::VisualLine => self.vhead,
            _ => host_cursor,
        }
    }

    /// Command line being typed (`:wq`, `/foo`), for the status line.
    pub fn cmdline(&self) -> Option<String> {
        self.cmdline.as_ref().map(|(c, s)| format!("{c}{s}"))
    }

    /// Pending keys (count/operator), for the status line.
    pub fn pending_keys(&self) -> String {
        let mut s = String::new();
        for k in &self.keys {
            match k {
                VimKey::Char(c) => s.push(*c),
                VimKey::Ctrl(c) => {
                    s.push('^');
                    s.push(c.to_ascii_uppercase());
                }
                _ => {}
            }
        }
        s
    }

    /// The last search pattern (for highlighting).
    pub fn last_search(&self) -> Option<&str> {
        self.last_search.as_ref().map(|s| s.0.as_str())
    }

    /// Back to normal mode with nothing pending (e.g. vim mode toggled).
    pub fn reset(&mut self, host: &mut dyn VimHost) {
        self.clear_pending();
        self.cmdline = None;
        self.recording = false;
        if self.group_open {
            host.end_group();
            self.group_open = false;
        }
        if self.mode != Mode::Normal {
            self.mode = Mode::Normal;
            let c = clamp_normal(host.buf(), host.cursor());
            host.set_cursor(c);
        }
    }

    /// Call after the editor changed the selection itself (mouse): a non-empty
    /// selection enters visual mode, an empty one leaves it.
    pub fn sync_selection(&mut self, sel: super::buffer::Selection, host: &mut dyn VimHost) {
        if self.mode == Mode::Insert {
            return;
        }
        self.clear_pending();
        if sel.is_empty() {
            self.mode = Mode::Normal;
            let c = clamp_normal(host.buf(), sel.head);
            host.set_cursor(c);
        } else {
            self.mode = Mode::Visual;
            self.vanchor = sel.anchor;
            self.vhead = if sel.head > sel.anchor { prev_boundary(host.buf().text(), sel.head) } else { sel.head };
            self.update_visual(host);
        }
    }

    fn clear_pending(&mut self) {
        self.count = None;
        self.op = None;
        self.pending = Pending::None;
        self.keys.clear();
    }

    fn open_group(&mut self, host: &mut dyn VimHost) {
        if !self.group_open {
            host.begin_group();
            self.group_open = true;
        }
    }

    fn close_group(&mut self, host: &mut dyn VimHost) {
        if self.group_open {
            host.end_group();
            self.group_open = false;
        }
    }

    /// Feed one key.
    pub fn handle_key(&mut self, key: VimKey, host: &mut dyn VimHost) -> KeyResult {
        let mut out = KeyResult { handled: true, requests: Vec::new() };
        if self.cmdline.is_some() {
            self.cmdline_key(key, host, &mut out);
        } else if self.mode == Mode::Insert {
            self.insert_key(key, host, &mut out);
        } else {
            if !matches!(key, VimKey::Char(_)) || self.keys.is_empty() {
                self.message = None;
            }
            self.command_key(key, host, &mut out);
        }
        out
    }

    // ------------------------------------------------------------ insert mode

    fn insert_key(&mut self, key: VimKey, host: &mut dyn VimHost, out: &mut KeyResult) {
        if key == VimKey::Esc || key == VimKey::Ctrl('[') || key == VimKey::Ctrl('c') {
            if self.recording {
                self.rec.push(VimKey::Esc);
                if !self.replaying {
                    self.last_change = std::mem::take(&mut self.rec);
                }
                self.recording = false;
            }
            self.mode = Mode::Normal;
            let buf = host.buf();
            let c = host.cursor();
            let ls = buf.line_start(buf.line_of(c));
            let c = if c > ls { prev_boundary(buf.text(), c) } else { c };
            let c = clamp_normal(host.buf(), c);
            host.set_cursor(c);
            self.close_group(host);
            self.desired_col = None;
            return;
        }
        let recordable = matches!(
            key,
            VimKey::Char(_) | VimKey::Text(_) | VimKey::Enter | VimKey::Backspace | VimKey::Delete | VimKey::Tab
        );
        if self.recording && recordable {
            self.rec.push(key.clone());
        }
        if !self.replaying {
            out.handled = false;
            return;
        }
        // Replaying a recorded insert: perform it ourselves.
        let c = host.cursor();
        match key {
            VimKey::Char(ch) => host.replace(c..c, &ch.to_string()),
            VimKey::Text(s) => host.replace(c..c, &s),
            VimKey::Tab => {
                let u = host.indent().unit();
                host.replace(c..c, &u);
            }
            VimKey::Enter => {
                let buf = host.buf();
                let ind = buf.indent_of(buf.line_of(c)).to_string();
                host.replace(c..c, &format!("\n{ind}"));
            }
            VimKey::Backspace => {
                let p = prev_boundary(host.buf().text(), c);
                host.replace(p..c, "");
            }
            VimKey::Delete => {
                let n = next_boundary(host.buf().text(), c);
                host.replace(c..n, "");
            }
            _ => {}
        }
    }

    fn enter_insert(&mut self, host: &mut dyn VimHost, at: usize) {
        self.open_group(host);
        self.mode = Mode::Insert;
        host.set_cursor(at);
        if !self.replaying {
            self.rec = std::mem::take(&mut self.keys);
            self.recording = true;
        }
        self.count = None;
        self.op = None;
        self.pending = Pending::None;
        self.keys.clear();
    }

    // ------------------------------------------------------------ command line

    fn cmdline_key(&mut self, key: VimKey, host: &mut dyn VimHost, out: &mut KeyResult) {
        let Some((kind, mut s)) = self.cmdline.take() else { return };
        match key {
            VimKey::Esc | VimKey::Ctrl('c') | VimKey::Ctrl('[') => {
                self.clear_pending();
                return;
            }
            VimKey::Backspace => {
                if s.pop().is_none() {
                    self.clear_pending();
                    return;
                }
            }
            VimKey::Char(c) => s.push(c),
            VimKey::Text(t) => s.push_str(&t),
            VimKey::Enter => {
                match kind {
                    ':' => self.ex_command(&s, host, out),
                    _ => {
                        let fwd = kind == '/';
                        if s.is_empty() {
                            if let Some(last) = &mut self.last_search {
                                last.1 = fwd;
                            }
                        } else {
                            self.last_search = Some((s, fwd));
                        }
                        self.run_motion(Motion::SearchNext(false), host);
                    }
                }
                return;
            }
            _ => {}
        }
        self.cmdline = Some((kind, s));
    }

    fn ex_command(&mut self, cmd: &str, host: &mut dyn VimHost, out: &mut KeyResult) {
        let cmd = cmd.trim();
        self.clear_pending();
        if self.mode != Mode::Normal {
            self.mode = Mode::Normal;
            let c = clamp_normal(host.buf(), host.cursor());
            host.set_cursor(c);
        }
        match cmd {
            "" => {}
            "w" | "w!" | "wa" | "up" | "update" => out.requests.push(VimRequest::Save),
            "q" | "qa" | "quit" | "clo" | "close" => out.requests.push(VimRequest::Close),
            "q!" | "qa!" | "quit!" => out.requests.push(VimRequest::ForceClose),
            "wq" | "wq!" | "x" | "x!" | "xa" | "wqa" | "exit" => out.requests.push(VimRequest::SaveClose),
            "$" => {
                let buf = host.buf();
                let t = first_non_blank(buf, buf.line_count() - 1);
                host.set_cursor(t);
            }
            _ => {
                if let Ok(n) = cmd.parse::<usize>() {
                    let buf = host.buf();
                    let line = n.saturating_sub(1).min(buf.line_count() - 1);
                    let t = first_non_blank(buf, line);
                    host.set_cursor(t);
                } else if !self.substitute(cmd, host) {
                    self.message = Some(format!("Not an editor command: {cmd}"));
                }
            }
        }
    }

    /// `:s/pat/rep/[gi]` and `:%s/...`. Returns false if `cmd` isn't one.
    fn substitute(&mut self, cmd: &str, host: &mut dyn VimHost) -> bool {
        let (all, rest) = if let Some(r) = cmd.strip_prefix("%s") {
            (true, r)
        } else if let Some(r) = cmd.strip_prefix('s') {
            (false, r)
        } else {
            return false;
        };
        let Some(delim) = rest.chars().next().filter(|c| !c.is_alphanumeric() && !c.is_whitespace()) else {
            return false;
        };
        let parts: Vec<&str> = rest[delim.len_utf8()..].splitn(3, delim).collect();
        let pat = parts.first().copied().unwrap_or("");
        let rep = parts.get(1).copied().unwrap_or("");
        let flags = parts.get(2).copied().unwrap_or("");
        let pat = if pat.is_empty() { self.last_search.as_ref().map(|s| s.0.clone()).unwrap_or_default() } else { pat.to_string() };
        if pat.is_empty() {
            self.message = Some("No previous pattern".into());
            return true;
        }
        let opts = find::FindOptions { case_sensitive: !flags.contains('i'), whole_word: false, regex: true };
        let re = match find::build_regex(&pat, opts) {
            Ok(r) => r,
            Err(e) => {
                self.message = Some(e);
                return true;
            }
        };
        let rep = vim_replacement(rep);
        let buf = host.buf();
        let lines = if all { 0..buf.line_count() } else { let l = buf.line_of(host.cursor()); l..l + 1 };
        let global = flags.contains('g');
        let text = buf.text();
        let mut matches = Vec::new();
        for l in lines {
            let r = buf.line_range(l);
            for m in re.find_iter(&text[r.clone()]) {
                if m.is_empty() {
                    continue;
                }
                matches.push(r.start + m.start()..r.start + m.end());
                if !global {
                    break;
                }
            }
        }
        if matches.is_empty() {
            self.message = Some(format!("Pattern not found: {pat}"));
            return true;
        }
        let edits: Vec<(Range<usize>, String)> = matches
            .iter()
            .map(|m| {
                let mut dst = String::new();
                if let Some(caps) = re.captures_at(text, m.start) {
                    caps.expand(&rep, &mut dst);
                }
                (m.clone(), dst)
            })
            .collect();
        let last_line = buf.line_of(matches[matches.len() - 1].start);
        self.open_group(host);
        for (r, s) in edits.into_iter().rev() {
            host.replace(r, &s);
        }
        self.close_group(host);
        let t = first_non_blank(host.buf(), last_line.min(host.buf().line_count() - 1));
        host.set_cursor(t);
        true
    }

    // ------------------------------------------------------------ normal / visual

    fn take_count(&mut self) -> Option<usize> {
        let a = self.count.take();
        let b = self.op.as_mut().and_then(|o| o.1.take());
        match (a, b) {
            (None, None) => None,
            (a, b) => Some((a.unwrap_or(1) * b.unwrap_or(1)).min(MAX_COUNT)),
        }
    }

    /// Finish a command: record it for `.` if it changed text.
    fn finish(&mut self, host: &mut dyn VimHost, changed: bool) {
        if self.mode == Mode::Insert {
            return;
        }
        if changed && !self.replaying && matches!(self.mode, Mode::Normal) {
            self.last_change = std::mem::take(&mut self.keys);
        }
        self.clear_pending();
        self.close_group(host);
        self.desired_col = None;
        if self.mode == Mode::Normal {
            let c = clamp_normal(host.buf(), host.cursor());
            host.set_cursor(c);
        }
    }

    fn cancel(&mut self, host: &mut dyn VimHost) {
        self.clear_pending();
        self.close_group(host);
    }

    fn command_key(&mut self, key: VimKey, host: &mut dyn VimHost, out: &mut KeyResult) {
        self.keys.push(key.clone());
        let ch = match &key {
            VimKey::Char(c) => Some(*c),
            _ => None,
        };
        match self.pending {
            Pending::None => {}
            Pending::Find(kind) => {
                self.pending = Pending::None;
                match ch {
                    Some(c) => {
                        self.last_find = Some((kind, c));
                        self.run_motion(Motion::Find(kind, c, false), host);
                    }
                    None => self.cancel(host),
                }
                return;
            }
            Pending::Replace => {
                self.pending = Pending::None;
                match ch {
                    Some(c) => self.replace_chars(c, host),
                    None => self.cancel(host),
                }
                return;
            }
            Pending::Object(inner) => {
                self.pending = Pending::None;
                match ch {
                    Some(c) => self.text_object(c, inner, host),
                    None => self.cancel(host),
                }
                return;
            }
            Pending::Z => {
                self.pending = Pending::None;
                match ch {
                    Some('Z') => out.requests.push(VimRequest::SaveClose),
                    Some('Q') => out.requests.push(VimRequest::ForceClose),
                    _ => {}
                }
                self.cancel(host);
                return;
            }
            Pending::G => {
                self.pending = Pending::None;
                match ch {
                    Some('g') => self.run_motion(Motion::FirstLine, host),
                    Some('u') => self.operator(Op::Lower, host),
                    Some('U') => self.operator(Op::Upper, host),
                    Some('~') => self.operator(Op::ToggleCase, host),
                    _ => self.cancel(host),
                }
                return;
            }
        }

        // Counts.
        if let Some(d) = ch.and_then(|c| c.to_digit(10)) {
            let slot = match &mut self.op {
                Some((_, c)) => c,
                None => &mut self.count,
            };
            if d != 0 || slot.is_some() {
                *slot = Some((slot.unwrap_or(0) * 10 + d as usize).min(MAX_COUNT));
                return;
            }
        }

        let visual = matches!(self.mode, Mode::Visual | Mode::VisualLine);
        let motion = match &key {
            VimKey::Char('h') | VimKey::Left | VimKey::Backspace => Some(Motion::Left),
            VimKey::Char('l') | VimKey::Right | VimKey::Char(' ') => Some(Motion::Right),
            VimKey::Char('j') | VimKey::Down | VimKey::Ctrl('n') | VimKey::Ctrl('j') => Some(Motion::Down),
            VimKey::Char('k') | VimKey::Up | VimKey::Ctrl('p') => Some(Motion::Up),
            VimKey::Char('0') | VimKey::Home => Some(Motion::LineStart),
            VimKey::Char('^') => Some(Motion::FirstNonBlank),
            VimKey::Char('$') | VimKey::End => Some(Motion::LineEnd),
            VimKey::Char('w') => Some(Motion::WordFwd(false)),
            VimKey::Char('W') => Some(Motion::WordFwd(true)),
            VimKey::Char('b') => Some(Motion::WordBack(false)),
            VimKey::Char('B') => Some(Motion::WordBack(true)),
            VimKey::Char('e') => Some(Motion::WordEnd(false)),
            VimKey::Char('E') => Some(Motion::WordEnd(true)),
            VimKey::Char('G') => Some(Motion::LastLine),
            VimKey::Char(';') => Some(Motion::RepeatFind(false)),
            VimKey::Char(',') => Some(Motion::RepeatFind(true)),
            VimKey::Char('%') => Some(Motion::MatchPair),
            VimKey::Char('}') => Some(Motion::ParaFwd),
            VimKey::Char('{') => Some(Motion::ParaBack),
            VimKey::Char('n') => Some(Motion::SearchNext(false)),
            VimKey::Char('N') => Some(Motion::SearchNext(true)),
            VimKey::Enter | VimKey::Char('+') => Some(Motion::NextLineStart),
            VimKey::Char('-') => Some(Motion::PrevLineStart),
            VimKey::Ctrl('d') => Some(Motion::HalfPageDown),
            VimKey::Ctrl('u') => Some(Motion::HalfPageUp),
            VimKey::Ctrl('f') | VimKey::PageDown => Some(Motion::PageDown),
            VimKey::Ctrl('b') | VimKey::PageUp => Some(Motion::PageUp),
            _ => None,
        };
        if let Some(m) = motion {
            self.run_motion(m, host);
            return;
        }

        match key {
            VimKey::Esc | VimKey::Ctrl('c') | VimKey::Ctrl('[') => {
                if visual {
                    self.leave_visual(host);
                }
                self.cancel(host);
            }
            VimKey::Char(c @ ('f' | 'F' | 't' | 'T')) => self.pending = Pending::Find(c),
            VimKey::Char('g') => self.pending = Pending::G,
            VimKey::Char('Z') if !visual && self.op.is_none() => self.pending = Pending::Z,
            VimKey::Char('r') if self.op.is_none() => self.pending = Pending::Replace,
            VimKey::Char(c @ ('i' | 'a')) if self.op.is_some() || visual => self.pending = Pending::Object(c == 'i'),
            VimKey::Char(':') => {
                self.keys.clear();
                self.cmdline = Some((':', String::new()));
            }
            VimKey::Char(c @ ('/' | '?')) => {
                self.cmdline = Some((c, String::new()));
            }
            VimKey::Char('*') => self.search_word(true, host),
            VimKey::Char('#') => self.search_word(false, host),
            VimKey::Char('d') => self.operator(Op::Delete, host),
            VimKey::Char('c') => self.operator(Op::Change, host),
            VimKey::Char('y') => self.operator(Op::Yank, host),
            VimKey::Char('>') => self.operator(Op::Indent, host),
            VimKey::Char('<') => self.operator(Op::Outdent, host),
            _ if self.op.is_some() => self.cancel(host),
            _ if visual => self.visual_command(key, host),
            _ => self.normal_command(key, host, out),
        }
    }

    fn operator(&mut self, op: Op, host: &mut dyn VimHost) {
        if matches!(self.mode, Mode::Visual | Mode::VisualLine) {
            let (range, linewise) = self.visual_range(host.buf());
            self.leave_visual_mode_only();
            let changed = self.apply_op(op, range, linewise, host);
            self.finish(host, changed);
            return;
        }
        match self.op {
            Some((cur, _)) if cur == op => {
                // dd, cc, yy, >>, <<, guu…: whole lines.
                let n = self.take_count().unwrap_or(1);
                let buf = host.buf();
                let line = buf.line_of(host.cursor());
                let last = (line + n - 1).min(buf.line_count() - 1);
                let range = buf.line_start(line)..buf.line_end(last);
                self.op = None;
                let changed = self.apply_op(op, range, true, host);
                self.finish(host, changed);
            }
            Some(_) => self.cancel(host),
            None => {
                let count = self.count.take();
                self.op = Some((op, None));
                self.count = count;
            }
        }
    }

    /// Selection of the visual mode as (range, linewise).
    fn visual_range(&self, buf: &Buffer) -> (Range<usize>, bool) {
        let (a, h) = (self.vanchor.min(buf.len()), self.vhead.min(buf.len()));
        if self.mode == Mode::VisualLine {
            let (l1, l2) = (buf.line_of(a.min(h)), buf.line_of(a.max(h)));
            (buf.line_start(l1)..buf.line_end(l2), true)
        } else {
            let lo = a.min(h);
            let hi = a.max(h);
            let end = if char_at(buf.text(), hi) == Some('\n') { hi } else { next_boundary(buf.text(), hi) };
            (lo..end.max(lo), false)
        }
    }

    fn update_visual(&self, host: &mut dyn VimHost) {
        let buf = host.buf();
        let text = buf.text();
        let (a, h) = (floor_boundary(text, self.vanchor), floor_boundary(text, self.vhead));
        let (anchor, head) = match self.mode {
            Mode::VisualLine => {
                let (la, lh) = (buf.line_of(a), buf.line_of(h));
                if lh >= la {
                    (buf.line_start(la), buf.line_end(lh))
                } else {
                    (buf.line_end(la), buf.line_start(lh))
                }
            }
            _ => {
                if h >= a {
                    (a, next_boundary(text, h))
                } else {
                    (next_boundary(text, a), h)
                }
            }
        };
        host.set_selection(anchor, head);
    }

    fn leave_visual_mode_only(&mut self) {
        self.mode = Mode::Normal;
    }

    fn leave_visual(&mut self, host: &mut dyn VimHost) {
        self.mode = Mode::Normal;
        let c = clamp_normal(host.buf(), self.vhead);
        host.set_cursor(c);
    }

    fn enter_visual(&mut self, mode: Mode, host: &mut dyn VimHost) {
        let c = host.cursor();
        self.mode = mode;
        self.vanchor = c;
        self.vhead = c;
        self.update_visual(host);
        self.clear_pending();
    }

    fn run_motion(&mut self, m: Motion, host: &mut dyn VimHost) {
        let count = self.take_count();
        let op = self.op.take().map(|o| o.0);
        let visual = matches!(self.mode, Mode::Visual | Mode::VisualLine);
        let from = if visual { self.vhead } else { host.cursor() };
        let Some((target, kind)) = self.motion_target(m, count, from, op, host) else {
            self.cancel(host);
            return;
        };
        if m.vertical() {
            if self.desired_col.is_none() {
                self.desired_col = Some(host.buf().pos_of(from).1);
            }
        } else {
            let buf = host.buf();
            let col = buf.pos_of(target).1;
            self.desired_col = Some(if m == Motion::LineEnd { usize::MAX } else { col });
        }
        if visual {
            self.vhead = target;
            self.update_visual(host);
            self.clear_pending();
            return;
        }
        match op {
            Some(op) => {
                let (range, linewise) = self.motion_range(from, target, kind, host.buf());
                let changed = self.apply_op(op, range, linewise, host);
                self.finish(host, changed);
            }
            None => {
                let t = clamp_normal(host.buf(), target);
                host.set_cursor(t);
                self.clear_pending();
            }
        }
    }

    /// Operator range for a motion from `a` to `b`.
    fn motion_range(&self, a: usize, b: usize, kind: Kind, buf: &Buffer) -> (Range<usize>, bool) {
        let text = buf.text();
        let (lo, hi) = (a.min(b), a.max(b));
        match kind {
            Kind::Linewise => {
                let (l1, l2) = (buf.line_of(lo), buf.line_of(hi));
                (buf.line_start(l1)..buf.line_end(l2), true)
            }
            Kind::Inclusive => {
                let end = if char_at(text, hi) == Some('\n') { hi } else { next_boundary(text, hi) };
                (lo..end, false)
            }
            Kind::Exclusive => {
                let (l1, l2) = (buf.line_of(lo), buf.line_of(hi));
                if l2 > l1 && hi == buf.line_start(l2) {
                    // Exclusive motion ending in column 0: end at the previous
                    // line's end; linewise if it started at/before the indent.
                    if lo <= first_non_blank(buf, l1) {
                        return (buf.line_start(l1)..buf.line_end(l2 - 1), true);
                    }
                    return (lo..buf.line_end(l2 - 1), false);
                }
                (lo..hi, false)
            }
        }
    }

    fn motion_target(
        &mut self,
        m: Motion,
        count: Option<usize>,
        from: usize,
        op: Option<Op>,
        host: &dyn VimHost,
    ) -> Option<(usize, Kind)> {
        let buf = host.buf();
        let text = buf.text();
        let n = count.unwrap_or(1).max(1);
        let line = buf.line_of(from);
        let (ls, le) = (buf.line_start(line), buf.line_end(line));
        let last_line = buf.line_count() - 1;
        let col = buf.pos_of(from).1;
        let vertical_to = |l: usize, this: &Self| -> usize {
            let want = this.desired_col.unwrap_or(col);
            let t = buf.offset_of(l, want);
            if op.is_some() {
                t
            } else {
                clamp_normal(buf, t)
            }
        };
        Some(match m {
            Motion::Left => {
                let mut p = from;
                for _ in 0..n {
                    if p <= ls {
                        break;
                    }
                    p = prev_boundary(text, p);
                }
                (p, Kind::Exclusive)
            }
            Motion::Right => {
                let limit = if op.is_some() || matches!(self.mode, Mode::Visual) {
                    le
                } else {
                    prev_boundary(text, le).max(ls)
                };
                let mut p = from;
                for _ in 0..n {
                    if p >= limit {
                        break;
                    }
                    p = next_boundary(text, p);
                }
                if matches!(self.mode, Mode::Visual) && op.is_none() {
                    p = p.min(prev_boundary(text, le).max(ls));
                }
                (p, Kind::Exclusive)
            }
            Motion::Down | Motion::NextLineStart => {
                if line + n > last_line && (line == last_line || op.is_some()) && line + 1 > last_line {
                    return None;
                }
                let l = (line + n).min(last_line);
                if m == Motion::NextLineStart {
                    (first_non_blank(buf, l), Kind::Linewise)
                } else {
                    (vertical_to(l, self), Kind::Linewise)
                }
            }
            Motion::Up | Motion::PrevLineStart => {
                if line == 0 {
                    return None;
                }
                let l = line.saturating_sub(n);
                if m == Motion::PrevLineStart {
                    (first_non_blank(buf, l), Kind::Linewise)
                } else {
                    (vertical_to(l, self), Kind::Linewise)
                }
            }
            Motion::HalfPageDown | Motion::HalfPageUp | Motion::PageDown | Motion::PageUp => {
                let page = host.page_lines().max(2);
                let step = match m {
                    Motion::HalfPageDown | Motion::HalfPageUp => page / 2,
                    _ => page.saturating_sub(2).max(1),
                } * n;
                let l = if matches!(m, Motion::HalfPageDown | Motion::PageDown) {
                    (line + step).min(last_line)
                } else {
                    line.saturating_sub(step)
                };
                (vertical_to(l, self), Kind::Linewise)
            }
            Motion::LineStart => (ls, Kind::Exclusive),
            Motion::FirstNonBlank => (first_non_blank(buf, line), Kind::Exclusive),
            Motion::LineEnd => {
                let l = (line + n - 1).min(last_line);
                let (s, e) = (buf.line_start(l), buf.line_end(l));
                let t = if e > s { prev_boundary(text, e) } else { e };
                (t, Kind::Inclusive)
            }
            Motion::WordFwd(big) => {
                if op == Some(Op::Change) && char_at(text, from).is_some_and(|c| !c.is_whitespace()) {
                    // `cw` behaves like `ce` (but stays on a one-char word).
                    let mut p = run_end(text, from, big);
                    for _ in 1..n {
                        p = word_end(text, p, big);
                    }
                    return Some((p, Kind::Inclusive));
                }
                let mut p = from;
                let mut step_start = from;
                for _ in 0..n {
                    step_start = p;
                    p = word_fwd(text, p, big);
                }
                if op.is_some() {
                    let sl = buf.line_of(step_start);
                    if buf.line_of(p) > sl && !(step_start == buf.line_end(sl) && step_start == buf.line_start(sl)) {
                        p = buf.line_end(sl).max(step_start);
                    }
                }
                (p, Kind::Exclusive)
            }
            Motion::WordBack(big) => {
                let mut p = from;
                for _ in 0..n {
                    p = word_back(text, p, big);
                }
                (p, Kind::Exclusive)
            }
            Motion::WordEnd(big) => {
                let mut p = from;
                for _ in 0..n {
                    p = word_end(text, p, big);
                }
                (p, Kind::Inclusive)
            }
            Motion::LastLine => {
                let l = count.map_or(last_line, |c| c.saturating_sub(1).min(last_line));
                (first_non_blank(buf, l), Kind::Linewise)
            }
            Motion::FirstLine => {
                let l = count.map_or(0, |c| c.saturating_sub(1).min(last_line));
                (first_non_blank(buf, l), Kind::Linewise)
            }
            Motion::Find(kind, c, repeat) => {
                let t = find_in_line(text, ls, le, from, kind, c, n, repeat)?;
                let k = if matches!(kind, 'f' | 't') { Kind::Inclusive } else { Kind::Exclusive };
                (t, k)
            }
            Motion::RepeatFind(reverse) => {
                let (kind, c) = self.last_find?;
                let kind = if reverse {
                    match kind {
                        'f' => 'F',
                        'F' => 'f',
                        't' => 'T',
                        _ => 't',
                    }
                } else {
                    kind
                };
                let t = find_in_line(text, ls, le, from, kind, c, n, true)?;
                let k = if matches!(kind, 'f' | 't') { Kind::Inclusive } else { Kind::Exclusive };
                (t, k)
            }
            Motion::MatchPair => {
                let mut p = from;
                while p < le && !matches!(char_at(text, p), Some('(' | ')' | '[' | ']' | '{' | '}')) {
                    p = next_boundary(text, p);
                }
                (match_pair(text, p)?, Kind::Inclusive)
            }
            Motion::ParaFwd => {
                let mut l = line;
                for _ in 0..n {
                    while l <= last_line && buf.line(l).is_empty() {
                        l += 1;
                    }
                    while l <= last_line && !buf.line(l).is_empty() {
                        l += 1;
                    }
                }
                if l > last_line {
                    (buf.line_end(last_line), Kind::Exclusive)
                } else {
                    (buf.line_start(l), Kind::Exclusive)
                }
            }
            Motion::ParaBack => {
                let mut l = line as isize;
                for _ in 0..n {
                    while l >= 0 && buf.line(l as usize).is_empty() {
                        l -= 1;
                    }
                    while l >= 0 && !buf.line(l as usize).is_empty() {
                        l -= 1;
                    }
                }
                if l < 0 {
                    (0, Kind::Exclusive)
                } else {
                    (buf.line_start(l as usize), Kind::Exclusive)
                }
            }
            Motion::SearchNext(reverse) => {
                let Some((pat, fwd)) = self.last_search.clone() else {
                    self.message = Some("No previous search".into());
                    return None;
                };
                let fwd = fwd != reverse;
                let mut p = from;
                for _ in 0..n {
                    match self.search(text, &pat, p, fwd) {
                        Some(t) => p = t,
                        None => return None,
                    }
                }
                (p, Kind::Exclusive)
            }
        })
    }

    fn search(&mut self, text: &str, pat: &str, from: usize, fwd: bool) -> Option<usize> {
        let smart_case = pat.chars().any(char::is_uppercase);
        let opts = find::FindOptions { case_sensitive: smart_case, whole_word: false, regex: true };
        let re = find::build_regex(pat, opts)
            .or_else(|_| find::build_regex(pat, find::FindOptions { regex: false, ..opts }))
            .ok()?;
        let starts: Vec<usize> = find::find_all(text, &re, false, usize::MAX).into_iter().map(|r| r.start).collect();
        let hit = if fwd {
            starts.iter().find(|s| **s > from).or(starts.first())
        } else {
            starts.iter().rev().find(|s| **s < from).or(starts.last())
        };
        if hit.is_none() {
            self.message = Some(format!("Pattern not found: {pat}"));
        }
        hit.copied()
    }

    fn search_word(&mut self, fwd: bool, host: &mut dyn VimHost) {
        let buf = host.buf();
        let text = buf.text();
        let c = host.cursor();
        let line_end = buf.line_end(buf.line_of(c));
        // Word under or after the cursor on this line.
        let mut p = c;
        while p < line_end && !char_at(text, p).is_some_and(is_word_char) {
            p = next_boundary(text, p);
        }
        let r = ops::word_range_at(text, p);
        if r.is_empty() || !text[r.clone()].chars().all(is_word_char) {
            self.cancel(host);
            return;
        }
        let pat = format!(r"\b{}\b", regex::escape(&text[r]));
        self.last_search = Some((pat, fwd));
        self.run_motion(Motion::SearchNext(false), host);
    }

    /// Apply an operator to a range. Returns whether text changed.
    fn apply_op(&mut self, op: Op, range: Range<usize>, linewise: bool, host: &mut dyn VimHost) -> bool {
        let buf = host.buf();
        let text = buf.text();
        let range = buf.clamp(range.start)..buf.clamp(range.end);
        let (l1, l2) = (buf.line_of(range.start), buf.line_of(range.end));
        let yanked = if linewise {
            format!("{}\n", &text[buf.line_start(l1)..buf.line_end(l2)])
        } else {
            text[range.clone()].to_string()
        };
        match op {
            Op::Yank => {
                self.register = Register { text: yanked, linewise };
                let c = host.cursor();
                let t = if linewise {
                    if buf.line_of(c) == l1 {
                        c
                    } else {
                        buf.line_start(l1)
                    }
                } else {
                    range.start
                };
                host.set_cursor(t);
                false
            }
            Op::Delete => {
                self.register = Register { text: yanked, linewise };
                self.open_group(host);
                if linewise {
                    let buf = host.buf();
                    let del = if l2 + 1 < buf.line_count() {
                        buf.line_start(l1)..buf.line_start(l2 + 1)
                    } else if l1 > 0 {
                        buf.line_end(l1 - 1)..buf.len()
                    } else {
                        0..buf.len()
                    };
                    host.replace(del, "");
                    let buf = host.buf();
                    let l = l1.min(buf.line_count() - 1);
                    let t = first_non_blank(buf, l);
                    host.set_cursor(t);
                } else {
                    host.replace(range.clone(), "");
                    host.set_cursor(range.start);
                }
                true
            }
            Op::Change => {
                self.register = Register { text: yanked, linewise };
                self.open_group(host);
                if linewise {
                    let buf = host.buf();
                    let indent = buf.indent_of(l1).to_string();
                    let r = buf.line_start(l1)..buf.line_end(l2);
                    let start = r.start;
                    host.replace(r, &indent);
                    self.enter_insert(host, start + indent.len());
                } else {
                    host.replace(range.clone(), "");
                    self.enter_insert(host, range.start);
                }
                true
            }
            Op::Indent | Op::Outdent => {
                let sel = super::buffer::Selection::new(buf.line_start(l1), buf.line_end(l2));
                let ind = host.indent();
                let plan = if op == Op::Indent { ops::indent(buf, sel, ind) } else { ops::outdent(buf, sel, ind) };
                let Some(plan) = plan else { return false };
                self.open_group(host);
                let mut edits = plan.edits;
                edits.sort_by_key(|e| std::cmp::Reverse(e.0.start));
                for (r, s) in edits {
                    host.replace(r, &s);
                }
                let t = first_non_blank(host.buf(), l1);
                host.set_cursor(t);
                true
            }
            Op::Lower | Op::Upper | Op::ToggleCase => {
                let src = &text[range.clone()];
                let new: String = match op {
                    Op::Lower => src.to_lowercase(),
                    Op::Upper => src.to_uppercase(),
                    _ => src
                        .chars()
                        .flat_map(|c| {
                            if c.is_uppercase() {
                                c.to_lowercase().collect::<Vec<_>>()
                            } else {
                                c.to_uppercase().collect::<Vec<_>>()
                            }
                        })
                        .collect(),
                };
                let changed = new != src;
                if changed {
                    self.open_group(host);
                    host.replace(range.clone(), &new);
                }
                host.set_cursor(range.start);
                changed
            }
        }
    }

    fn text_object(&mut self, c: char, inner: bool, host: &mut dyn VimHost) {
        let count = self.take_count().unwrap_or(1);
        let buf = host.buf();
        let text = buf.text();
        let visual = matches!(self.mode, Mode::Visual | Mode::VisualLine);
        let at = if visual { self.vhead } else { host.cursor() };
        let obj: Option<(Range<usize>, bool)> = match c {
            'w' | 'W' => Some((word_object(text, at, c == 'W', inner, count), false)),
            '"' | '\'' | '`' => quote_object(buf, at, c, inner).map(|r| (r, false)),
            '(' | ')' | 'b' => bracket_object(text, at, '(', ')', inner, count),
            '{' | '}' | 'B' => bracket_object(text, at, '{', '}', inner, count),
            '[' | ']' => bracket_object(text, at, '[', ']', inner, count),
            '<' | '>' => bracket_object(text, at, '<', '>', inner, count),
            'p' => Some((paragraph_object(buf, at, inner, count), true)),
            _ => None,
        };
        let Some((range, linewise)) = obj else {
            self.cancel(host);
            return;
        };
        if visual {
            if linewise {
                self.mode = Mode::VisualLine;
            }
            if !range.is_empty() {
                self.vanchor = range.start;
                self.vhead = if linewise { range.end } else { prev_boundary(text, range.end) };
            }
            self.update_visual(host);
            self.clear_pending();
            return;
        }
        let Some((op, _)) = self.op.take() else {
            self.cancel(host);
            return;
        };
        if range.is_empty() && op != Op::Change {
            self.cancel(host);
            return;
        }
        let changed = self.apply_op(op, range, linewise, host);
        self.finish(host, changed);
    }

    fn replace_chars(&mut self, c: char, host: &mut dyn VimHost) {
        let n = self.take_count().unwrap_or(1);
        if matches!(self.mode, Mode::Visual | Mode::VisualLine) {
            let (range, _) = self.visual_range(host.buf());
            let src = host.buf().text()[range.clone()].to_string();
            let new: String = src.chars().map(|ch| if ch == '\n' { '\n' } else { c }).collect();
            self.leave_visual_mode_only();
            self.open_group(host);
            host.replace(range.clone(), &new);
            host.set_cursor(range.start);
            self.finish(host, true);
            return;
        }
        let buf = host.buf();
        let text = buf.text();
        let from = host.cursor();
        let le = buf.line_end(buf.line_of(from));
        let mut end = from;
        for _ in 0..n {
            if end >= le {
                self.cancel(host);
                return;
            }
            end = next_boundary(text, end);
        }
        let rep: String = std::iter::repeat_n(c, n).collect();
        self.open_group(host);
        host.replace(from..end, &rep);
        let last = from + rep.len() - c.len_utf8();
        host.set_cursor(last);
        self.finish(host, true);
    }

    fn visual_command(&mut self, key: VimKey, host: &mut dyn VimHost) {
        let VimKey::Char(c) = key else {
            self.cancel(host);
            return;
        };
        match c {
            'v' | 'V' => {
                let want = if c == 'v' { Mode::Visual } else { Mode::VisualLine };
                if self.mode == want {
                    self.leave_visual(host);
                } else {
                    self.mode = want;
                    self.update_visual(host);
                }
                self.clear_pending();
            }
            'o' | 'O' => {
                std::mem::swap(&mut self.vanchor, &mut self.vhead);
                self.update_visual(host);
                self.clear_pending();
            }
            'x' | 'X' | 'D' => self.operator(Op::Delete, host),
            's' | 'S' | 'C' | 'R' => self.operator(Op::Change, host),
            'Y' => self.operator(Op::Yank, host),
            '~' => self.operator(Op::ToggleCase, host),
            'u' => self.operator(Op::Lower, host),
            'U' => self.operator(Op::Upper, host),
            'J' => {
                let buf = host.buf();
                let (l1, l2) = (buf.line_of(self.vanchor.min(self.vhead)), buf.line_of(self.vanchor.max(self.vhead)));
                self.leave_visual(host);
                host.set_cursor(host.buf().line_start(l1));
                let changed = self.join_lines(host, (l2 - l1).max(1));
                self.finish(host, changed);
            }
            'p' | 'P' => {
                let (range, linewise) = self.visual_range(host.buf());
                let reg = self.register.clone();
                self.leave_visual_mode_only();
                self.open_group(host);
                let mut ins = reg.text.clone();
                if reg.linewise && !linewise {
                    ins = format!("\n{}", ins.trim_end_matches('\n'));
                    ins.push('\n');
                } else if !reg.linewise && linewise {
                    // Replace whole lines by a charwise register: keep it a line.
                } else if reg.linewise && linewise {
                    ins = ins.trim_end_matches('\n').to_string();
                }
                host.replace(range.clone(), &ins);
                host.set_cursor(range.start);
                self.finish(host, true);
            }
            _ => self.cancel(host),
        }
    }

    fn join_lines(&mut self, host: &mut dyn VimHost, times: usize) -> bool {
        let mut changed = false;
        for _ in 0..times {
            let buf = host.buf();
            let line = buf.line_of(host.cursor());
            if line + 1 >= buf.line_count() {
                break;
            }
            let le = buf.line_end(line);
            let next_ls = buf.line_start(line + 1);
            let indent = buf.indent_of(line + 1).len();
            let next = &buf.line(line + 1)[indent..];
            let cur = buf.line(line);
            let sep = if next.is_empty() || next.starts_with(')') || cur.is_empty() || cur.ends_with([' ', '\t']) {
                ""
            } else {
                " "
            };
            self.open_group(host);
            host.replace(le..next_ls + indent, sep);
            host.set_cursor(le);
            changed = true;
        }
        changed
    }

    fn paste(&mut self, before: bool, host: &mut dyn VimHost) -> bool {
        let n = self.take_count().unwrap_or(1);
        let reg = self.register.clone();
        if reg.text.is_empty() {
            return false;
        }
        let buf = host.buf();
        let c = host.cursor();
        let line = buf.line_of(c);
        let line_start = buf.line_start(line);
        let line_end = buf.line_end(line);
        let char_at_ins = if before || line_start == line_end { c } else { next_boundary(buf.text(), c).min(line_end) };
        self.open_group(host);
        if reg.linewise {
            let block = reg.text.repeat(n);
            if before {
                host.replace(line_start..line_start, &block);
                let t = first_non_blank(host.buf(), line);
                host.set_cursor(t);
            } else {
                let ins = format!("\n{}", block.strip_suffix('\n').unwrap_or(&block));
                host.replace(line_end..line_end, &ins);
                let t = first_non_blank(host.buf(), line + 1);
                host.set_cursor(t);
            }
        } else {
            let at = char_at_ins;
            let block = reg.text.repeat(n);
            host.replace(at..at, &block);
            let end = at + block.len();
            let t = prev_boundary(host.buf().text(), end).max(at);
            host.set_cursor(t);
        }
        true
    }

    fn repeat_last(&mut self, host: &mut dyn VimHost) {
        let count = self.count.take();
        self.keys.clear();
        if self.last_change.is_empty() {
            return;
        }
        let mut keys = self.last_change.clone();
        if let Some(n) = count {
            let digits = keys.iter().take_while(|k| matches!(k, VimKey::Char(c) if c.is_ascii_digit())).count();
            keys.drain(..digits);
            for d in n.to_string().chars().rev() {
                keys.insert(0, VimKey::Char(d));
            }
        }
        self.replaying = true;
        host.begin_group();
        for k in keys {
            self.handle_key(k, host);
        }
        if self.mode == Mode::Insert {
            self.handle_key(VimKey::Esc, host);
        }
        host.end_group();
        self.replaying = false;
        self.keys.clear();
    }

    fn normal_command(&mut self, key: VimKey, host: &mut dyn VimHost, _out: &mut KeyResult) {
        let buf = host.buf();
        let text = buf.text();
        let c = host.cursor();
        let line = buf.line_of(c);
        let (ls, le) = (buf.line_start(line), buf.line_end(line));
        match key {
            VimKey::Char('i') | VimKey::Ctrl('i') => self.enter_insert(host, c),
            VimKey::Char('a') => {
                let at = if c < le { next_boundary(text, c) } else { c };
                self.enter_insert(host, at);
            }
            VimKey::Char('I') => {
                let at = first_non_blank(buf, line);
                self.enter_insert(host, at);
            }
            VimKey::Char('A') => self.enter_insert(host, le),
            VimKey::Char('o') => {
                let ind = buf.indent_of(line).to_string();
                self.open_group(host);
                host.replace(le..le, &format!("\n{ind}"));
                self.enter_insert(host, le + 1 + ind.len());
            }
            VimKey::Char('O') => {
                let ind = buf.indent_of(line).to_string();
                self.open_group(host);
                host.replace(ls..ls, &format!("{ind}\n"));
                self.enter_insert(host, ls + ind.len());
            }
            VimKey::Char('v') => self.enter_visual(Mode::Visual, host),
            VimKey::Char('V') => self.enter_visual(Mode::VisualLine, host),
            VimKey::Char('x') | VimKey::Delete => {
                let n = self.take_count().unwrap_or(1);
                if c >= le {
                    self.cancel(host);
                    return;
                }
                let mut end = c;
                for _ in 0..n {
                    if end >= le {
                        break;
                    }
                    end = next_boundary(text, end);
                }
                let changed = self.apply_op(Op::Delete, c..end, false, host);
                self.finish(host, changed);
            }
            VimKey::Char('X') => {
                let n = self.take_count().unwrap_or(1);
                let mut start = c;
                for _ in 0..n {
                    if start <= ls {
                        break;
                    }
                    start = prev_boundary(text, start);
                }
                if start == c {
                    self.cancel(host);
                    return;
                }
                let changed = self.apply_op(Op::Delete, start..c, false, host);
                self.finish(host, changed);
            }
            VimKey::Char('s') => {
                let n = self.take_count().unwrap_or(1);
                let mut end = c;
                for _ in 0..n {
                    if end >= le {
                        break;
                    }
                    end = next_boundary(text, end);
                }
                self.apply_op(Op::Change, c..end, false, host);
            }
            VimKey::Char('S') => {
                let n = self.take_count().unwrap_or(1);
                let last = (line + n - 1).min(buf.line_count() - 1);
                let r = ls..buf.line_end(last);
                self.apply_op(Op::Change, r, true, host);
            }
            VimKey::Char('D') | VimKey::Char('C') | VimKey::Char('Y') => {
                let n = self.take_count().unwrap_or(1);
                let last = (line + n - 1).min(buf.line_count() - 1);
                match key {
                    VimKey::Char('Y') => {
                        let r = ls..buf.line_end(last);
                        self.apply_op(Op::Yank, r, true, host);
                        self.finish(host, false);
                    }
                    VimKey::Char('D') => {
                        let r = c..buf.line_end(last);
                        if r.is_empty() {
                            self.cancel(host);
                            return;
                        }
                        let changed = self.apply_op(Op::Delete, r, false, host);
                        self.finish(host, changed);
                    }
                    _ => {
                        let r = c..buf.line_end(last);
                        self.apply_op(Op::Change, r, false, host);
                    }
                }
            }
            VimKey::Char('J') => {
                let n = self.take_count().unwrap_or(2).max(2);
                let changed = self.join_lines(host, n - 1);
                self.finish(host, changed);
            }
            VimKey::Char('p') | VimKey::Char('P') => {
                let changed = self.paste(key == VimKey::Char('P'), host);
                self.finish(host, changed);
            }
            VimKey::Char('~') => {
                let n = self.take_count().unwrap_or(1);
                if c >= le {
                    self.cancel(host);
                    return;
                }
                let mut end = c;
                for _ in 0..n {
                    if end >= le {
                        break;
                    }
                    end = next_boundary(text, end);
                }
                let changed = self.apply_op(Op::ToggleCase, c..end, false, host);
                host.set_cursor(end);
                self.finish(host, changed);
            }
            VimKey::Char('u') => {
                let n = self.take_count().unwrap_or(1);
                self.close_group(host);
                for _ in 0..n {
                    if !host.undo() {
                        self.message = Some("Already at oldest change".into());
                        break;
                    }
                }
                self.finish(host, false);
            }
            VimKey::Ctrl('r') => {
                let n = self.take_count().unwrap_or(1);
                self.close_group(host);
                for _ in 0..n {
                    if !host.redo() {
                        self.message = Some("Already at newest change".into());
                        break;
                    }
                }
                self.finish(host, false);
            }
            VimKey::Char('.') => {
                self.repeat_last(host);
                self.clear_pending();
            }
            _ => self.cancel(host),
        }
    }
}

/// Convert a vim `:s` replacement (`&`, `\1`, `\n`) to `regex` expansion syntax.
fn vim_replacement(rep: &str) -> String {
    let mut out = String::with_capacity(rep.len() + 8);
    let mut it = rep.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => match it.next() {
                Some(d @ '0'..='9') => {
                    out.push_str("${");
                    out.push(d);
                    out.push('}');
                }
                Some('n' | 'r') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('$') => out.push_str("$$"),
                Some(o) => out.push(o),
                None => out.push('\\'),
            },
            '&' => out.push_str("${0}"),
            '$' => out.push_str("$$"),
            o => out.push(o),
        }
    }
    out
}

/// f/F/t/T on the current line. `repeat` (`;`) skips an adjacent target for t/T.
#[allow(clippy::too_many_arguments)]
fn find_in_line(text: &str, ls: usize, le: usize, from: usize, kind: char, c: char, n: usize, repeat: bool) -> Option<usize> {
    let mut p = from;
    for i in 0..n {
        let skip_adjacent = repeat && i == 0;
        match kind {
            'f' | 't' => {
                let mut start = next_boundary(text, p);
                if kind == 't' && skip_adjacent && char_at(text, start) == Some(c) {
                    start = next_boundary(text, start);
                }
                let off = text.get(start..le)?.find(c)?;
                p = start + off;
            }
            _ => {
                let mut end = p;
                if kind == 'T' && skip_adjacent && end > ls && char_at(text, prev_boundary(text, end)) == Some(c) {
                    end = prev_boundary(text, end);
                }
                let off = text.get(ls..end)?.rfind(c)?;
                p = ls + off;
            }
        }
    }
    Some(match kind {
        't' => prev_boundary(text, p).max(from),
        'T' => next_boundary(text, p).min(from),
        _ => p,
    })
}

fn word_object(text: &str, at: usize, big: bool, inner: bool, count: usize) -> Range<usize> {
    let at = floor_boundary(text, at);
    let Some(c) = char_at(text, at).filter(|c| *c != '\n') else { return at..at };
    let run = |p: usize| -> Range<usize> {
        let Some(c) = char_at(text, p).filter(|c| *c != '\n') else { return p..p };
        let k = cls(c, big);
        let mut s = p;
        while s > 0 {
            let q = prev_boundary(text, s);
            match char_at(text, q) {
                Some(ch) if ch != '\n' && cls(ch, big) == k => s = q,
                _ => break,
            }
        }
        let e = next_boundary(text, run_end(text, p, big));
        s..e
    };
    let mut r = run(at);
    let start_ws = c.is_whitespace();
    for i in 0..count {
        if i > 0 {
            let next = run(r.end);
            if next.is_empty() {
                break;
            }
            r.end = next.end;
        }
        if !inner {
            // `aw`: add trailing whitespace (or the following word when
            // starting on whitespace).
            let next = run(r.end);
            let next_is_ws = char_at(text, r.end).is_some_and(|c| c.is_whitespace() && c != '\n');
            if start_ws || next_is_ws {
                if !next.is_empty() {
                    r.end = next.end;
                }
            } else if i == 0 {
                // No trailing whitespace: include leading whitespace instead.
                let mut s = r.start;
                while s > 0 {
                    let q = prev_boundary(text, s);
                    match char_at(text, q) {
                        Some(ch) if ch.is_whitespace() && ch != '\n' => s = q,
                        _ => break,
                    }
                }
                r.start = s;
            }
        }
    }
    r
}

fn quote_object(buf: &Buffer, at: usize, q: char, inner: bool) -> Option<Range<usize>> {
    let line = buf.line_of(at);
    let ls = buf.line_start(line);
    let s = buf.line(line);
    let mut quotes = Vec::new();
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
        } else if c == q {
            quotes.push(ls + i);
        }
    }
    let pair = quotes
        .chunks(2)
        .filter(|p| p.len() == 2)
        .map(|p| (p[0], p[1]))
        .find(|(a, b)| *a <= at && at <= *b)
        .or_else(|| quotes.chunks(2).filter(|p| p.len() == 2).map(|p| (p[0], p[1])).find(|(a, _)| *a > at))?;
    let (a, b) = pair;
    if inner {
        return Some(a + q.len_utf8()..b);
    }
    let mut end = b + q.len_utf8();
    let text = buf.text();
    let le = buf.line_end(line);
    let mut e2 = end;
    while e2 < le && char_at(text, e2).is_some_and(|c| c == ' ' || c == '\t') {
        e2 += 1;
    }
    let mut start = a;
    if e2 > end {
        end = e2;
    } else {
        while start > ls && char_at(text, start - 1).is_some_and(|c| c == ' ' || c == '\t') {
            start -= 1;
        }
    }
    Some(start..end)
}

/// `i(`/`a(` etc. Returns (range, linewise): the inner part of a block whose
/// brackets sit on their own lines is linewise, like in vim.
fn bracket_object(text: &str, at: usize, open: char, close: char, inner: bool, count: usize) -> Option<(Range<usize>, bool)> {
    let (o, c) = enclosing_pair(text, at, open, close, count)?;
    if !inner {
        return Some((o..c + close.len_utf8(), false));
    }
    let s = o + open.len_utf8();
    if text[s..c].starts_with('\n') {
        let line_start = text[..c].rfind('\n').map_or(0, |i| i + 1);
        if text[line_start..c].trim().is_empty() && line_start > s + 1 {
            return Some((s + 1..line_start - 1, true));
        }
    }
    Some((s..c, false))
}

fn paragraph_object(buf: &Buffer, at: usize, inner: bool, count: usize) -> Range<usize> {
    let line = buf.line_of(at);
    let n = buf.line_count();
    let blank = is_blank_line(buf, line);
    let mut start = line;
    while start > 0 && is_blank_line(buf, start - 1) == blank {
        start -= 1;
    }
    let mut end = line;
    let mut kind = blank;
    let mut parts = 0;
    loop {
        while end + 1 < n && is_blank_line(buf, end + 1) == kind {
            end += 1;
        }
        parts += 1;
        let want = if inner { count } else { count * 2 };
        if parts >= want || end + 1 >= n {
            break;
        }
        end += 1;
        kind = !kind;
    }
    buf.line_start(start)..buf.line_end(end)
}

#[cfg(test)]
mod tests {
    use super::super::buffer::{Document, EditKind, Selection};
    use super::*;

    /// Test host over a `Document`.
    struct H {
        doc: Document,
    }

    impl VimHost for H {
        fn buf(&self) -> &Buffer {
            self.doc.buf()
        }
        fn cursor(&self) -> usize {
            self.doc.sel.head
        }
        fn set_cursor(&mut self, at: usize) {
            self.doc.set_caret(at);
        }
        fn set_selection(&mut self, anchor: usize, head: usize) {
            self.doc.set_selection(Selection::new(anchor, head));
        }
        fn replace(&mut self, range: Range<usize>, text: &str) {
            self.doc.replace(range, text, EditKind::Other, 0.0);
        }
        fn undo(&mut self) -> bool {
            self.doc.undo()
        }
        fn redo(&mut self) -> bool {
            self.doc.redo()
        }
        fn begin_group(&mut self) {
            self.doc.begin_group();
        }
        fn end_group(&mut self) {
            self.doc.end_group();
        }
        fn indent(&self) -> Indent {
            Indent { use_tabs: false, width: 4 }
        }
    }

    /// Run keys; `|` in `text` marks the cursor. Insert-mode keys are applied
    /// like the editor would (plain insertion).
    fn run(text: &str, keys: &str) -> (String, usize, Vim, Vec<VimRequest>) {
        let cur = text.find('|').expect("cursor marker");
        let mut h = H { doc: Document::new(text.replacen('|', "", 1)) };
        h.doc.set_caret(cur);
        let mut vim = Vim::new();
        let mut reqs = Vec::new();
        feed(&mut vim, &mut h, keys, &mut reqs);
        (h.doc.text().to_string(), h.doc.sel.head, vim, reqs)
    }

    fn parse_keys(keys: &str) -> Vec<VimKey> {
        let mut out = Vec::new();
        let mut it = keys.chars().peekable();
        while let Some(c) = it.next() {
            if c == '<' {
                let mut name = String::new();
                for d in it.by_ref() {
                    if d == '>' {
                        break;
                    }
                    name.push(d);
                }
                out.push(match name.as_str() {
                    "esc" => VimKey::Esc,
                    "cr" => VimKey::Enter,
                    "bs" => VimKey::Backspace,
                    "lt" => VimKey::Char('<'),
                    n if n.starts_with("c-") => VimKey::Ctrl(n.chars().nth(2).unwrap_or('x')),
                    other => panic!("unknown key <{other}>"),
                });
            } else {
                out.push(VimKey::Char(c));
            }
        }
        out
    }

    fn feed(vim: &mut Vim, h: &mut H, keys: &str, reqs: &mut Vec<VimRequest>) {
        for k in parse_keys(keys) {
            let k2 = k.clone();
            let r = vim.handle_key(k, h);
            reqs.extend(r.requests);
            if !r.handled {
                // What the editor does in insert mode.
                let c = h.doc.sel.head;
                match k2 {
                    VimKey::Char(ch) => h.doc.replace(c..c, &ch.to_string(), EditKind::Typing, 0.0),
                    VimKey::Enter => h.doc.replace(c..c, "\n", EditKind::Typing, 0.0),
                    VimKey::Backspace => {
                        let p = prev_boundary(h.doc.text(), c);
                        h.doc.replace(p..c, "", EditKind::Deleting, 0.0);
                    }
                    _ => {}
                }
            }
        }
    }

    /// Text with `|` at the cursor.
    fn show(text: &str, cur: usize) -> String {
        let mut s = text.to_string();
        s.insert(cur, '|');
        s
    }

    fn check(text: &str, keys: &str, want: &str) {
        let (t, c, _, _) = run(text, keys);
        assert_eq!(show(&t, c), want, "keys {keys:?} on {text:?}");
    }

    #[test]
    fn basic_motions() {
        check("|hello world", "w", "hello |world");
        check("|hello world", "e", "hell|o world");
        check("hello |world", "b", "|hello world");
        check("|hello world", "$", "hello worl|d");
        check("   |abc", "0", "|   abc");
        check("|   abc", "^", "   |abc");
        check("|abc", "l", "a|bc");
        check("ab|c", "l", "ab|c");
        check("a|bc", "h", "|abc");
        check("|a.b c", "w", "a|.b c");
        check("|a.b c", "W", "a.b |c");
        check("a.b |c", "B", "|a.b c");
        check("|a.b c", "E", "a.|b c");
        check("|one two three", "2w", "one two |three");
        check("|foo\n\nbar", "w", "foo\n|\nbar");
        check("foo\n\n|bar", "b", "foo\n|\nbar");
    }

    #[test]
    fn vertical_motions_keep_column() {
        check("ab|cd\nx\nabcd", "jj", "abcd\nx\nab|cd");
        check("abcd\nx\nab|cd", "kk", "ab|cd\nx\nabcd");
        check("ab|cd\nxy", "$j", "abcd\nx|y");
        check("|a\nb\nc\nd", "G", "a\nb\nc\n|d");
        check("a\nb\nc\n|d", "gg", "|a\nb\nc\nd");
        check("|a\nb\nc\nd", "3G", "a\nb\n|c\nd");
        check("|a\nb\nc\nd", "2gg", "a\n|b\nc\nd");
        check("|a\n  b", "<cr>", "a\n  |b");
        check("a\n|b", "-", "|a\nb");
        // j on the last line does nothing.
        check("a\n|b", "j", "a\n|b");
    }

    #[test]
    fn find_char_motions() {
        check("|a,b,c,d", "f,", "a|,b,c,d");
        check("|a,b,c,d", "2f,", "a,b|,c,d");
        check("|a,b,c,d", "f,;", "a,b|,c,d");
        check("|a,b,c,d", "f,;,", "a|,b,c,d");
        check("|a,b,c,d", "t,", "|a,b,c,d");
        check("|xa,b,c", "t,", "x|a,b,c");
        check("|xa,b,c", "t,;", "xa,|b,c");
        check("a,b,|c", "F,", "a,b|,c");
        check("a,b,|c", "T,", "a,b,|c");
        check("a,b,c|d", "T,", "a,b,|cd");
        check("|abc", "fz", "|abc");
        check("|fn(a, (b))", "%", "fn(a, (b)|)");
        check("fn(a, (b)|)", "%", "fn|(a, (b))");
    }

    #[test]
    fn paragraph_motions() {
        check("|a\nb\n\nc\n\nd", "}", "a\nb\n|\nc\n\nd");
        check("|a\nb\n\nc\n\nd", "2}", "a\nb\n\nc\n|\nd");
        check("a\nb\n\n|c", "{", "a\nb\n|\nc");
        check("a\n|b", "{", "|a\nb");
        check("|a\nb", "}", "a\n|b");
    }

    #[test]
    fn delete_operators() {
        check("|hello world", "dw", "|world");
        check("|hello world", "de", "| world");
        check("hello |world", "db", "|world");
        check("|a b c d", "2dw", "|c d");
        check("|a b c d", "d2w", "|c d");
        check("ab|cdef", "d$", "a|b");
        check("ab|cdef", "D", "a|b");
        check("ab|cdef", "d0", "|cdef");
        check("|a,b,c", "dt,", "|,b,c");
        check("|a,b,c", "df,", "|b,c");
        check("|foo\nbar", "dw", "|\nbar");
        check("fo|o\n  bar", "dw", "f|o\n  bar");
        check("x(a|b)y", "d%", "x|)y");
        check("x|(ab)y", "d%", "x|y");
    }

    #[test]
    fn linewise_operators() {
        check("a\n|b\nc", "dd", "a\n|c");
        check("a\nb\n|c", "dd", "a\n|b");
        check("|a", "dd", "|");
        check("|a\nb\nc\nd", "2dd", "|c\nd");
        check("|a\nb\nc\nd", "dj", "|c\nd");
        check("a\nb\n|c", "dk", "|a");
        check("|a\nb\nc", "dG", "|");
        check("a\n  |b\nc", "cc", "a\n  |\nc");
        check("a\n|b\nc", "yyp", "a\nb\n|b\nc");
        check("a\n|b\nc", "yyP", "a\n|b\nb\nc");
        check("|a\nb", "ddp", "b\n|a");
        check("|x\n  y", ">>", "    |x\n  y");
        check("    |x", "<lt><lt>", "|x");
        check("|a\nb\nc", "2>>", "    |a\n    b\nc");
        check("|a\nb\n\nc", "d}", "|\nc");
    }

    #[test]
    fn change_and_insert() {
        check("|hello world", "cwbye<esc>", "by|e world");
        check("hello |world", "cwthere<esc>", "hello ther|e");
        check("|a b", "cwxy<esc>", "x|y b");
        check("ab|c", "ix<esc>", "ab|xc");
        check("ab|c", "ax<esc>", "abc|x");
        check("  a|bc", "Ix<esc>", "  |xabc");
        check("a|bc", "Ax<esc>", "abc|x");
        check("  |a\nb", "ox<esc>", "  a\n  |x\nb");
        check("a\n  |b", "Ox<esc>", "a\n  |x\n  b");
        check("ab|cd", "Cx<esc>", "ab|x");
        check("ab|cd", "sx<esc>", "ab|xd");
        check("ab|cd", "Sx<esc>", "|x");
        check("ab|c", "i<esc>", "a|bc");
        check("|abc", "i<esc>", "|abc");
    }

    #[test]
    fn small_commands() {
        check("a|bcd", "x", "a|cd");
        check("a|bcd", "2x", "a|d");
        check("ab|c", "x", "a|b");
        check("abc|d", "X", "ab|d");
        check("|abc", "X", "|abc");
        check("a|bc", "rx", "a|xc");
        check("a|bc", "2rx", "ax|x");
        check("a|bc", "5rx", "a|bc");
        check("|aBc", "~~~", "Ab|C");
        check("|a\n  b\nc", "J", "a| b\nc");
        check("|a\nb\nc", "3J", "a b| c");
        check("|a\n)", "J", "a|)");
        check("|abc", "yl$p", "abc|a");
        check("|abc", "ylP", "|aabc");
        check("|ab", "x3p", "baa|a");
    }

    #[test]
    fn text_objects() {
        check("foo b|ar baz", "diw", "foo | baz");
        check("foo b|ar baz", "daw", "foo |baz");
        check("foo b|ar", "daw", "fo|o");
        check("foo b|ar baz", "ciwX<esc>", "foo |X baz");
        check("x = \"he|llo\";", "di\"", "x = \"|\";");
        check("x = \"he|llo\";", "da\"", "x =|;");
        check("x = \"he|llo\" y", "da\"", "x = |y");
        check("|x = 'a'", "ci'b<esc>", "x = '|b'");
        check("f(a, (b|, c))", "di(", "f(a, (|))");
        check("f(a, (b|, c))", "da(", "f(a, |)");
        check("f(a, (b|, c))", "d2i(", "f(|)");
        check("f(a|)", "dib", "f(|)");
        check("|f(a)", "di(", "|f(a)");
        check("{\n    |x;\n}", "di{", "{\n|}");
        check("{\n    |x;\n}", "ci{y<esc>", "{\n    |y\n}");
        check("{\n}|", "di{", "{\n}|");
        check("a[1|2]", "ci]9<esc>", "a[|9]");
        check("a\n|b\nc\n\nd", "dip", "|\nd");
        check("a\n|b\n\nd", "dap", "|d");
        check("a\n|b\n\nd", "yipP", "|a\nb\na\nb\n\nd");
    }

    #[test]
    fn visual_mode() {
        check("|hello world", "vlld", "|lo world");
        check("|hello world", "vey", "|hello world");
        check("|hello world", "veyP", "hell|ohello world");
        check("a\n|b\nc", "Vd", "a\n|c");
        check("|a\nb\nc", "Vjd", "|c");
        check("|abc", "vlc", "|c");
        check("|abc", "vlcX<esc>", "|Xc");
        check("|abc", "v$~", "|ABC");
        check("|ABC", "vlu", "|abC");
        check("|abc", "vlU", "|ABc");
        check("|a\nb", "VJ", "a| b");
        check("x |foo y", "viwd", "x | y");
        check("|ab", "vo<esc>", "|ab");
        check("|a\n b", "Vj>", "    |a\n     b");
        check("ab|c", "vhhd", "|");
        let (_, _, vim, _) = run("|abc", "v");
        assert_eq!(vim.mode(), Mode::Visual);
        let (_, _, vim, _) = run("|abc", "vv");
        assert_eq!(vim.mode(), Mode::Normal);
        let (_, _, vim, _) = run("|abc", "vV");
        assert_eq!(vim.mode(), Mode::VisualLine);
        let (_, _, vim, _) = run("|abc", "v<esc>");
        assert_eq!(vim.mode(), Mode::Normal);
    }

    #[test]
    fn visual_paste_replaces() {
        check("|foo bar", "yiwwviwp", "foo |foo");
        check("|a\nb", "yyjVp", "a\n|a");
    }

    #[test]
    fn undo_redo_and_dot() {
        check("|a b c", "dwu", "|a b c");
        check("|a b c", "dwu<c-r>", "|b c");
        check("|a b c d", "dw..", "|d");
        check("|a b c d e", "dw2.", "|d e");
        check("|x\nx\nx", "ciwy<esc>j0.", "y\n|y\nx");
        check("|a\nb", "Ax;<esc>j.", "ax;\nbx|;");
        check("|abc", "x.", "|c");
        // A whole insert session undoes as one step.
        check("|", "ione two<esc>u", "|");
        check("|a b", "cwx<esc>wcwy<esc>uu", "|a b");
        // Motions are not repeatable changes.
        check("|a b c", "dwl.", "b|c");
    }

    #[test]
    fn search() {
        check("|foo bar foo baz", "/foo<cr>", "foo bar |foo baz");
        check("|foo bar foo baz", "/foo<cr>n", "|foo bar foo baz");
        check("foo bar |foo baz", "?bar<cr>", "foo |bar foo baz");
        check("|foo bar foo baz", "/foo<cr>N", "|foo bar foo baz");
        check("|foo x foo", "*", "foo x |foo");
        check("foo x |foo", "#", "|foo x foo");
        check("|a b c", "d/c<cr>", "|c");
        check("|abc", "/zzz<cr>", "|abc");
        check("|aXb", "/x<cr>", "a|Xb");
        check("|ax aX", "/X<cr>", "ax a|X");
        let (_, _, vim, _) = run("|abc", "/zz<cr>");
        assert!(vim.message.as_deref().unwrap_or("").contains("not found"));
        // Cancel a search with Esc.
        let (_, _, vim, _) = run("|abc", "/zz<esc>");
        assert!(vim.cmdline().is_none());
    }

    #[test]
    fn ex_commands() {
        let (_, _, _, r) = run("|a", ":w<cr>");
        assert_eq!(r, vec![VimRequest::Save]);
        let (_, _, _, r) = run("|a", ":q<cr>");
        assert_eq!(r, vec![VimRequest::Close]);
        let (_, _, _, r) = run("|a", ":wq<cr>");
        assert_eq!(r, vec![VimRequest::SaveClose]);
        let (_, _, _, r) = run("|a", ":x<cr>");
        assert_eq!(r, vec![VimRequest::SaveClose]);
        let (_, _, _, r) = run("|a", ":q!<cr>");
        assert_eq!(r, vec![VimRequest::ForceClose]);
        let (_, _, _, r) = run("|a", "ZZ");
        assert_eq!(r, vec![VimRequest::SaveClose]);
        check("|a\nb\n  c", ":3<cr>", "a\nb\n  |c");
        check("a\nb\n|c", ":1<cr>", "|a\nb\nc");
        check("|a\nb", ":99<cr>", "a\n|b");
        check("|a\nb", ":$<cr>", "a\n|b");
        let (_, _, vim, r) = run("|a", ":bogus<cr>");
        assert!(r.is_empty());
        assert!(vim.message.is_some());
        let (_, _, vim, _) = run("|a", ":w<bs><bs>");
        assert!(vim.cmdline().is_none());
        let (_, _, vim, _) = run("|a", ":wq");
        assert_eq!(vim.cmdline().as_deref(), Some(":wq"));
    }

    #[test]
    fn substitute() {
        check("|a a\na a", ":s/a/b/<cr>", "|b a\na a");
        check("|a a\na a", ":s/a/b/g<cr>", "|b b\na a");
        check("|a a\na a", ":%s/a/b/g<cr>", "b b\n|b b");
        check("|foo1 foo2", ":s/foo(\\d)/\\1x$/g<cr>", "|1x$ 2x$");
        check("|ab", ":s/b/[&]/<cr>", "|a[b]");
        check("|A a", ":s/a/x/gi<cr>", "|x x");
    }

    #[test]
    fn counts_multiply_and_cap() {
        check("|a b c d e f g", "2d3w", "|g");
        let (_, _, vim, _) = run("|a", "99999999999x");
        assert_eq!(vim.mode(), Mode::Normal);
    }

    #[test]
    fn unicode_safety() {
        check("|héllo wörld", "w", "héllo |wörld");
        check("|héllo wörld", "e", "héll|o wörld");
        check("hé|llo", "x", "hé|lo");
        check("h|é", "x", "|h");
        check("|日本語 テスト", "dw", "|テスト");
        check("|😀a", "l", "😀|a");
        check("😀|a", "h", "|😀a");
        check("a|😀", "rx", "a|x");
        check("|ÄBC", "vl~", "|äbC");
        check("x \"é|ü\"", "di\"", "x \"|\"");
    }

    #[test]
    fn esc_always_returns_to_normal() {
        for keys in ["i<esc>", "v<esc>", "V<esc>", "d<esc>", "f<esc>", "g<esc>", "2<esc>", "r<esc>", "di<esc>"] {
            let (_, _, vim, _) = run("|abc", keys);
            assert_eq!(vim.mode(), Mode::Normal, "{keys}");
            assert!(vim.pending_keys().is_empty(), "{keys}");
        }
    }

    #[test]
    fn normal_cursor_never_on_newline() {
        check("ab|c\nd", "l", "ab|c\nd");
        check("abc|\nd", "", "abc|\nd");
        check("|abc\nd", "A<esc>", "ab|c\nd");
        check("|\nd", "x", "|\nd");
    }

    #[test]
    fn sync_selection_enters_visual() {
        let mut h = H { doc: Document::new("hello".into()) };
        let mut vim = Vim::new();
        vim.sync_selection(Selection::new(0, 3), &mut h);
        assert_eq!(vim.mode(), Mode::Visual);
        assert_eq!(vim.block_cursor(0), 2);
        assert_eq!(h.doc.sel, Selection::new(0, 3));
        vim.handle_key(VimKey::Char('d'), &mut h);
        assert_eq!(h.doc.text(), "lo");
        vim.sync_selection(Selection::caret(2), &mut h);
        assert_eq!(vim.mode(), Mode::Normal);
        assert_eq!(h.doc.sel.head, 1);
    }

    #[test]
    fn page_motions() {
        let text: String = (0..100).map(|i| format!("{i}\n")).collect();
        let (t, c, _, _) = run(&format!("|{text}"), "<c-d>");
        let line = t[..c].matches('\n').count();
        assert_eq!(line, 10);
        let (t, c, _, _) = run(&format!("|{text}"), "<c-f><c-b>");
        assert_eq!(t[..c].matches('\n').count(), 0);
    }
}

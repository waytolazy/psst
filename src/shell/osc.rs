//! Incremental scanner that extracts shell-integration events from raw PTY
//! output: working directory reports (OSC 7, OSC 633 `P;Cwd=`, iTerm2
//! OSC 1337 `CurrentDir=`, ConEmu OSC 9;9) and prompt/command marks
//! (OSC 133 and the VS Code OSC 633 equivalents).
//!
//! The scanner only observes the stream; the terminal emulator still receives
//! every byte. Its framing rules mirror the `vte` parser used by the terminal
//! (BEL or ESC terminate an OSC, C0 controls inside one are ignored), plus the
//! 8-bit C1 introducer/terminator, which is recognised only where it cannot
//! be part of a UTF-8 encoded character.

use super::host::LocalHosts;
use super::ShellEvent;
use std::path::PathBuf;
use std::sync::Arc;

/// Longest OSC payload that is buffered. Longer sequences (clipboard writes,
/// inline images, …) are skipped without buffering their contents.
const MAX_OSC_LEN: usize = 8 * 1024;

const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;
const ESC: u8 = 0x1b;
/// 8-bit C1 "operating system command" introducer.
const C1_OSC: u8 = 0x9d;
/// 8-bit C1 string terminator.
const C1_ST: u8 = 0x9c;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    /// Saw ESC; the next byte decides.
    Escape,
    /// Inside an OSC payload.
    Osc,
}

/// A C1 control found in the byte stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum C1 {
    Osc,
    St,
}

/// Tracks just enough UTF-8 structure to tell a C1 control byte from a
/// continuation byte of a multi-byte character (`✓` is `E2 9C 93`: the `9C`
/// there is text, not a string terminator).
#[derive(Clone, Copy, Debug, Default)]
struct Utf8Tracker {
    /// Continuation bytes still expected for the current character.
    pending: u8,
    /// The previous byte was the lead byte `C2` (so `9C`/`9D` now would be the
    /// UTF-8 encoding of U+009C/U+009D, i.e. an encoded C1 control).
    after_c2: bool,
}

impl Utf8Tracker {
    /// Consume `byte`. Returns the C1 control it completes, if any, and
    /// whether that control was UTF-8 encoded (preceded by a `C2` lead byte).
    fn advance(&mut self, byte: u8) -> Option<(C1, bool)> {
        let c1 = match byte {
            C1_OSC => Some(C1::Osc),
            C1_ST => Some(C1::St),
            _ => None,
        };
        if self.pending > 0 && (0x80..=0xbf).contains(&byte) {
            let encoded = self.after_c2;
            self.pending -= 1;
            self.after_c2 = false;
            // A continuation byte is text unless it encodes U+009C/U+009D.
            return c1.filter(|_| encoded).map(|c| (c, true));
        }
        self.after_c2 = byte == 0xc2;
        self.pending = match byte {
            0xc2..=0xdf => 1,
            0xe0..=0xef => 2,
            0xf0..=0xf4 => 3,
            _ => 0,
        };
        c1.map(|c| (c, false))
    }

    fn is_idle(&self) -> bool {
        self.pending == 0
    }
}

/// Incremental scanner over raw PTY output bytes. Handles sequences split
/// across `feed` calls at any byte boundary. Does not modify the stream.
#[derive(Default, Debug)]
pub struct OscScanner {
    state: State,
    utf8: Utf8Tracker,
    /// Payload of the OSC being received (without introducer/terminator).
    buf: Vec<u8>,
    /// The current OSC exceeded [`MAX_OSC_LEN`] and will be discarded.
    overflow: bool,
    /// The last iTerm2 `RemoteHost=` report named another machine, so
    /// `CurrentDir=` reports describe a remote file system.
    iterm_remote: bool,
    /// Host names considered local; `None` = this machine's (process-wide).
    hosts: Option<Arc<LocalHosts>>,
}

impl OscScanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// A scanner that treats exactly `hosts` (plus `localhost` and the empty
    /// host) as this machine in OSC 7 URLs. Used by tests.
    #[cfg(test)]
    pub(crate) fn with_local_hosts(hosts: &[&str]) -> Self {
        Self {
            hosts: Some(Arc::new(LocalHosts::new(hosts.iter().copied()))),
            ..Self::default()
        }
    }

    /// Feed the next chunk of PTY output; returns the events completed by it,
    /// in stream order.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<ShellEvent> {
        let mut events = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if self.state == State::Ground && self.utf8.is_idle() {
                // Fast path: plain ASCII output can't start or affect anything.
                match bytes[i..].iter().position(|&b| b == ESC || b >= 0x80) {
                    Some(skip) => i += skip,
                    None => break,
                }
            }
            self.step(bytes[i], &mut events);
            i += 1;
        }
        events
    }

    fn step(&mut self, byte: u8, events: &mut Vec<ShellEvent>) {
        let c1 = self.utf8.advance(byte);
        match self.state {
            State::Ground => {
                if byte == ESC {
                    self.state = State::Escape;
                } else if matches!(c1, Some((C1::Osc, _))) {
                    self.begin();
                }
            }
            State::Escape => match byte {
                b']' => self.begin(),
                ESC => {}
                _ => self.state = State::Ground,
            },
            State::Osc => match byte {
                BEL => {
                    self.finish(events);
                    self.state = State::Ground;
                }
                // ESC ends the string: normally as the first half of ST
                // (`ESC \`), otherwise by starting a new escape sequence.
                ESC => {
                    self.finish(events);
                    self.state = State::Escape;
                }
                CAN | SUB => self.state = State::Ground,
                _ => match c1 {
                    Some((C1::St, encoded)) => {
                        if encoded && self.buf.last() == Some(&0xc2) {
                            self.buf.pop();
                        }
                        self.finish(events);
                        self.state = State::Ground;
                    }
                    // Other C0 controls inside a string are ignored.
                    _ if byte < 0x20 => {}
                    _ if self.buf.len() < MAX_OSC_LEN => self.buf.push(byte),
                    _ => self.overflow = true,
                },
            },
        }
    }

    fn begin(&mut self) {
        self.buf.clear();
        self.overflow = false;
        self.state = State::Osc;
    }

    fn finish(&mut self, events: &mut Vec<ShellEvent>) {
        if !self.overflow {
            let payload = std::mem::take(&mut self.buf);
            events.extend(self.dispatch(&payload));
            self.buf = payload;
        }
        self.buf.clear();
        self.overflow = false;
    }

    /// Interpret one complete OSC payload (`<number>;<data>`).
    fn dispatch(&mut self, payload: &[u8]) -> Option<ShellEvent> {
        let (code, rest) = split_once(payload, b';');
        match code {
            b"7" => {
                let (host, path) = parse_file_url(rest?)?;
                self.is_local(&host)
                    .then(|| ShellEvent::Cwd(path_from_bytes(path)))
            }
            b"133" => parse_mark(rest?),
            b"633" => {
                let rest = rest?;
                match rest.strip_prefix(b"P;Cwd=") {
                    Some(value) => cwd_event(unescape_633(value)),
                    None => parse_mark(rest),
                }
            }
            b"1337" => self.iterm(rest?),
            b"9" => {
                let rest = rest?;
                // ConEmu / Windows Terminal: OSC 9 ; 9 ; "<cwd>"
                if let Some(path) = rest.strip_prefix(b"9;") {
                    let path = path
                        .strip_prefix(b"\"")
                        .and_then(|p| p.strip_suffix(b"\""))
                        .unwrap_or(path);
                    return cwd_event(path.to_vec());
                }
                // Other ConEmu commands are numeric (`9;4;1;50` progress, ...).
                if is_conemu_command(rest) {
                    return None;
                }
                // iTerm2 notification: OSC 9 ; <body>
                notify_event(None, rest)
            }
            // rxvt / Ghostty / WezTerm: OSC 777 ; notify ; <title> ; <body>
            b"777" => {
                let rest = rest?.strip_prefix(b"notify;")?;
                let (title, body) = split_once(rest, b';');
                match body {
                    Some(body) => notify_event(Some(title), body),
                    None => notify_event(None, title),
                }
            }
            _ => None,
        }
    }

    /// iTerm2 proprietary sequences: `RemoteHost=user@host`, `CurrentDir=path`.
    fn iterm(&mut self, rest: &[u8]) -> Option<ShellEvent> {
        if let Some(remote) = rest.strip_prefix(b"RemoteHost=") {
            let host = remote.rsplit(|&b| b == b'@').next().unwrap_or(remote);
            self.iterm_remote = !self.is_local(&String::from_utf8_lossy(host));
            return None;
        }
        let dir = rest.strip_prefix(b"CurrentDir=")?;
        if self.iterm_remote {
            return None;
        }
        cwd_event(dir.to_vec())
    }

    fn is_local(&self, host: &str) -> bool {
        match &self.hosts {
            Some(hosts) => hosts.contains(host),
            None => LocalHosts::system_contains(host),
        }
    }
}

/// `OSC 9 ; <digits> [; ...]` is a ConEmu command, not a notification.
fn is_conemu_command(rest: &[u8]) -> bool {
    let (head, _) = split_once(rest, b';');
    !head.is_empty() && head.iter().all(u8::is_ascii_digit)
}

/// Longest notification text kept (they end up in a toast).
const MAX_NOTIFY_CHARS: usize = 300;

fn notify_text(bytes: &[u8]) -> String {
    let s: String = String::from_utf8_lossy(bytes)
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NOTIFY_CHARS)
        .collect();
    s.trim().to_string()
}

fn notify_event(title: Option<&[u8]>, body: &[u8]) -> Option<ShellEvent> {
    let title = title.map(notify_text).filter(|t| !t.is_empty());
    let body = notify_text(body);
    if body.is_empty() && title.is_none() {
        return None;
    }
    Some(ShellEvent::Notify { title, body })
}

fn split_once(bytes: &[u8], sep: u8) -> (&[u8], Option<&[u8]>) {
    match bytes.iter().position(|&b| b == sep) {
        Some(i) => (&bytes[..i], Some(&bytes[i + 1..])),
        None => (bytes, None),
    }
}

/// `A`, `B`, `C` or `D[;exit]`, each optionally followed by `;key=value…`.
fn parse_mark(rest: &[u8]) -> Option<ShellEvent> {
    let (kind, params) = split_once(rest, b';');
    match kind {
        b"A" => Some(ShellEvent::PromptStart),
        b"B" => Some(ShellEvent::CommandStart),
        b"C" => Some(ShellEvent::CommandExecuted),
        b"D" => {
            let exit_code = params.and_then(|p| parse_exit_code(split_once(p, b';').0));
            Some(ShellEvent::CommandFinished { exit_code })
        }
        _ => None,
    }
}

/// Parse a decimal exit status. Windows statuses such as `3221225786`
/// (0xC000013A) are wrapped into `i32` the way `%ERRORLEVEL%` shows them.
fn parse_exit_code(text: &[u8]) -> Option<i32> {
    let n: i64 = std::str::from_utf8(text).ok()?.trim().parse().ok()?;
    i32::try_from(n)
        .ok()
        .or_else(|| u32::try_from(n).ok().map(|u| u as i32))
}

/// Split a `file:` URL into its (decoded) host and path bytes. Returns `None`
/// for other schemes and for URLs without an absolute path.
fn parse_file_url(url: &[u8]) -> Option<(String, Vec<u8>)> {
    const SCHEME: &[u8] = b"file:";
    if url.len() < SCHEME.len() || !url[..SCHEME.len()].eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let rest = &url[SCHEME.len()..];
    let (host, path) = match rest.strip_prefix(b"//") {
        Some(after) => {
            let slash = after.iter().position(|&b| b == b'/')?;
            (&after[..slash], &after[slash..])
        }
        None => (&[][..], rest),
    };
    if !path.starts_with(b"/") {
        return None;
    }
    // A raw backslash never appears in a percent-encoded URL: this is a
    // verbatim Windows path (cmd.exe's `$P`), where `%` is a literal too.
    let path = if path.contains(&b'\\') {
        path.to_vec()
    } else {
        percent_decode(path)
    };
    if path.contains(&0) {
        return None;
    }
    Some((
        String::from_utf8_lossy(&percent_decode(host)).into_owned(),
        path,
    ))
}

/// Decode `%XX` escapes. Malformed escapes are kept verbatim, so paths from
/// shells that don't encode at all survive.
fn percent_decode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' {
            if let (Some(hi), Some(lo)) = (hex_at(input, i + 1), hex_at(input, i + 2)) {
                out.push(hi << 4 | lo);
                i += 3;
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

fn hex_at(bytes: &[u8], index: usize) -> Option<u8> {
    let digit = (*bytes.get(index)? as char).to_digit(16)?;
    u8::try_from(digit).ok()
}

/// Undo VS Code's OSC 633 value escaping: `\\` → `\`, `\xHH` → byte.
fn unescape_633(value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len());
    let mut i = 0;
    while i < value.len() {
        if value[i] == b'\\' {
            match value.get(i + 1) {
                Some(b'\\') => {
                    out.push(b'\\');
                    i += 2;
                    continue;
                }
                Some(b'x') => {
                    if let (Some(hi), Some(lo)) = (hex_at(value, i + 2), hex_at(value, i + 3)) {
                        out.push(hi << 4 | lo);
                        i += 4;
                        continue;
                    }
                }
                _ => {}
            }
        }
        out.push(value[i]);
        i += 1;
    }
    out
}

fn cwd_event(path: Vec<u8>) -> Option<ShellEvent> {
    (!path.is_empty() && !path.contains(&0)).then(|| ShellEvent::Cwd(path_from_bytes(path)))
}

/// Turn reported path bytes into a native path.
fn path_from_bytes(bytes: Vec<u8>) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(bytes))
    }
    #[cfg(not(unix))]
    {
        let text = String::from_utf8_lossy(&bytes);
        #[cfg(windows)]
        let text = windows_path(&text);
        PathBuf::from(&*text)
    }
}

/// Normalise the ways a Windows directory shows up in reports into a regular
/// Windows path: `/C:/x` (file URL path), `C:/x` (cygpath -m) and
/// `//server/share` (UNC) all get backslashes; POSIX paths (WSL) are kept.
#[cfg(any(windows, test))]
fn windows_path(path: &str) -> String {
    let bytes = path.as_bytes();
    let is_drive = |b: &[u8]| {
        b.len() >= 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && b.get(2).is_none_or(|&c| c == b'/' || c == b'\\')
    };
    let drive_path = if bytes.first() == Some(&b'/') && is_drive(&bytes[1..]) {
        Some(&path[1..])
    } else if is_drive(bytes) {
        Some(path)
    } else {
        None
    };
    if let Some(drive_path) = drive_path {
        let mut out = drive_path.replace('/', "\\");
        if out.len() == 2 {
            out.push('\\');
        }
        return out;
    }
    if path.starts_with("//") || path.starts_with("\\\\") {
        return path.replace('/', "\\");
    }
    path.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scanner() -> OscScanner {
        OscScanner::with_local_hosts(&["myhost", "MYPC"])
    }

    fn feed_all(input: &[u8]) -> Vec<ShellEvent> {
        scanner().feed(input)
    }

    fn cwd(p: &str) -> ShellEvent {
        ShellEvent::Cwd(PathBuf::from(p))
    }

    fn finished(code: i32) -> ShellEvent {
        ShellEvent::CommandFinished {
            exit_code: Some(code),
        }
    }

    #[test]
    fn marks_with_every_terminator() {
        for term in [&b"\x07"[..], b"\x1b\\", b"\x9c", b"\xc2\x9c"] {
            let mut input = Vec::new();
            for body in ["133;A", "133;B", "133;C", "133;D;0", "133;D"] {
                input.extend_from_slice(b"\x1b]");
                input.extend_from_slice(body.as_bytes());
                input.extend_from_slice(term);
                input.extend_from_slice(b"text ");
            }
            assert_eq!(
                feed_all(&input),
                vec![
                    ShellEvent::PromptStart,
                    ShellEvent::CommandStart,
                    ShellEvent::CommandExecuted,
                    finished(0),
                    ShellEvent::CommandFinished { exit_code: None },
                ],
                "terminator {term:?}"
            );
        }
    }

    #[test]
    fn c1_introducers() {
        // Raw 8-bit OSC, and its UTF-8 encoding (U+009D).
        assert_eq!(feed_all(b"x\x9d133;A\x9cy"), vec![ShellEvent::PromptStart]);
        assert_eq!(
            feed_all(b"x\xc2\x9d133;A\xc2\x9cy"),
            vec![ShellEvent::PromptStart]
        );
        assert_eq!(feed_all(b"\x9d133;D;7\x07"), vec![finished(7)]);
        assert_eq!(feed_all(b"\xc2\x9d7;file:///a\x1b\\"), vec![cwd("/a")]);
    }

    #[test]
    fn utf8_continuation_bytes_are_not_c1_controls() {
        // "✓" = E2 9C 93 and "❝" = E2 9D 9D contain 9C / 9D as continuation bytes.
        assert_eq!(feed_all("✓ ❝ 133;A\x07".as_bytes()), vec![]);
        // …and inside an OSC payload they don't terminate it.
        assert_eq!(
            feed_all("\x1b]7;file://myhost/tmp/✓❝/x\x07".as_bytes()),
            vec![cwd("/tmp/✓❝/x")]
        );
        assert_eq!(
            feed_all("\x1b]1337;CurrentDir=/tmp/末\x1b\\".as_bytes()),
            vec![cwd("/tmp/末")]
        );
        // A real mark right after such text is still found.
        assert_eq!(
            feed_all("✓\x1b]133;B\x07".as_bytes()),
            vec![ShellEvent::CommandStart]
        );
        // A truncated character followed by ESC doesn't hide the sequence.
        assert_eq!(
            feed_all(b"\xe2\x9c\x1b]133;A\x07"),
            vec![ShellEvent::PromptStart]
        );
        // After a complete character, a lone 0x9d is a C1 OSC again.
        assert_eq!(
            feed_all(b"\xc3\xa9\x9d133;A\x07"),
            vec![ShellEvent::PromptStart]
        );
    }

    #[test]
    fn every_split_point() {
        let input: Vec<u8> = [
            &b"junk\x1b[1m\x1b]7;file://myhost/tmp/a%20b/%E2%9C%93\x1b\\$ \x1b]133;A\x07"[..],
            b"\x1b]133;B\x1b\\ls\r\n\x1b]133;C\x07out",
            "✓\r\n".as_bytes(),
            b"\x1b]133;D;130\x07\x9d633;P;Cwd=/x\\x3by\x9c",
            b"\x1b]1337;CurrentDir=/it erm\x07\x1b]9;9;\"/con emu\"\x1b\\",
            b"\xc2\x9d633;D;2\xc2\x9ctail",
        ]
        .concat();
        let input = &input[..];
        let expected = vec![
            cwd("/tmp/a b/✓"),
            ShellEvent::PromptStart,
            ShellEvent::CommandStart,
            ShellEvent::CommandExecuted,
            finished(130),
            cwd("/x;y"),
            cwd("/it erm"),
            cwd("/con emu"),
            finished(2),
        ];
        assert_eq!(feed_all(input), expected);
        for split in 0..=input.len() {
            let mut s = scanner();
            let mut events = s.feed(&input[..split]);
            events.extend(s.feed(&input[split..]));
            assert_eq!(events, expected, "split at {split}");
        }
        // Three-way splits around every position, and byte-at-a-time.
        for a in 0..input.len() {
            let b = (a + 3).min(input.len());
            let mut s = scanner();
            let mut events = s.feed(&input[..a]);
            events.extend(s.feed(&input[a..b]));
            events.extend(s.feed(&input[b..]));
            assert_eq!(events, expected, "split at {a}/{b}");
        }
        let mut s = scanner();
        let events: Vec<_> = input.iter().flat_map(|b| s.feed(&[*b])).collect();
        assert_eq!(events, expected);
    }

    #[test]
    fn empty_and_plain_input() {
        let mut s = scanner();
        assert_eq!(s.feed(b""), vec![]);
        assert_eq!(s.feed(b"plain text\r\nmore \x1b[31mred\x1b[0m"), vec![]);
        assert_eq!(s.feed(b"\x1b]0;window title\x07\x1b]2;t\x1b\\"), vec![]);
        assert_eq!(s.feed(b"\x1b]133;A\x07"), vec![ShellEvent::PromptStart]);
    }

    #[test]
    fn notifications() {
        let n = |title: Option<&str>, body: &str| ShellEvent::Notify {
            title: title.map(str::to_string),
            body: body.to_string(),
        };
        assert_eq!(feed_all(b"\x1b]9;Claude needs your input\x07"), vec![n(None, "Claude needs your input")]);
        assert_eq!(
            feed_all(b"\x1b]777;notify;Codex;Task done\x1b\\"),
            vec![n(Some("Codex"), "Task done")]
        );
        // Body may contain ';', title-only form, control chars stripped.
        assert_eq!(feed_all(b"\x1b]777;notify;T;a;b\x07"), vec![n(Some("T"), "a;b")]);
        assert_eq!(feed_all(b"\x1b]777;notify;Only\x07"), vec![n(None, "Only")]);
        assert_eq!(feed_all(b"\x1b]9;a\x01b \x07"), vec![n(None, "ab")]);
        // Not ConEmu commands: text that merely starts with a digit.
        assert_eq!(feed_all(b"\x1b]9;3 tests failed\x07"), vec![n(None, "3 tests failed")]);
        // Very long bodies are capped.
        let long = format!("\x1b]9;{}\x07", "x".repeat(2000));
        match feed_all(long.as_bytes()).as_slice() {
            [ShellEvent::Notify { body, .. }] => assert_eq!(body.chars().count(), MAX_NOTIFY_CHARS),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn garbage_and_unknown_sequences() {
        assert_eq!(
            feed_all(b"\x1b]\x07\x1b];\x07\x1b]133\x07\x1b]133;\x07\x1b]133;Z\x07"),
            vec![]
        );
        assert_eq!(
            feed_all(b"\x1b]133;AB\x07\x1b]1330;A\x07\x1b]13;A\x07\x1b]7\x07\x1b]7;\x07"),
            vec![]
        );
        assert_eq!(
            feed_all(b"\x1b]9;4;1;50\x07\x1b]9;12\x07\x1b]9;9;\x07\x1b]1337;Foo=1\x07\x1b]9;\x07\x1b]777;notify;;\x07"),
            vec![]
        );
        assert_eq!(
            feed_all(b"\x1b]633;E;ls\x07\x1b]633;P;IsWindows=True\x07\x1b]633;P;Cwd=\x07"),
            vec![]
        );
        assert_eq!(
            feed_all(b"\x1b\x1b\x1b]133;A\x07"),
            vec![ShellEvent::PromptStart]
        );
        assert_eq!(
            feed_all(b"\x1b[\x1b]133;A\x07"),
            vec![ShellEvent::PromptStart]
        );
        // Binary noise must never panic.
        let noise: Vec<u8> = (0..20_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        let mut s = scanner();
        for chunk in noise.chunks(7) {
            s.feed(chunk);
        }
        // …and the scanner recovers at the next well-formed sequence.
        assert_eq!(s.feed(b"\x07\x1b]133;A\x07"), vec![ShellEvent::PromptStart]);
    }

    #[test]
    fn escape_inside_osc_ends_it_and_starts_over() {
        // An unterminated OSC is ended by the next escape sequence.
        assert_eq!(
            feed_all(b"\x1b]0;title\x1b]133;A\x07"),
            vec![ShellEvent::PromptStart]
        );
        assert_eq!(
            feed_all(b"\x1b]133;C\x1b[0m"),
            vec![ShellEvent::CommandExecuted]
        );
        // CAN / SUB cancel the sequence.
        assert_eq!(feed_all(b"\x1b]133;A\x18\x07"), vec![]);
        assert_eq!(
            feed_all(b"\x1b]133;A\x1a\x07\x1b]133;B\x07"),
            vec![ShellEvent::CommandStart]
        );
        // Other C0 controls inside a string are ignored.
        assert_eq!(
            feed_all(b"\x1b]13\r\n3;A\x07"),
            vec![ShellEvent::PromptStart]
        );
    }

    #[test]
    fn overlong_osc_is_discarded() {
        let mut input = b"\x1b]52;c;".to_vec();
        input.extend(std::iter::repeat_n(b'A', 100_000));
        input.extend_from_slice(b"\x07\x1b]133;A\x07");
        let mut s = scanner();
        assert_eq!(s.feed(&input), vec![ShellEvent::PromptStart]);
        assert!(
            s.buf.capacity() <= 2 * MAX_OSC_LEN,
            "buffer must stay bounded"
        );

        // An overlong sequence that looks like one we handle is dropped too.
        let mut long = b"\x1b]7;file:///".to_vec();
        long.extend(std::iter::repeat_n(b'a', MAX_OSC_LEN));
        long.push(BEL);
        assert_eq!(feed_all(&long), vec![]);

        // The longest accepted payload is exactly MAX_OSC_LEN bytes.
        let prefix = b"7;file:///";
        let mut fits = b"\x1b]".to_vec();
        fits.extend_from_slice(prefix);
        fits.extend(std::iter::repeat_n(b'a', MAX_OSC_LEN - prefix.len()));
        fits.push(BEL);
        assert_eq!(feed_all(&fits).len(), 1);

        // An unterminated OSC never grows the buffer past the cap.
        let mut s = scanner();
        s.feed(b"\x1b]0;");
        for _ in 0..100 {
            s.feed(&[b'x'; 1024]);
        }
        assert!(s.buf.len() <= MAX_OSC_LEN);
        assert_eq!(
            s.feed(b"\x1b\\\x1b]133;B\x07"),
            vec![ShellEvent::CommandStart]
        );
    }

    #[test]
    fn osc7_urls() {
        let one = |s: &str| feed_all(format!("\x1b]7;{s}\x07").as_bytes());
        assert_eq!(one("file://myhost/home/u"), vec![cwd("/home/u")]);
        assert_eq!(one("file:///home/u"), vec![cwd("/home/u")]);
        assert_eq!(one("file://localhost/home/u"), vec![cwd("/home/u")]);
        assert_eq!(one("FILE://MyHost/home/u"), vec![cwd("/home/u")]);
        assert_eq!(one("file:/home/u"), vec![cwd("/home/u")]);
        assert_eq!(one("file://myhost/"), vec![cwd("/")]);
        assert_eq!(
            one("file://myhost/a%20b/%25done/%E6%9C%AB"),
            vec![cwd("/a b/%done/末")]
        );
        // Unencoded paths (many prompts skip the encoding) survive.
        assert_eq!(
            one("file://myhost/a b/100%/é#1?x"),
            vec![cwd("/a b/100%/é#1?x")]
        );
        assert_eq!(one("file://myhost/50%zz/%4"), vec![cwd("/50%zz/%4")]);
        // Remote hosts (ssh sessions) and other schemes are ignored.
        assert_eq!(one("file://elsewhere/home/u"), vec![]);
        assert_eq!(one("file://elsewhere.example.com/home/u"), vec![]);
        assert_eq!(one("https://myhost/home/u"), vec![]);
        assert_eq!(one("kitty-shell-cwd://myhost/home/u"), vec![]);
        assert_eq!(one("sftp://myhost/home/u"), vec![]);
        // Malformed.
        assert_eq!(one("file://myhost"), vec![]);
        assert_eq!(one("file:"), vec![]);
        assert_eq!(one("file:relative"), vec![]);
        assert_eq!(one("/home/u"), vec![]);
        assert_eq!(one("file://myhost/a%00b"), vec![]);
    }

    #[cfg(unix)]
    #[test]
    fn osc7_keeps_non_utf8_bytes_on_unix() {
        use std::os::unix::ffi::OsStrExt;
        let events = feed_all(b"\x1b]7;file://myhost/tmp/%FF%FEx\x07");
        let expected = std::path::Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff\xfex"));
        assert_eq!(events, vec![ShellEvent::Cwd(expected.to_path_buf())]);
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode(b""), b"");
        assert_eq!(percent_decode(b"abc"), b"abc");
        assert_eq!(percent_decode(b"%41%62%2f%2F"), b"Ab//");
        assert_eq!(percent_decode(b"%"), b"%");
        assert_eq!(percent_decode(b"%4"), b"%4");
        assert_eq!(percent_decode(b"%zz%4g%"), b"%zz%4g%");
        assert_eq!(percent_decode(b"%%41"), b"%A");
        assert_eq!(percent_decode(b"%2541"), b"%41");
        assert_eq!(percent_decode(b"%+1%-1"), b"%+1%-1");
        assert_eq!(percent_decode(b"%E2%9C%93"), "✓".as_bytes());
    }

    #[test]
    fn exit_codes() {
        let one = |s: &str| feed_all(format!("\x1b]133;D{s}\x07").as_bytes());
        let none = vec![ShellEvent::CommandFinished { exit_code: None }];
        assert_eq!(one(";0"), vec![finished(0)]);
        assert_eq!(one(";1"), vec![finished(1)]);
        assert_eq!(one(";255"), vec![finished(255)]);
        assert_eq!(one(";-1"), vec![finished(-1)]);
        assert_eq!(one(";127;aid=42"), vec![finished(127)]);
        assert_eq!(one(";-1073741510"), vec![finished(-1073741510)]);
        // Unsigned NTSTATUS wraps like %ERRORLEVEL%.
        assert_eq!(one(";3221225786"), vec![finished(-1073741510)]);
        assert_eq!(one(""), none);
        assert_eq!(one(";"), none);
        assert_eq!(one(";abc"), none);
        assert_eq!(one(";err=1"), none);
        assert_eq!(one(";99999999999999999999"), none);
        assert_eq!(one(";4294967296"), none);
    }

    #[test]
    fn mark_options_are_ignored() {
        assert_eq!(
            feed_all(b"\x1b]133;A;special_key=1\x07"),
            vec![ShellEvent::PromptStart]
        );
        assert_eq!(
            feed_all(b"\x1b]133;A;k=i;aid=3\x07"),
            vec![ShellEvent::PromptStart]
        );
        assert_eq!(
            feed_all(b"\x1b]133;C;cmdline_url=echo%20hi\x07"),
            vec![ShellEvent::CommandExecuted]
        );
        // Marks we don't model.
        assert_eq!(
            feed_all(b"\x1b]133;P;k=s\x07\x1b]133;N\x07\x1b]133;L\x07"),
            vec![]
        );
    }

    #[test]
    fn vscode_633() {
        assert_eq!(
            feed_all(b"\x1b]633;A\x07\x1b]633;B\x07\x1b]633;C\x07\x1b]633;D;3\x07\x1b]633;D\x07"),
            vec![
                ShellEvent::PromptStart,
                ShellEvent::CommandStart,
                ShellEvent::CommandExecuted,
                finished(3),
                ShellEvent::CommandFinished { exit_code: None },
            ]
        );
        assert_eq!(
            feed_all(b"\x1b]633;P;Cwd=/home/u/my dir\x07"),
            vec![cwd("/home/u/my dir")]
        );
        assert_eq!(
            unescape_633(br"C:\\Users\\me\x3b\x0A\x41"),
            b"C:\\Users\\me;\nA"
        );
        assert_eq!(unescape_633(br"a\b\x4\xzz\"), br"a\b\x4\xzz\");
        assert_eq!(unescape_633(b""), b"");
    }

    #[test]
    fn iterm_remote_host_gates_current_dir() {
        let mut s = scanner();
        assert_eq!(s.feed(b"\x1b]1337;CurrentDir=/a\x07"), vec![cwd("/a")]);
        assert_eq!(s.feed(b"\x1b]1337;RemoteHost=me@elsewhere\x07"), vec![]);
        assert_eq!(s.feed(b"\x1b]1337;CurrentDir=/remote\x07"), vec![]);
        assert_eq!(s.feed(b"\x1b]1337;RemoteHost=me@myhost\x07"), vec![]);
        assert_eq!(s.feed(b"\x1b]1337;CurrentDir=/b\x07"), vec![cwd("/b")]);
        assert_eq!(
            s.feed(b"\x1b]1337;RemoteHost=elsewhere\x07\x1b]1337;CurrentDir=/c\x07"),
            vec![]
        );
        assert_eq!(
            s.feed(b"\x1b]1337;CurrentDir=\x07\x1b]1337;ShellIntegrationVersion=14\x07"),
            vec![]
        );
    }

    #[test]
    fn conemu_cwd() {
        assert_eq!(
            feed_all(b"\x1b]9;9;/plain/path\x1b\\"),
            vec![cwd("/plain/path")]
        );
        assert_eq!(
            feed_all(b"\x1b]9;9;\"/quoted path\"\x07"),
            vec![cwd("/quoted path")]
        );
        assert_eq!(feed_all(b"\x1b]9;9;\"\x07"), vec![cwd("\"")]);
    }

    #[test]
    fn windows_paths() {
        assert_eq!(windows_path("/C:/Users/me"), r"C:\Users\me");
        assert_eq!(windows_path("/c:/Users/a b/ü"), r"c:\Users\a b\ü");
        assert_eq!(windows_path("/C:"), r"C:\");
        assert_eq!(windows_path("/C:/"), r"C:\");
        assert_eq!(windows_path("C:/Users/me"), r"C:\Users\me");
        assert_eq!(windows_path(r"C:\Users\me"), r"C:\Users\me");
        // cmd.exe's `$P` appended to `file://host/`.
        assert_eq!(windows_path(r"/C:\Users\me"), r"C:\Users\me");
        assert_eq!(windows_path(r"/D:\"), r"D:\");
        // UNC.
        assert_eq!(windows_path("//server/share/dir"), r"\\server\share\dir");
        assert_eq!(
            windows_path(r"\\wsl.localhost\Ubuntu\home"),
            r"\\wsl.localhost\Ubuntu\home"
        );
        // POSIX paths (WSL shells) are left alone.
        assert_eq!(windows_path("/home/me"), "/home/me");
        assert_eq!(windows_path("/"), "/");
        assert_eq!(windows_path("/C:x"), "/C:x");
        assert_eq!(windows_path("/CC:/x"), "/CC:/x");
        assert_eq!(windows_path("/1:/x"), "/1:/x");
        assert_eq!(windows_path(""), "");
    }

    #[test]
    fn raw_windows_path_in_osc7_is_not_percent_decoded() {
        // cmd.exe: PROMPT=$E]7;file://HOST/$P$E\ with a directory named `50%20off`.
        let (host, path) = parse_file_url(br"file://MYPC/C:\Users\me\50%20off").unwrap();
        assert_eq!(host, "MYPC");
        assert_eq!(path, br"/C:\Users\me\50%20off");
        assert_eq!(
            windows_path(&String::from_utf8_lossy(&path)),
            r"C:\Users\me\50%20off"
        );
        // PowerShell encodes properly (including the drive colon).
        let (_, path) = parse_file_url(b"file://MYPC/C%3A/Users/me/50%2520off").unwrap();
        assert_eq!(
            windows_path(&String::from_utf8_lossy(&path)),
            r"C:\Users\me\50%20off"
        );
    }

    #[test]
    fn default_scanner_accepts_this_machine() {
        let mut s = OscScanner::new();
        assert_eq!(s.feed(b"\x1b]7;file:///tmp\x07"), vec![cwd("/tmp")]);
        let host = crate::shell::host::local_hostname();
        let seq = format!("\x1b]7;file://{host}/tmp\x07");
        assert_eq!(s.feed(seq.as_bytes()), vec![cwd("/tmp")]);
        assert_eq!(
            s.feed(b"\x1b]7;file://no-such-host.invalid/tmp\x07"),
            vec![]
        );
    }
}

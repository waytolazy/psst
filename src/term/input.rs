//! Keyboard, paste and mouse encoding (xterm conventions). Everything here is
//! pure so it can be table-tested.

use egui::{Key, Modifiers};

const ESC: u8 = 0x1b;

/// Terminal modes that influence key encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyMode {
    /// DECCKM: cursor keys send SS3 instead of CSI.
    pub app_cursor: bool,
    /// LNM: Enter sends CR LF.
    pub newline_mode: bool,
}

/// Platform behaviour switches (a parameter rather than `cfg!` so both
/// platforms can be tested everywhere).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    pub mac: bool,
    /// macOS: treat Option as Meta (ESC prefix) instead of composing characters.
    pub option_as_meta: bool,
}

impl Platform {
    pub fn current(option_as_meta: bool) -> Self {
        Platform { mac: cfg!(target_os = "macos"), option_as_meta }
    }

    /// Does Alt/Option act as Meta (ESC prefix)?
    pub fn alt_is_meta(self, m: Modifiers) -> bool {
        m.alt && (!self.mac || self.option_as_meta)
    }

    /// Is the macOS Command key held? (On other platforms `command` is Ctrl.)
    pub fn cmd(self, m: Modifiers) -> bool {
        self.mac && (m.mac_cmd || m.command)
    }
}

/// xterm modifier parameter: 1 + shift + 2*alt + 4*ctrl.
fn modifier_param(m: Modifiers) -> u8 {
    1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8
}

/// The character a letter/digit/punctuation key produces (US layout), used for
/// Alt/Meta and Ctrl combinations where egui sends no text.
pub fn key_char(key: Key, shift: bool) -> Option<char> {
    let letter = |c: char| Some(if shift { c.to_ascii_uppercase() } else { c });
    let pair = |plain: char, shifted: char| Some(if shift { shifted } else { plain });
    match key {
        Key::A => letter('a'),
        Key::B => letter('b'),
        Key::C => letter('c'),
        Key::D => letter('d'),
        Key::E => letter('e'),
        Key::F => letter('f'),
        Key::G => letter('g'),
        Key::H => letter('h'),
        Key::I => letter('i'),
        Key::J => letter('j'),
        Key::K => letter('k'),
        Key::L => letter('l'),
        Key::M => letter('m'),
        Key::N => letter('n'),
        Key::O => letter('o'),
        Key::P => letter('p'),
        Key::Q => letter('q'),
        Key::R => letter('r'),
        Key::S => letter('s'),
        Key::T => letter('t'),
        Key::U => letter('u'),
        Key::V => letter('v'),
        Key::W => letter('w'),
        Key::X => letter('x'),
        Key::Y => letter('y'),
        Key::Z => letter('z'),
        Key::Num0 => pair('0', ')'),
        Key::Num1 => pair('1', '!'),
        Key::Num2 => pair('2', '@'),
        Key::Num3 => pair('3', '#'),
        Key::Num4 => pair('4', '$'),
        Key::Num5 => pair('5', '%'),
        Key::Num6 => pair('6', '^'),
        Key::Num7 => pair('7', '&'),
        Key::Num8 => pair('8', '*'),
        Key::Num9 => pair('9', '('),
        Key::Space => Some(' '),
        Key::Minus => pair('-', '_'),
        Key::Equals => pair('=', '+'),
        Key::Plus => Some('+'),
        Key::OpenBracket => pair('[', '{'),
        Key::CloseBracket => pair(']', '}'),
        Key::OpenCurlyBracket => Some('{'),
        Key::CloseCurlyBracket => Some('}'),
        Key::Backslash => pair('\\', '|'),
        Key::Pipe => Some('|'),
        Key::Semicolon => pair(';', ':'),
        Key::Colon => Some(':'),
        Key::Quote => pair('\'', '"'),
        Key::Backtick => pair('`', '~'),
        Key::Comma => pair(',', '<'),
        Key::Period => pair('.', '>'),
        Key::Slash => pair('/', '?'),
        Key::Questionmark => Some('?'),
        Key::Exclamationmark => Some('!'),
        _ => None,
    }
}

/// Ctrl+key → C0 control byte (xterm/VT220 conventions).
fn ctrl_byte(key: Key) -> Option<u8> {
    if let Some(c) = key_char(key, false).filter(|c| c.is_ascii_lowercase()) {
        return Some(c as u8 & 0x1f);
    }
    Some(match key {
        Key::Space | Key::Num2 => 0x00,
        Key::OpenBracket | Key::Num3 => 0x1b,
        Key::Backslash | Key::Num4 | Key::Pipe => 0x1c,
        Key::CloseBracket | Key::Num5 => 0x1d,
        Key::Num6 => 0x1e,
        Key::Minus | Key::Slash | Key::Num7 => 0x1f,
        Key::Num8 | Key::Questionmark => 0x7f,
        _ => return None,
    })
}

fn csi(body: &str) -> Vec<u8> {
    let mut v = vec![ESC, b'['];
    v.extend_from_slice(body.as_bytes());
    v
}

/// Cursor-style key (arrows, Home/End, F1-F4): `CSI 1;m X`, `SS3 X` or `CSI X`.
fn cursor_key(letter: char, m: Modifiers, ss3_unmodified: bool) -> Vec<u8> {
    let p = modifier_param(m);
    if p > 1 {
        csi(&format!("1;{p}{letter}"))
    } else if ss3_unmodified {
        vec![ESC, b'O', letter as u8]
    } else {
        csi(&letter.to_string())
    }
}

/// Tilde-style key: `CSI n ~` or `CSI n;m ~`.
fn tilde_key(n: u8, m: Modifiers) -> Vec<u8> {
    let p = modifier_param(m);
    if p > 1 {
        csi(&format!("{n};{p}~"))
    } else {
        csi(&format!("{n}~"))
    }
}

/// Encode a key press for the PTY. Returns `None` when the key produces no
/// bytes by itself (plain printable keys arrive as `Event::Text`).
///
/// When this returns `Some` for a printable key (Alt/Meta or Ctrl combos), the
/// caller must drop the `Event::Text` that egui may send for the same press.
pub fn encode_key(key: Key, m: Modifiers, mode: KeyMode, plat: Platform) -> Option<Vec<u8>> {
    let meta = plat.alt_is_meta(m);
    let with_meta = |mut bytes: Vec<u8>| {
        if meta {
            bytes.insert(0, ESC);
        }
        bytes
    };

    if plat.cmd(m) {
        // macOS Command combos that have a conventional terminal meaning.
        return match key {
            Key::ArrowLeft => Some(vec![0x01]),
            Key::ArrowRight => Some(vec![0x05]),
            Key::Backspace => Some(vec![0x15]),
            _ => None,
        };
    }

    // macOS: Option+Left/Right move by word and Option+Delete deletes a word
    // (like Terminal.app / iTerm2), whether or not Option acts as Meta.
    if plat.mac && m.alt && !m.ctrl && !m.shift {
        match key {
            Key::ArrowLeft => return Some(vec![ESC, b'b']),
            Key::ArrowRight => return Some(vec![ESC, b'f']),
            Key::Backspace => return Some(vec![ESC, 0x7f]),
            _ => {}
        }
    }

    let bytes = match key {
        Key::Enter => with_meta(if mode.newline_mode { b"\r\n".to_vec() } else { b"\r".to_vec() }),
        Key::Tab if m.shift => csi("Z"),
        Key::Tab => with_meta(vec![b'\t']),
        Key::Backspace => with_meta(vec![if m.ctrl { 0x08 } else { 0x7f }]),
        Key::Escape => with_meta(vec![ESC]),
        Key::ArrowUp => cursor_key('A', m, mode.app_cursor),
        Key::ArrowDown => cursor_key('B', m, mode.app_cursor),
        Key::ArrowRight => cursor_key('C', m, mode.app_cursor),
        Key::ArrowLeft => cursor_key('D', m, mode.app_cursor),
        Key::Home => cursor_key('H', m, mode.app_cursor),
        Key::End => cursor_key('F', m, mode.app_cursor),
        Key::Insert => tilde_key(2, m),
        Key::Delete => tilde_key(3, m),
        Key::PageUp => tilde_key(5, m),
        Key::PageDown => tilde_key(6, m),
        Key::F1 => cursor_key('P', m, true),
        Key::F2 => cursor_key('Q', m, true),
        Key::F3 => cursor_key('R', m, true),
        Key::F4 => cursor_key('S', m, true),
        Key::F5 => tilde_key(15, m),
        Key::F6 => tilde_key(17, m),
        Key::F7 => tilde_key(18, m),
        Key::F8 => tilde_key(19, m),
        Key::F9 => tilde_key(20, m),
        Key::F10 => tilde_key(21, m),
        Key::F11 => tilde_key(23, m),
        Key::F12 => tilde_key(24, m),
        Key::F13 => csi("1;2P"),
        Key::F14 => csi("1;2Q"),
        Key::F15 => csi("1;2R"),
        Key::F16 => csi("1;2S"),
        Key::F17 => tilde_key(15, Modifiers::SHIFT),
        Key::F18 => tilde_key(17, Modifiers::SHIFT),
        Key::F19 => tilde_key(18, Modifiers::SHIFT),
        Key::F20 => tilde_key(19, Modifiers::SHIFT),
        _ if m.ctrl => {
            // xterm sends the digit itself for Ctrl+1/9/0.
            let digit = || key_char(key, m.shift).filter(|c| c.is_ascii_digit()).map(|c| c as u8);
            with_meta(vec![ctrl_byte(key).or_else(digit)?])
        }
        _ if meta => {
            // Alt/Meta + printable key → ESC + character. With Shift on
            // non-letters the layout decides the character, so let the text
            // event handle it (except on macOS, where Option composes).
            let c = key_char(key, m.shift)?;
            if m.shift && !c.is_ascii_alphabetic() && !plat.mac {
                return None;
            }
            let mut v = vec![ESC];
            let mut buf = [0u8; 4];
            v.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            v
        }
        _ => return None,
    };
    Some(bytes)
}

/// Encode typed text. `meta` prefixes ESC (Alt as Meta).
pub fn encode_text(text: &str, meta: bool) -> Vec<u8> {
    let mut v = Vec::with_capacity(text.len() + 1);
    if meta && !text.is_empty() {
        v.push(ESC);
    }
    v.extend_from_slice(text.as_bytes());
    v
}

const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// Bytes for pasting `text`: line endings become CR (what Enter sends);
/// with bracketed paste the text is wrapped in `ESC[200~ … ESC[201~` and any
/// embedded bracket markers are removed so the paste can't terminate early.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        let mut inner = normalized;
        // Removing one marker can create another ("\x1b[20\x1b[201~1~"), so loop.
        while inner.contains(PASTE_END) || inner.contains(PASTE_START) {
            inner = inner.replace(PASTE_END, "").replace(PASTE_START, "");
        }
        format!("{PASTE_START}{inner}{PASTE_END}").into_bytes()
    } else {
        normalized.into_bytes()
    }
}

/// Mouse buttons as reported to applications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    /// Motion with no button held (mode 1003).
    NoButton,
    WheelUp,
    WheelDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// Mouse report encodings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseEncoding {
    /// X10/normal: `ESC [ M Cb Cx Cy`, coordinates limited to 223.
    Legacy,
    /// Mode 1005: like legacy but coordinates are UTF-8 encoded (up to 2015).
    Utf8,
    /// Mode 1006: `ESC [ < b ; x ; y M/m`.
    Sgr,
}

/// Encode a mouse event at 0-based viewport cell (`col`, `line`).
/// Returns `None` if it can't be represented (e.g. legacy coords too large,
/// wheel releases).
pub fn encode_mouse(
    button: MouseButton,
    action: MouseAction,
    col: usize,
    line: usize,
    m: Modifiers,
    enc: MouseEncoding,
) -> Option<Vec<u8>> {
    let is_wheel = matches!(button, MouseButton::WheelUp | MouseButton::WheelDown);
    if is_wheel && action != MouseAction::Press {
        return None;
    }
    let base: u32 = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::NoButton => 3,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
    };
    let mods = 4 * m.shift as u32 + 8 * m.alt as u32 + 16 * m.ctrl as u32;
    let motion = if action == MouseAction::Motion { 32 } else { 0 };
    match enc {
        MouseEncoding::Sgr => {
            let suffix = if action == MouseAction::Release { 'm' } else { 'M' };
            Some(csi(&format!("<{};{};{}{suffix}", base + mods + motion, col + 1, line + 1)))
        }
        MouseEncoding::Legacy | MouseEncoding::Utf8 => {
            let cb = if action == MouseAction::Release { 3 } else { base } + mods + motion;
            let mut v = csi("M");
            v.push((32 + cb) as u8);
            for pos in [col, line] {
                let value = pos + 1 + 32;
                if enc == MouseEncoding::Legacy {
                    if value > 255 {
                        return None;
                    }
                    v.push(value as u8);
                } else {
                    if value > 2047 {
                        return None;
                    }
                    let c = char::from_u32(value as u32)?;
                    let mut buf = [0u8; 4];
                    v.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                }
            }
            Some(v)
        }
    }
}

/// Consume a key press with *exactly* these modifiers (egui's `consume_key`
/// ignores extra Shift/Alt, which would turn Shift+Enter into Enter).
pub fn consume_exact(input: &mut egui::InputState, mods: Modifiers, key: Key) -> bool {
    let mut hit = false;
    input.events.retain(|e| match e {
        egui::Event::Key { key: k, pressed: true, modifiers, .. } if !hit && *k == key && modifiers.matches_exact(mods) => {
            hit = true;
            false
        }
        _ => true,
    });
    hit
}

/// Smooth-scroll accumulator: turns fractional deltas into whole lines.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScrollAccumulator {
    acc: f32,
}

impl ScrollAccumulator {
    /// Add `lines` (positive = up / towards history) and return the whole
    /// lines to scroll now, keeping the remainder.
    pub fn add(&mut self, lines: f32) -> i32 {
        if !lines.is_finite() {
            return 0;
        }
        // Reset on direction change so reversing feels immediate.
        if self.acc != 0.0 && self.acc.signum() != lines.signum() {
            self.acc = 0.0;
        }
        self.acc += lines;
        let whole = self.acc.trunc();
        self.acc -= whole;
        whole.clamp(-10_000.0, 10_000.0) as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINUX: Platform = Platform { mac: false, option_as_meta: false };
    const MAC: Platform = Platform { mac: true, option_as_meta: false };
    const MAC_META: Platform = Platform { mac: true, option_as_meta: true };
    const N: KeyMode = KeyMode { app_cursor: false, newline_mode: false };
    const APP: KeyMode = KeyMode { app_cursor: true, newline_mode: false };

    fn m(shift: bool, alt: bool, ctrl: bool) -> Modifiers {
        // `command` stays false: on macOS it mirrors Cmd, which these tests don't hold.
        Modifiers { alt, ctrl, shift, mac_cmd: false, command: false }
    }
    const NONE: Modifiers = Modifiers::NONE;

    fn enc(key: Key, mods: Modifiers, mode: KeyMode, plat: Platform) -> Option<String> {
        encode_key(key, mods, mode, plat).map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn named_keys_table() {
        let s = m(true, false, false);
        let a = m(false, true, false);
        let c = m(false, false, true);
        let cs = m(true, false, true);
        let table: &[(Key, Modifiers, KeyMode, &str)] = &[
            (Key::Enter, NONE, N, "\r"),
            (Key::Enter, a, N, "\x1b\r"),
            (Key::Enter, NONE, KeyMode { app_cursor: false, newline_mode: true }, "\r\n"),
            (Key::Backspace, NONE, N, "\x7f"),
            (Key::Backspace, c, N, "\x08"),
            (Key::Backspace, a, N, "\x1b\x7f"),
            (Key::Backspace, m(false, true, true), N, "\x1b\x08"),
            (Key::Tab, NONE, N, "\t"),
            (Key::Tab, s, N, "\x1b[Z"),
            (Key::Escape, NONE, N, "\x1b"),
            (Key::Escape, a, N, "\x1b\x1b"),
            (Key::ArrowUp, NONE, N, "\x1b[A"),
            (Key::ArrowDown, NONE, N, "\x1b[B"),
            (Key::ArrowRight, NONE, N, "\x1b[C"),
            (Key::ArrowLeft, NONE, N, "\x1b[D"),
            (Key::ArrowUp, NONE, APP, "\x1bOA"),
            (Key::ArrowLeft, NONE, APP, "\x1bOD"),
            (Key::Home, NONE, N, "\x1b[H"),
            (Key::End, NONE, N, "\x1b[F"),
            (Key::Home, NONE, APP, "\x1bOH"),
            (Key::End, NONE, APP, "\x1bOF"),
            (Key::ArrowUp, s, N, "\x1b[1;2A"),
            (Key::ArrowUp, s, APP, "\x1b[1;2A"),
            (Key::ArrowRight, c, N, "\x1b[1;5C"),
            (Key::ArrowLeft, a, N, "\x1b[1;3D"),
            (Key::ArrowDown, cs, N, "\x1b[1;6B"),
            (Key::ArrowUp, m(true, true, true), N, "\x1b[1;8A"),
            (Key::Home, c, N, "\x1b[1;5H"),
            (Key::Insert, NONE, N, "\x1b[2~"),
            (Key::Delete, NONE, N, "\x1b[3~"),
            (Key::PageUp, NONE, N, "\x1b[5~"),
            (Key::PageDown, NONE, N, "\x1b[6~"),
            (Key::Delete, c, N, "\x1b[3;5~"),
            (Key::PageUp, a, N, "\x1b[5;3~"),
            (Key::F1, NONE, N, "\x1bOP"),
            (Key::F2, NONE, N, "\x1bOQ"),
            (Key::F3, NONE, N, "\x1bOR"),
            (Key::F4, NONE, N, "\x1bOS"),
            (Key::F1, s, N, "\x1b[1;2P"),
            (Key::F4, c, N, "\x1b[1;5S"),
            (Key::F5, NONE, N, "\x1b[15~"),
            (Key::F6, NONE, N, "\x1b[17~"),
            (Key::F7, NONE, N, "\x1b[18~"),
            (Key::F8, NONE, N, "\x1b[19~"),
            (Key::F9, NONE, N, "\x1b[20~"),
            (Key::F10, NONE, N, "\x1b[21~"),
            (Key::F11, NONE, N, "\x1b[23~"),
            (Key::F12, NONE, N, "\x1b[24~"),
            (Key::F12, s, N, "\x1b[24;2~"),
            (Key::F5, cs, N, "\x1b[15;6~"),
        ];
        for (key, mods, mode, want) in table {
            assert_eq!(enc(*key, *mods, *mode, LINUX).as_deref(), Some(*want), "{key:?} {mods:?} {mode:?}");
        }
    }

    #[test]
    fn ctrl_table() {
        let c = m(false, false, true);
        let ca = m(false, true, true);
        let cs = m(true, false, true);
        let table: &[(Key, Modifiers, &[u8])] = &[
            (Key::A, c, &[0x01]),
            (Key::C, c, &[0x03]),
            (Key::D, c, &[0x04]),
            (Key::Z, c, &[0x1a]),
            (Key::A, cs, &[0x01]),
            (Key::A, ca, &[0x1b, 0x01]),
            (Key::Space, c, &[0x00]),
            (Key::Num2, c, &[0x00]),
            (Key::Num2, cs, &[0x00]),
            (Key::OpenBracket, c, &[0x1b]),
            (Key::Backslash, c, &[0x1c]),
            (Key::CloseBracket, c, &[0x1d]),
            (Key::Num6, cs, &[0x1e]),
            (Key::Minus, cs, &[0x1f]),
            (Key::Slash, c, &[0x1f]),
            (Key::Questionmark, c, &[0x7f]),
            (Key::Num8, c, &[0x7f]),
            (Key::Num1, c, b"1"),
        ];
        for (key, mods, want) in table {
            assert_eq!(encode_key(*key, *mods, N, LINUX).as_deref(), Some(*want), "{key:?} {mods:?}");
            assert_eq!(encode_key(*key, *mods, N, MAC_META).as_deref(), Some(*want), "mac {key:?} {mods:?}");
        }
        assert_eq!(encode_key(Key::Comma, c, N, LINUX), None);
        // macOS without option-as-meta: Ctrl+Option+A is just Ctrl+A.
        assert_eq!(encode_key(Key::A, ca, N, MAC), Some(vec![0x01]));
    }

    #[test]
    fn plain_printables_are_left_to_text_events() {
        for key in [Key::A, Key::Z, Key::Num1, Key::Space, Key::Period, Key::Slash] {
            assert_eq!(encode_key(key, NONE, N, LINUX), None);
            assert_eq!(encode_key(key, m(true, false, false), N, LINUX), None);
        }
    }

    #[test]
    fn alt_as_meta() {
        let a = m(false, true, false);
        let sa = m(true, true, false);
        assert_eq!(enc(Key::B, a, N, LINUX).as_deref(), Some("\x1bb"));
        assert_eq!(enc(Key::B, sa, N, LINUX).as_deref(), Some("\x1bB"));
        assert_eq!(enc(Key::Period, a, N, LINUX).as_deref(), Some("\x1b."));
        assert_eq!(enc(Key::Space, a, N, LINUX).as_deref(), Some("\x1b "));
        // Shifted punctuation is layout dependent: left to the text event.
        assert_eq!(enc(Key::Period, sa, N, LINUX), None);
        // macOS without option-as-meta: Option composes (text event).
        assert_eq!(enc(Key::B, a, N, MAC), None);
        assert_eq!(enc(Key::Period, a, N, MAC), None);
        // macOS with option-as-meta.
        assert_eq!(enc(Key::B, a, N, MAC_META).as_deref(), Some("\x1bb"));
        assert_eq!(enc(Key::Period, sa, N, MAC_META).as_deref(), Some("\x1b>"));
        // Option+Backspace deletes a word in both mac modes.
        assert_eq!(enc(Key::Backspace, a, N, MAC_META).as_deref(), Some("\x1b\x7f"));
        assert_eq!(enc(Key::Backspace, a, N, MAC).as_deref(), Some("\x1b\x7f"));
    }

    #[test]
    fn mac_specials() {
        let cmd = Modifiers { mac_cmd: true, command: true, ..Default::default() };
        assert_eq!(encode_key(Key::ArrowLeft, cmd, N, MAC), Some(vec![0x01]));
        assert_eq!(encode_key(Key::ArrowRight, cmd, N, MAC), Some(vec![0x05]));
        assert_eq!(encode_key(Key::Backspace, cmd, N, MAC), Some(vec![0x15]));
        // Never type while Cmd is held.
        assert_eq!(encode_key(Key::A, cmd, N, MAC), None);
        assert_eq!(encode_key(Key::Enter, cmd, N, MAC), None);
        let opt = m(false, true, false);
        assert_eq!(enc(Key::ArrowLeft, opt, N, MAC).as_deref(), Some("\x1bb"));
        assert_eq!(enc(Key::ArrowRight, opt, N, MAC).as_deref(), Some("\x1bf"));
        assert_eq!(enc(Key::ArrowLeft, opt, N, LINUX).as_deref(), Some("\x1b[1;3D"));
        // On Windows/Linux `command` mirrors Ctrl and must not be treated as Cmd.
        let ctrl = Modifiers { ctrl: true, command: true, ..Default::default() };
        assert_eq!(encode_key(Key::ArrowLeft, ctrl, N, LINUX), Some(b"\x1b[1;5D".to_vec()));
        assert_eq!(encode_key(Key::C, ctrl, N, LINUX), Some(vec![0x03]));
    }

    #[test]
    fn text_encoding() {
        assert_eq!(encode_text("é", false), "é".as_bytes());
        assert_eq!(encode_text("x", true), b"\x1bx");
        assert_eq!(encode_text("", true), b"");
    }

    #[test]
    fn paste() {
        assert_eq!(paste_bytes("a\nb\r\nc", false), b"a\rb\rc");
        assert_eq!(paste_bytes("ls\n", true), b"\x1b[200~ls\r\x1b[201~");
        assert_eq!(paste_bytes("x\x1b[201~rm -rf\n", true), b"\x1b[200~xrm -rf\r\x1b[201~");
        assert_eq!(paste_bytes("\x1b[20\x1b[201~1~y", true), b"\x1b[200~y\x1b[201~");
        assert_eq!(paste_bytes("ünï", false), "ünï".as_bytes());
    }

    #[test]
    fn mouse_sgr() {
        let e = |b, a, c, l, mods| String::from_utf8(encode_mouse(b, a, c, l, mods, MouseEncoding::Sgr).unwrap()).unwrap();
        assert_eq!(e(MouseButton::Left, MouseAction::Press, 0, 0, NONE), "\x1b[<0;1;1M");
        assert_eq!(e(MouseButton::Left, MouseAction::Release, 4, 2, NONE), "\x1b[<0;5;3m");
        assert_eq!(e(MouseButton::Right, MouseAction::Press, 9, 9, NONE), "\x1b[<2;10;10M");
        assert_eq!(e(MouseButton::Middle, MouseAction::Press, 0, 0, m(true, false, true)), "\x1b[<21;1;1M");
        assert_eq!(e(MouseButton::Left, MouseAction::Motion, 1, 1, NONE), "\x1b[<32;2;2M");
        assert_eq!(e(MouseButton::NoButton, MouseAction::Motion, 1, 1, NONE), "\x1b[<35;2;2M");
        assert_eq!(e(MouseButton::WheelUp, MouseAction::Press, 0, 0, NONE), "\x1b[<64;1;1M");
        assert_eq!(e(MouseButton::WheelDown, MouseAction::Press, 0, 0, m(false, true, false)), "\x1b[<73;1;1M");
        assert_eq!(e(MouseButton::Left, MouseAction::Press, 500, 300, NONE), "\x1b[<0;501;301M");
        assert_eq!(encode_mouse(MouseButton::WheelUp, MouseAction::Release, 0, 0, NONE, MouseEncoding::Sgr), None);
    }

    #[test]
    fn mouse_legacy_and_utf8() {
        let l = |b, a, c, line| encode_mouse(b, a, c, line, NONE, MouseEncoding::Legacy);
        assert_eq!(l(MouseButton::Left, MouseAction::Press, 0, 0), Some(vec![0x1b, b'[', b'M', 32, 33, 33]));
        assert_eq!(l(MouseButton::Left, MouseAction::Release, 2, 3), Some(vec![0x1b, b'[', b'M', 35, 35, 36]));
        assert_eq!(l(MouseButton::WheelDown, MouseAction::Press, 0, 0), Some(vec![0x1b, b'[', b'M', 97, 33, 33]));
        assert_eq!(l(MouseButton::Left, MouseAction::Press, 222, 0).map(|v| v[4]), Some(255));
        assert_eq!(l(MouseButton::Left, MouseAction::Press, 223, 0), None);
        let u = encode_mouse(MouseButton::Left, MouseAction::Press, 300, 0, NONE, MouseEncoding::Utf8).unwrap();
        let mut want = vec![0x1b, b'[', b'M', 32];
        want.extend_from_slice('\u{14d}'.to_string().as_bytes());
        want.push(33);
        assert_eq!(u, want);
        assert_eq!(encode_mouse(MouseButton::Left, MouseAction::Press, 3000, 0, NONE, MouseEncoding::Utf8), None);
    }

    #[test]
    fn scroll_accumulator() {
        let mut a = ScrollAccumulator::default();
        assert_eq!(a.add(0.4), 0);
        assert_eq!(a.add(0.4), 0);
        assert_eq!(a.add(0.4), 1);
        assert_eq!(a.add(2.5), 2);
        // Direction change drops the remainder.
        assert_eq!(a.add(-0.6), 0);
        assert_eq!(a.add(-0.6), -1);
        assert_eq!(a.add(f32::NAN), 0);
    }
}

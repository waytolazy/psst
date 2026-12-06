//! Quoting of file-system paths for pasting into a shell's command line
//! (drag and drop onto a terminal, "copy path as argument", …).

use super::wsl::windows_to_wsl_path;
use super::ShellKind;
use std::borrow::Cow;
use std::path::Path;

/// Quote `path` so that typing the result into a `kind` shell yields exactly
/// that path as one argument. Paths made only of unremarkable characters are
/// returned unquoted. For WSL the path is first translated to the Linux side
/// (`C:\Users\x` → `/mnt/c/Users/x`).
pub fn quote_path(path: &Path, kind: ShellKind) -> String {
    let text = path.to_string_lossy();
    match kind {
        ShellKind::Bash | ShellKind::Zsh => {
            let bytes = os_bytes(path);
            let exotic =
                std::str::from_utf8(&bytes).map_or(true, |s| s.chars().any(char::is_control));
            if exotic {
                ansi_c(&bytes)
            } else {
                posix(&text)
            }
        }
        ShellKind::Sh | ShellKind::Other => posix(&text),
        ShellKind::Wsl => posix(&windows_to_wsl_path(&text)),
        ShellKind::Fish => fish(&text),
        ShellKind::Pwsh | ShellKind::PowerShell => powershell(&text),
        ShellKind::Cmd => cmd(&text),
        ShellKind::Nu => nu(&text),
    }
}

/// The path's bytes as the OS stores them (lossy UTF-8 where the OS doesn't
/// use bytes).
fn os_bytes(path: &Path) -> Cow<'_, [u8]> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Cow::Borrowed(path.as_os_str().as_bytes())
    }
    #[cfg(not(unix))]
    {
        match path.to_string_lossy() {
            Cow::Borrowed(s) => Cow::Borrowed(s.as_bytes()),
            Cow::Owned(s) => Cow::Owned(s.into_bytes()),
        }
    }
}

/// A relative path starting with `-` would be taken for an option, which no
/// amount of quoting prevents; anchor it to the current directory instead.
fn dash_safe(text: &str) -> Cow<'_, str> {
    if text.starts_with('-') {
        Cow::Owned(format!("./{text}"))
    } else {
        Cow::Borrowed(text)
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
}

/// Whether `text` can be typed as-is into a POSIX-like shell (or fish).
fn posix_plain(text: &str) -> bool {
    let chars_ok = text
        .chars()
        .all(|c| is_word(c) || matches!(c, '/' | ':' | '@' | '%' | '+' | '=' | ','));
    // `name=value` in command position is an assignment and zsh expands a
    // leading `=cmd`; `%self` / `%1` are process and job references.
    let assignment_like = text.find('=').is_some_and(|i| !text[..i].contains('/'));
    !text.is_empty() && chars_ok && !assignment_like && !text.starts_with('%')
}

/// Single quotes; an embedded `'` becomes `'\''`.
fn posix(text: &str) -> String {
    let text = dash_safe(text);
    if posix_plain(&text) {
        return text.into_owned();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Bash/zsh `$'…'` quoting, used when a path contains control characters or
/// bytes that are not valid UTF-8 (which plain quotes could not carry through
/// a paste intact).
fn ansi_c(bytes: &[u8]) -> String {
    let mut out = String::from("$'");
    if bytes.first() == Some(&b'-') {
        out.push_str("./");
    }
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\\' => out.push_str(r"\\"),
                '\'' => out.push_str(r"\'"),
                '\n' => out.push_str(r"\n"),
                '\r' => out.push_str(r"\r"),
                '\t' => out.push_str(r"\t"),
                c if c.is_control() => {
                    let mut utf8 = [0; 4];
                    for b in c.encode_utf8(&mut utf8).bytes() {
                        out.push_str(&format!(r"\x{b:02x}"));
                    }
                }
                c => out.push(c),
            }
        }
        for b in chunk.invalid() {
            out.push_str(&format!(r"\x{b:02x}"));
        }
    }
    out.push('\'');
    out
}

/// fish: single quotes, where only `\` and `'` are special.
fn fish(text: &str) -> String {
    let text = dash_safe(text);
    if posix_plain(&text) {
        return text.into_owned();
    }
    format!("'{}'", text.replace('\\', r"\\").replace('\'', r"\'"))
}

/// PowerShell: single quotes with `''`. PowerShell also accepts the
/// typographic quotes U+2018–U+201B as single quotes, so those are doubled
/// as well.
fn powershell(text: &str) -> String {
    let text = dash_safe(text);
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| is_word(c) || matches!(c, '/' | '\\' | ':' | '+' | '='));
    if plain {
        return text.into_owned();
    }
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for c in text.chars() {
        out.push(c);
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// cmd.exe: double quotes. `"` cannot occur in Windows file names; it is
/// doubled, which is the closest cmd has to an escape. When the path has a
/// `%…%` pair, each `%` is moved outside the quotes as `^%` so that no
/// variable name can form and expand.
fn cmd(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| is_word(c) || matches!(c, '\\' | ':' | '@' | '+'));
    if plain {
        return text.to_string();
    }
    let text = text.replace('"', "\"\"");
    let text = if text.matches('%').count() >= 2 {
        text.replace('%', "\"^%\"")
    } else {
        text
    };
    format!("\"{text}\"")
}

/// Nushell: backticks (a raw string that still works in command position)
/// unless the path has a backtick or characters nu would glob/expand inside
/// one, in which case an escaped double-quoted string is used.
fn nu(text: &str) -> String {
    let text = dash_safe(text);
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| is_word(c) || matches!(c, '/' | '\\' | ':' | '+'));
    if plain {
        return text.into_owned();
    }
    let raw_ok = !text.is_empty()
        && !text.starts_with('~')
        && !text
            .chars()
            .any(|c| matches!(c, '`' | '*' | '?' | '[' | ']') || c.is_control());
    if raw_ok {
        return format!("`{text}`");
    }
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str(r"\\"),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            c if c.is_control() => out.push_str(&format!(r"\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ShellKind::*;

    fn q(path: &str, kind: ShellKind) -> String {
        quote_path(Path::new(path), kind)
    }

    const ALL: [ShellKind; 10] = [Zsh, Bash, Fish, Pwsh, PowerShell, Cmd, Nu, Sh, Wsl, Other];

    #[test]
    fn plain_paths_stay_unquoted() {
        for kind in [Zsh, Bash, Fish, Sh, Other, Wsl] {
            for p in [
                "/usr/local/bin",
                "src/main.rs",
                "a_b-c.d",
                "/a/b=c",
                "/x/y@2x,+1%.png",
                "user@host:/path",
            ] {
                assert_eq!(q(p, kind), p, "{kind:?}");
            }
        }
        assert_eq!(q("C:/Users/me", Bash), "C:/Users/me");
        for kind in [Pwsh, PowerShell] {
            for p in [
                r"C:\Users\me\file.txt",
                "/usr/local/bin",
                "src/main.rs",
                "a+b=c",
            ] {
                assert_eq!(q(p, kind), p, "{kind:?}");
            }
        }
        for p in [
            r"C:\Users\me\file.txt",
            r"..\src\main.rs",
            "a_b-c.d",
            "user@host",
        ] {
            assert_eq!(q(p, Cmd), p);
        }
        for p in [r"C:\Users\me\file.txt", "/usr/local/bin", "src/main.rs"] {
            assert_eq!(q(p, Nu), p);
        }
    }

    #[test]
    fn posix_shells() {
        for kind in [Zsh, Bash, Sh, Other] {
            assert_eq!(q("/my docs/a b.txt", kind), "'/my docs/a b.txt'");
            assert_eq!(q("it's", kind), r"'it'\''s'");
            assert_eq!(q("''", kind), r"''\'''\'''");
            assert_eq!(q(r"C:\Users\me", kind), r"'C:\Users\me'");
            assert_eq!(
                q("/a/$HOME/`x`/\"q\"/!h/*?[1]", kind),
                "'/a/$HOME/`x`/\"q\"/!h/*?[1]'"
            );
            assert_eq!(q("~/x", kind), "'~/x'");
            assert_eq!(q("/tmp/日本語/é", kind), "'/tmp/日本語/é'");
            assert_eq!(q("/tmp/a;b&c|d<e>f(g)#h", kind), "'/tmp/a;b&c|d<e>f(g)#h'");
            assert_eq!(q("", kind), "''");
            // Would be an assignment / `=cmd` expansion / job spec if unquoted.
            assert_eq!(q("FOO=bar", kind), "'FOO=bar'");
            assert_eq!(q("=ls", kind), "'=ls'");
            assert_eq!(q("%1", kind), "'%1'");
            // Would be an option.
            assert_eq!(q("-rf", kind), "./-rf");
            assert_eq!(q("-n file", kind), "'./-n file'");
            assert_eq!(q("/-rf", kind), "/-rf");
        }
    }

    #[test]
    fn bash_and_zsh_use_ansi_c_quotes_for_control_characters() {
        for kind in [Zsh, Bash] {
            assert_eq!(q("/tmp/a\nb", kind), r"$'/tmp/a\nb'");
            assert_eq!(q("a\tb\rc\x1bd\x7f", kind), r"$'a\tb\rc\x1bd\x7f'");
            assert_eq!(q("it's\n\\", kind), r"$'it\'s\n\\'");
            assert_eq!(q("-x\ny", kind), r"$'./-x\ny'");
            assert_eq!(q("é\u{85}", kind), r"$'é\xc2\x85'");
        }
        // sh has no $'…'; a quoted literal newline is still correct there.
        assert_eq!(q("/tmp/a\nb", Sh), "'/tmp/a\nb'");
    }

    #[cfg(unix)]
    #[test]
    fn bash_and_zsh_keep_non_utf8_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff\xfe it's"));
        assert_eq!(quote_path(path, Bash), r"$'/tmp/\xff\xfe it\'s'");
        assert_eq!(quote_path(path, Zsh), r"$'/tmp/\xff\xfe it\'s'");
        // Others fall back to a lossy rendering rather than failing.
        assert_eq!(quote_path(path, Fish), "'/tmp/\u{fffd}\u{fffd} it\\'s'");
    }

    #[test]
    fn fish_shell() {
        assert_eq!(q("/my docs/a b.txt", Fish), "'/my docs/a b.txt'");
        assert_eq!(q("it's", Fish), r"'it\'s'");
        assert_eq!(q(r"back\slash 'q'", Fish), r"'back\\slash \'q\''");
        assert_eq!(q("/a/$HOME/(x)/*", Fish), "'/a/$HOME/(x)/*'");
        assert_eq!(q("/tmp/日本語", Fish), "'/tmp/日本語'");
        assert_eq!(q("%self", Fish), "'%self'");
        assert_eq!(q("a=b", Fish), "'a=b'");
        assert_eq!(q("-x", Fish), "./-x");
        assert_eq!(q("", Fish), "''");
    }

    #[test]
    fn powershell_shells() {
        for kind in [Pwsh, PowerShell] {
            assert_eq!(q(r"C:\Program Files\x", kind), r"'C:\Program Files\x'");
            assert_eq!(q("it's", kind), "'it''s'");
            assert_eq!(
                q("it\u{2019}s \u{2018}q\u{201a}\u{201b}", kind),
                "'it\u{2019}\u{2019}s \u{2018}\u{2018}q\u{201a}\u{201a}\u{201b}\u{201b}'"
            );
            assert_eq!(q(r"C:\a\$env:X\`n\(x)", kind), r"'C:\a\$env:X\`n\(x)'");
            assert_eq!(q("a,b", kind), "'a,b'");
            assert_eq!(q("@args", kind), "'@args'");
            assert_eq!(q("50%", kind), "'50%'");
            assert_eq!(q("/tmp/日本語", kind), "'/tmp/日本語'");
            assert_eq!(q("-Verbose", kind), "./-Verbose");
            assert_eq!(q("", kind), "''");
        }
    }

    #[test]
    fn cmd_shell() {
        assert_eq!(q(r"C:\Program Files\x", Cmd), r#""C:\Program Files\x""#);
        assert_eq!(q(r"C:\a&b\c^d\(e)", Cmd), r#""C:\a&b\c^d\(e)""#);
        assert_eq!(q("C:/Users/me", Cmd), r#""C:/Users/me""#);
        assert_eq!(q(r"C:\a,b;c=d", Cmd), r#""C:\a,b;c=d""#);
        assert_eq!(q(r"C:\日本語\é", Cmd), r#""C:\日本語\é""#);
        assert_eq!(q(r"C:\it's", Cmd), r#""C:\it's""#);
        assert_eq!(q("a\"b", Cmd), r#""a""b""#);
        assert_eq!(q(r"C:\100% done", Cmd), r#""C:\100% done""#);
        assert_eq!(q(r"C:\%TEMP%\x", Cmd), r#""C:\"^%"TEMP"^%"\x""#);
        assert_eq!(q("", Cmd), r#""""#);
    }

    #[test]
    fn nu_shell() {
        assert_eq!(q("/my docs/a b.txt", Nu), "`/my docs/a b.txt`");
        assert_eq!(q(r"C:\Program Files\x", Nu), r"`C:\Program Files\x`");
        assert_eq!(q("it's \"q\" $x (y)", Nu), "`it's \"q\" $x (y)`");
        assert_eq!(q("/tmp/日本語 x", Nu), "`/tmp/日本語 x`");
        // Backticks would glob / expand these, so they need a real string.
        assert_eq!(q("/tmp/*.rs", Nu), "\"/tmp/*.rs\"");
        assert_eq!(q("what?", Nu), "\"what?\"");
        assert_eq!(q("a[1]", Nu), "\"a[1]\"");
        assert_eq!(q("~/x y", Nu), "\"~/x y\"");
        assert_eq!(q("tick`s", Nu), "\"tick`s\"");
        assert_eq!(q(r#"C:\a*\"q""#, Nu), r#""C:\\a*\\\"q\"""#);
        assert_eq!(q("a\nb\t\x01", Nu), r#""a\nb\t\u{1}""#);
        assert_eq!(q("-x", Nu), "./-x");
        assert_eq!(q("", Nu), "\"\"");
    }

    #[test]
    fn wsl_translates_windows_paths() {
        assert_eq!(q(r"C:\Users\x", Wsl), "/mnt/c/Users/x");
        assert_eq!(
            q(r"D:\My Docs\it's.txt", Wsl),
            r"'/mnt/d/My Docs/it'\''s.txt'"
        );
        assert_eq!(q(r"\\wsl$\Ubuntu\home\me\a b", Wsl), "'/home/me/a b'");
        assert_eq!(q("/already/posix", Wsl), "/already/posix");
    }

    /// Whatever the input, quoting must not panic and must produce one
    /// non-empty token.
    #[test]
    fn never_panics_or_returns_empty() {
        let nasty = [
            "",
            " ",
            "'",
            "\"",
            "\\",
            "`",
            "%",
            "%%",
            "-",
            "--",
            "=",
            "~",
            "\n",
            "\u{2019}",
            "a\u{0}b",
            "𝒳/🦀",
            "'\"'\"\\`$(){}[]<>|&;!#*?~^%",
        ];
        for kind in ALL {
            for p in nasty {
                assert!(!q(p, kind).is_empty(), "{kind:?} {p:?}");
            }
        }
    }
}

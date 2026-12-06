//! Windows Subsystem for Linux support: listing installed distributions and
//! translating Windows paths to their location inside a distribution.

/// Parse the output of `wsl.exe --list --quiet` into distribution names.
///
/// `wsl.exe` writes UTF-16LE (optionally with a BOM) unless `WSL_UTF8=1` is
/// set, in which case it writes UTF-8; lines end in `\r\n`. Anything that is
/// not a valid distribution name (WSL only allows `[A-Za-z0-9._-]`) is
/// dropped, which also discards the prose `wsl.exe` prints when WSL is not
/// installed. Docker's and Rancher's internal utility distributions are
/// skipped: they are not meant to be used interactively.
#[cfg(any(windows, test))]
pub(crate) fn parse_distro_list(output: &[u8]) -> Vec<String> {
    let text = decode_console_output(output);
    let mut names: Vec<String> = Vec::new();
    for line in text.lines() {
        let name = line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}' || c == '\0');
        let valid = !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        let internal = ["docker-desktop", "rancher-desktop"]
            .iter()
            .any(|prefix| name.to_ascii_lowercase().starts_with(prefix));
        if valid && !internal && !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            names.push(name.to_string());
        }
    }
    names
}

/// Decode bytes that are either UTF-16LE or UTF-8, with or without a BOM.
#[cfg(any(windows, test))]
fn decode_console_output(bytes: &[u8]) -> String {
    let utf16 = bytes.starts_with(&[0xff, 0xfe])
        || (!bytes.starts_with(&[0xef, 0xbb, 0xbf]) && bytes.contains(&0));
    if utf16 {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Run `command` and return its stdout if it exits successfully within
/// `timeout`. On timeout the process is killed. Never blocks longer than
/// `timeout` (plus scheduling noise), even if the child ignores its pipes.
#[cfg(any(windows, test))]
pub(crate) fn output_with_timeout(
    mut command: std::process::Command,
    timeout: std::time::Duration,
) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::Instant;

    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    // The reader ends when the child (and anything holding its stdout) exits
    // or is killed below, so the thread is never leaked for long.
    let reader = std::thread::Builder::new()
        .name("benchlab-shell-probe".into())
        .spawn(move || {
            let mut out = Vec::new();
            let ok = stdout.read_to_end(&mut out).is_ok();
            let _ = tx.send(ok.then_some(out));
        });
    if reader.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    let output = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
        .flatten();
    // stdout is closed (or we gave up): give the process the rest of the
    // budget to exit, then make sure it is gone and reaped.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    output.filter(|_| status.is_some_and(|s| s.success()))
}

/// Names of the installed WSL distributions; empty on any failure (WSL not
/// installed, `wsl.exe` hanging, …). Blocks for at most `timeout`.
#[cfg(windows)]
pub(crate) fn list_distros(timeout: std::time::Duration) -> Vec<String> {
    let Some(wsl) = wsl_exe() else {
        return Vec::new();
    };
    let mut command = crate::util::command(wsl);
    command.args(["--list", "--quiet"]);
    output_with_timeout(command, timeout)
        .map(|out| parse_distro_list(&out))
        .unwrap_or_default()
}

/// Location of `wsl.exe`, if present.
#[cfg(windows)]
pub(crate) fn wsl_exe() -> Option<std::path::PathBuf> {
    let system = std::env::var_os("SystemRoot")
        .map(|root| {
            std::path::PathBuf::from(root)
                .join("System32")
                .join("wsl.exe")
        })
        .filter(|p| p.is_file());
    system.or_else(|| which::which("wsl.exe").ok())
}

/// Translate a Windows path to how a WSL distribution sees it:
/// `C:\Users\x` → `/mnt/c/Users/x`, `\\wsl$\Distro\home\x` → `/home/x`.
/// Paths that already look POSIX are returned unchanged.
pub(crate) fn windows_to_wsl_path(path: &str) -> String {
    // Verbatim prefixes: \\?\C:\x and \\?\UNC\server\share.
    let (path, verbatim_unc) = match path.strip_prefix(r"\\?\") {
        Some(rest) => match strip_prefix_ignore_case(rest, r"UNC\") {
            Some(unc) => (unc, true),
            None => (rest, false),
        },
        None => (path, false),
    };
    let bytes = path.as_bytes();
    let is_sep = |b: u8| b == b'\\' || b == b'/';

    // Drive paths.
    if !verbatim_unc
        && bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes.get(2).is_none_or(|&b| is_sep(b))
    {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = path[2..].replace('\\', "/");
        let rest = if rest == "/" { "" } else { &rest };
        return format!("/mnt/{drive}{rest}");
    }

    // UNC paths, including the \\wsl$ and \\wsl.localhost shares that expose
    // a distribution's own file system.
    let unc = if verbatim_unc {
        Some(path)
    } else if bytes.len() > 2 && is_sep(bytes[0]) && is_sep(bytes[1]) && path.contains('\\') {
        Some(&path[2..])
    } else {
        None
    };
    if let Some(unc) = unc {
        let mut parts = unc.split(['\\', '/']);
        let server = parts.next().unwrap_or_default();
        if server.eq_ignore_ascii_case("wsl$") || server.eq_ignore_ascii_case("wsl.localhost") {
            let _distro = parts.next();
            let inner: Vec<&str> = parts.filter(|p| !p.is_empty()).collect();
            return format!("/{}", inner.join("/"));
        }
        return format!("//{}", unc.replace('\\', "/"));
    }

    if path.starts_with('/') {
        path.to_string()
    } else {
        // A relative Windows path.
        path.replace('\\', "/")
    }
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16le(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn distro_list_utf16() {
        let plain = utf16le("Ubuntu\r\nDebian\r\nUbuntu-22.04\r\n");
        assert_eq!(
            parse_distro_list(&plain),
            ["Ubuntu", "Debian", "Ubuntu-22.04"]
        );

        // Exact bytes: BOM + "Ubuntu\r\n" + "kali-linux\r\n".
        let fixture: &[u8] = &[
            0xff, 0xfe, b'U', 0, b'b', 0, b'u', 0, b'n', 0, b't', 0, b'u', 0, b'\r', 0, b'\n', 0,
            b'k', 0, b'a', 0, b'l', 0, b'i', 0, b'-', 0, b'l', 0, b'i', 0, b'n', 0, b'u', 0, b'x',
            0, b'\r', 0, b'\n', 0,
        ];
        assert_eq!(parse_distro_list(fixture), ["Ubuntu", "kali-linux"]);

        // No trailing newline, stray NULs, blank lines, LF-only endings.
        let messy = utf16le("\u{feff}Ubuntu\r\n\r\n\0\r\nArch\nopenSUSE-Leap-15.5");
        assert_eq!(
            parse_distro_list(&messy),
            ["Ubuntu", "Arch", "openSUSE-Leap-15.5"]
        );

        // An odd trailing byte (truncated read) is ignored.
        let mut truncated = utf16le("Ubuntu\r\nDebian");
        truncated.push(b'x');
        assert_eq!(parse_distro_list(&truncated), ["Ubuntu", "Debian"]);
    }

    #[test]
    fn distro_list_utf8() {
        assert_eq!(
            parse_distro_list(b"Ubuntu\r\nDebian\r\n"),
            ["Ubuntu", "Debian"]
        );
        assert_eq!(
            parse_distro_list(b"\xef\xbb\xbfUbuntu\nAlpine"),
            ["Ubuntu", "Alpine"]
        );
        assert_eq!(parse_distro_list(b""), Vec::<String>::new());
        assert_eq!(parse_distro_list(b"\r\n\r\n"), Vec::<String>::new());
    }

    #[test]
    fn distro_list_filters() {
        // Utility distros and duplicates.
        let out = utf16le(
            "docker-desktop\r\nUbuntu\r\ndocker-desktop-data\r\nrancher-desktop-data\r\nubuntu\r\n",
        );
        assert_eq!(parse_distro_list(&out), ["Ubuntu"]);

        // The message printed when no distribution is installed.
        let msg = utf16le(
            "Windows Subsystem for Linux has no installed distributions.\r\n\
             Use 'wsl.exe --list --online' to list available distributions\r\n\
             and 'wsl.exe --install <Distro>' to install.\r\n",
        );
        assert_eq!(parse_distro_list(&msg), Vec::<String>::new());

        // Localised prose and invalid bytes.
        let localized = utf16le(
            "Für das Windows-Subsystem für Linux wurden keine Distributionen installiert.\r\n",
        );
        assert_eq!(parse_distro_list(&localized), Vec::<String>::new());
        assert_eq!(
            parse_distro_list(&[0xff, 0xfe, 0x00, 0xd8, 0x41, 0x00]),
            Vec::<String>::new()
        );
        assert_eq!(parse_distro_list(&[0xff, 0xff, 0xff]), Vec::<String>::new());
        let long = "x".repeat(65);
        assert_eq!(parse_distro_list(long.as_bytes()), Vec::<String>::new());
    }

    #[test]
    fn wsl_paths() {
        assert_eq!(windows_to_wsl_path(r"C:\Users\x"), "/mnt/c/Users/x");
        assert_eq!(
            windows_to_wsl_path(r"c:\Users\x y\é.txt"),
            "/mnt/c/Users/x y/é.txt"
        );
        assert_eq!(windows_to_wsl_path("D:/data/file"), "/mnt/d/data/file");
        assert_eq!(windows_to_wsl_path(r"C:\"), "/mnt/c");
        assert_eq!(windows_to_wsl_path("C:"), "/mnt/c");
        assert_eq!(windows_to_wsl_path(r"C:\dir\"), "/mnt/c/dir/");
        assert_eq!(windows_to_wsl_path(r"\\?\C:\Users\x"), "/mnt/c/Users/x");
        assert_eq!(windows_to_wsl_path(r"\\wsl$\Ubuntu\home\me"), "/home/me");
        assert_eq!(
            windows_to_wsl_path(r"\\wsl.localhost\Ubuntu-22.04\home\me\a b"),
            "/home/me/a b"
        );
        assert_eq!(windows_to_wsl_path(r"\\WSL$\Ubuntu"), "/");
        assert_eq!(windows_to_wsl_path(r"\\wsl$\Ubuntu\"), "/");
        assert_eq!(
            windows_to_wsl_path(r"\\server\share\dir"),
            "//server/share/dir"
        );
        assert_eq!(
            windows_to_wsl_path(r"\\?\UNC\server\share\dir"),
            "//server/share/dir"
        );
        assert_eq!(windows_to_wsl_path(r"\\?\UNC\wsl$\Debian\etc"), "/etc");
        // Already POSIX, relative, or not a drive.
        assert_eq!(windows_to_wsl_path("/home/me"), "/home/me");
        assert_eq!(windows_to_wsl_path("//double/slash"), "//double/slash");
        assert_eq!(windows_to_wsl_path("/"), "/");
        assert_eq!(windows_to_wsl_path(""), "");
        assert_eq!(windows_to_wsl_path(r"src\main.rs"), "src/main.rs");
        assert_eq!(windows_to_wsl_path("src/main.rs"), "src/main.rs");
        assert_eq!(windows_to_wsl_path("C:relative"), "C:relative");
        assert_eq!(windows_to_wsl_path("é:\\x"), "é:/x");
    }

    #[cfg(unix)]
    #[test]
    fn output_with_timeout_returns_stdout() {
        use std::time::Duration;
        let mut cmd = crate::util::command("sh");
        cmd.args(["-c", "printf 'hello\\nworld\\n'"]);
        assert_eq!(
            output_with_timeout(cmd, Duration::from_secs(10)).as_deref(),
            Some(&b"hello\nworld\n"[..])
        );

        // Non-zero exit and missing programs yield nothing.
        let mut cmd = crate::util::command("sh");
        cmd.args(["-c", "echo partial; exit 3"]);
        assert_eq!(output_with_timeout(cmd, Duration::from_secs(10)), None);
        let cmd = crate::util::command("/nonexistent/benchlab-no-such-program");
        assert_eq!(output_with_timeout(cmd, Duration::from_secs(10)), None);
    }

    #[cfg(unix)]
    #[test]
    fn output_with_timeout_kills_hung_processes() {
        use std::time::{Duration, Instant};
        // Hangs with stdout open.
        let start = Instant::now();
        let mut cmd = crate::util::command("sh");
        cmd.args(["-c", "echo started; exec sleep 30"]);
        assert_eq!(output_with_timeout(cmd, Duration::from_millis(300)), None);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "took {:?}",
            start.elapsed()
        );

        // Closes stdout but never exits.
        let start = Instant::now();
        let mut cmd = crate::util::command("sh");
        cmd.args(["-c", "echo done; exec >&- ; exec sleep 30"]);
        assert_eq!(output_with_timeout(cmd, Duration::from_millis(300)), None);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "took {:?}",
            start.elapsed()
        );
    }
}

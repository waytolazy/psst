//! Finding language server executables.
//!
//! A GUI app does not always inherit the `PATH` a terminal would have: on
//! macOS an app started from Finder gets little more than `/usr/bin:/bin`.
//! Servers are therefore looked up on the inherited `PATH` plus the usual
//! per-user tool directories, and, failing that, on the `PATH` of the user's
//! login shell. The server process is started with the same extended `PATH`
//! so it finds its own helpers (`node`, `cargo`, `go`, …).
//!
//! Everything here touches the filesystem or runs a process; call it from a
//! background thread only.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// A server command resolved to an executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resolved {
    /// Full path of the executable or script.
    pub(crate) program: PathBuf,
    /// `PATH` the server should be started with.
    pub(crate) search_path: OsString,
}

/// Locate `command` (a bare name, or a path that is taken relative to `cwd`).
/// On Windows this follows `PATHEXT`, so `foo` finds `foo.exe` or the
/// `foo.cmd` shim npm installs.
pub(crate) fn resolve(command: &str, cwd: &Path) -> Option<Resolved> {
    let command = command.trim();
    if command.is_empty() {
        return None;
    }
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let known = extend_path(&inherited, tool_dirs(dirs::home_dir().as_deref()));
    if let Some(found) = find(command, &known, cwd) {
        return Some(found);
    }
    #[cfg(unix)]
    if let Some(shell_path) = login_shell_path() {
        let full = extend_path(&known, std::env::split_paths(&shell_path));
        if full != known {
            return find(command, &full, cwd);
        }
    }
    None
}

fn find(command: &str, search_path: &OsStr, cwd: &Path) -> Option<Resolved> {
    let program = which::which_in(command, Some(search_path), cwd).ok()?;
    Some(Resolved {
        program,
        search_path: search_path.to_os_string(),
    })
}

/// `base` with every existing directory of `extra` appended that is not
/// already listed.
fn extend_path(base: &OsStr, extra: impl IntoIterator<Item = PathBuf>) -> OsString {
    let mut dirs: Vec<PathBuf> = std::env::split_paths(base)
        .filter(|d| !d.as_os_str().is_empty())
        .collect();
    let mut seen: HashSet<PathBuf> = dirs.iter().cloned().collect();
    for dir in extra {
        if !dir.as_os_str().is_empty() && !seen.contains(&dir) && dir.is_dir() {
            seen.insert(dir.clone());
            dirs.push(dir);
        }
    }
    // Joining only fails for a directory containing the separator itself.
    std::env::join_paths(dirs).unwrap_or_else(|_| base.to_os_string())
}

/// Where language servers and their toolchains commonly live.
fn tool_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home {
        let in_home: &[&str] = &[
            ".cargo/bin",
            ".local/bin",
            "go/bin",
            ".volta/bin",
            ".bun/bin",
            ".deno/bin",
            ".npm-global/bin",
            ".local/share/mise/shims",
            ".asdf/shims",
            ".nix-profile/bin",
            ".ghcup/bin",
            ".dotnet/tools",
            #[cfg(windows)]
            "scoop/shims",
            #[cfg(windows)]
            "AppData/Roaming/npm",
        ];
        dirs.extend(in_home.iter().map(|rel| {
            rel.split('/')
                .fold(home.to_path_buf(), |p, part| p.join(part))
        }));
    }
    #[cfg(unix)]
    dirs.extend(
        [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/local/go/bin",
            "/home/linuxbrew/.linuxbrew/bin",
            "/snap/bin",
        ]
        .map(PathBuf::from),
    );
    dirs
}

/// The `PATH` of the user's login shell, probed once per process.
///
/// Skipped when we were started from a terminal: then we already have that
/// environment, and an interactive shell would fight over the terminal.
#[cfg(unix)]
fn login_shell_path() -> Option<OsString> {
    use std::io::IsTerminal;
    use std::sync::OnceLock;
    static PROBED: OnceLock<Option<OsString>> = OnceLock::new();
    PROBED
        .get_or_init(|| {
            if std::io::stdin().is_terminal() || std::io::stderr().is_terminal() {
                return None;
            }
            let shell = std::env::var_os("SHELL").filter(|s| !s.is_empty())?;
            probe_shell_path(&shell, std::time::Duration::from_secs(5))
        })
        .clone()
}

#[cfg(unix)]
const PATH_MARKER: &str = "__BENCHLAB_PATH__";

/// Ask `shell` (run as an interactive login shell, so version managers set
/// up in rc files are active) for its `PATH`.
#[cfg(unix)]
fn probe_shell_path(shell: &OsStr, timeout: std::time::Duration) -> Option<OsString> {
    use std::io::Read;
    use std::os::unix::ffi::OsStringExt;
    use std::process::Stdio;

    use std::os::unix::process::CommandExt;

    let script = format!("printf '%s%s%s' '{PATH_MARKER}' \"$PATH\" '{PATH_MARKER}'");
    let mut child = crate::util::command(shell)
        .args(["-l", "-i", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Its own process group: an interactive shell that finds itself in
        // the background of a terminal stops its whole group, and that must
        // not include us. (It is then killed by the timeout below.)
        .process_group(0)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = crossbeam_channel::bounded(1);
    // Read on a thread and stop at the second marker rather than at EOF: an
    // rc file may leave a daemon behind that keeps the pipe open forever.
    let reader = std::thread::Builder::new()
        .name("lsp-shell-path".into())
        .spawn(move || {
            let mut output = Vec::new();
            let mut chunk = [0u8; 4096];
            let found = loop {
                if let Some(path) = between_markers(&output) {
                    break Some(path.to_vec());
                }
                match stdout.read(&mut chunk) {
                    Ok(n) if n > 0 => output.extend_from_slice(&chunk[..n]),
                    _ => break None,
                }
            };
            let _ = tx.send(found);
        });
    let found = match reader {
        Ok(_) => rx.recv_timeout(timeout).ok().flatten(),
        Err(_) => None,
    };
    // We have what we came for (or gave up): the shell is no longer needed.
    let _ = child.kill();
    let _ = child.wait();
    found
        .filter(|path| !path.is_empty())
        .map(OsString::from_vec)
}

/// The bytes between the first two markers in `output`, once both are there.
/// Anything rc files print around them is ignored.
#[cfg(unix)]
fn between_markers(output: &[u8]) -> Option<&[u8]> {
    let marker = PATH_MARKER.as_bytes();
    let find = |hay: &[u8]| hay.windows(marker.len()).position(|w| w == marker);
    let start = find(output)? + marker.len();
    let len = find(&output[start..])?;
    Some(&output[start..start + len])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extend_path_appends_only_new_existing_dirs() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let missing = a.path().join("does-not-exist");
        let base = std::env::join_paths([a.path()]).unwrap();
        let extended = extend_path(
            &base,
            [
                b.path().to_path_buf(),
                a.path().to_path_buf(),
                missing,
                PathBuf::new(),
                b.path().to_path_buf(),
            ],
        );
        let dirs: Vec<PathBuf> = std::env::split_paths(&extended).collect();
        assert_eq!(dirs, vec![a.path().to_path_buf(), b.path().to_path_buf()]);
        // Nothing to add: unchanged.
        assert_eq!(extend_path(&base, []), base);
        assert_eq!(extend_path(OsStr::new(""), []), OsString::new());
    }

    #[test]
    fn tool_dirs_cover_common_installers() {
        let home = Path::new(if cfg!(windows) {
            r"C:\Users\me"
        } else {
            "/home/me"
        });
        let dirs = tool_dirs(Some(home));
        assert!(dirs.contains(&home.join(".cargo").join("bin")));
        assert!(dirs.contains(&home.join("go").join("bin")));
        assert!(dirs.contains(&home.join(".local").join("share").join("mise").join("shims")));
        #[cfg(unix)]
        {
            assert!(dirs.contains(&PathBuf::from("/opt/homebrew/bin")));
            assert!(tool_dirs(None).contains(&PathBuf::from("/usr/local/bin")));
        }
        #[cfg(windows)]
        assert!(dirs.contains(&home.join("AppData").join("Roaming").join("npm")));
    }

    #[test]
    fn resolve_rejects_blank_and_unknown_commands() {
        let cwd = tempfile::tempdir().unwrap();
        assert_eq!(resolve("", cwd.path()), None);
        assert_eq!(resolve("   ", cwd.path()), None);
        assert_eq!(
            resolve("benchlab-no-such-language-server-7f3a", cwd.path()),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_finds_commands_on_path_and_relative_to_cwd() {
        use std::os::unix::fs::PermissionsExt;
        let found = resolve("sh", Path::new("/")).unwrap();
        assert!(found.program.is_absolute());
        assert!(!found.search_path.is_empty());

        let cwd = tempfile::tempdir().unwrap();
        let bin = cwd.path().join("tools");
        std::fs::create_dir(&bin).unwrap();
        let script = bin.join("my-server");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            resolve("./tools/my-server", cwd.path()).unwrap().program,
            script
        );
        assert_eq!(
            resolve(" tools/my-server ", cwd.path()).unwrap().program,
            script
        );
        assert_eq!(
            resolve(script.to_str().unwrap(), Path::new("/"))
                .unwrap()
                .program,
            script
        );
        // Not executable: not a server.
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(resolve("./tools/my-server", cwd.path()), None);
    }

    #[cfg(unix)]
    #[test]
    fn markers_are_found_amid_noise() {
        let marked = |s: &str| s.replace('|', PATH_MARKER);
        assert_eq!(
            between_markers(marked("motd\n|/a:/b|\nbye").as_bytes()),
            Some(&b"/a:/b"[..])
        );
        assert_eq!(between_markers(marked("||").as_bytes()), Some(&b""[..]));
        assert_eq!(between_markers(marked("|/a:/b").as_bytes()), None);
        assert_eq!(between_markers(b"no markers"), None);
        assert_eq!(between_markers(b""), None);
    }

    #[cfg(unix)]
    #[test]
    fn shell_probe_reads_path_and_survives_bad_shells() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let fake_shell = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.into_os_string()
        };
        // Behaves like a shell whose rc files print noise and extend PATH.
        let good = fake_shell(
            "good",
            "echo 'Welcome!'; PATH=\"/custom/bin:/usr/bin:/bin\"; eval \"$4\"; echo; echo bye",
        );
        // Executing a file right after writing it can fail with ETXTBSY when
        // another test thread forks at the same moment (the child briefly
        // inherits the write handle). Retry a few times; real shells are never
        // freshly written.
        let mut probed = None;
        for _ in 0..20 {
            probed = probe_shell_path(&good, Duration::from_secs(10));
            if probed.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(probed, Some(OsString::from("/custom/bin:/usr/bin:/bin")));
        // Prints nothing useful.
        let mute = fake_shell("mute", "exit 3");
        assert_eq!(probe_shell_path(&mute, Duration::from_secs(10)), None);
        // Hangs: given up on after the timeout, and killed.
        let stuck = fake_shell("stuck", "exec sleep 30");
        let started = Instant::now();
        assert_eq!(probe_shell_path(&stuck, Duration::from_millis(300)), None);
        assert!(started.elapsed() < Duration::from_secs(10));
        // Not a program at all.
        assert_eq!(
            probe_shell_path(OsStr::new("/nonexistent/shell"), Duration::from_secs(1)),
            None
        );
    }
}

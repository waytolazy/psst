//! Discovery of the shells installed on this machine.

use super::{ShellKind, ShellProfile};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// All shells available on this machine, the default one first.
///
/// Detection runs once; later calls return the cached list. On Windows the
/// WSL distributions are listed by a background `wsl.exe` call: the first
/// call waits briefly for it, and distributions reported after that deadline
/// appear in later calls.
pub fn available_profiles() -> Vec<ShellProfile> {
    static CACHE: OnceLock<Mutex<Vec<ShellProfile>>> = OnceLock::new();
    CACHE
        .get_or_init(|| detect(Box::new(|| CACHE.get())))
        .lock()
        .clone()
}

/// The profile with `id`, else the default profile: the first available one
/// or, if nothing was detected, a hardcoded `/bin/sh` (`cmd.exe` on Windows).
///
/// Besides the ids of detected profiles, `id` may be the absolute path of a
/// shell executable, and on Windows `wsl:<distribution>` for a distribution
/// that has not been listed (yet).
pub fn default_profile(id: Option<&str>) -> ShellProfile {
    select_profile(
        &available_profiles(),
        id,
        cfg!(windows),
        cfg!(target_os = "macos"),
    )
}

fn select_profile(
    profiles: &[ShellProfile],
    id: Option<&str>,
    windows: bool,
    macos: bool,
) -> ShellProfile {
    if let Some(id) = id {
        if let Some(profile) = profiles.iter().find(|p| p.id == id) {
            return profile.clone();
        }
        if let Some(distro) = id
            .strip_prefix("wsl:")
            .filter(|d| windows && is_distro_name(d))
        {
            return wsl_profile(distro);
        }
        let path = Path::new(id);
        if path.is_absolute() && is_executable(path) {
            let mut profile = program_profile(path, macos);
            profile.id = id.to_string();
            return profile;
        }
    }
    profiles
        .first()
        .cloned()
        .unwrap_or_else(|| fallback_profile(windows))
}

/// The shell of last resort.
fn fallback_profile(windows: bool) -> ShellProfile {
    if windows {
        ShellProfile {
            id: "cmd".into(),
            name: "Command Prompt".into(),
            program: "cmd.exe".into(),
            args: Vec::new(),
            kind: ShellKind::Cmd,
        }
    } else {
        ShellProfile {
            id: "sh".into(),
            name: "sh".into(),
            program: "/bin/sh".into(),
            args: Vec::new(),
            kind: ShellKind::Sh,
        }
    }
}

/// The lower-cased file name of `program` without a Windows `.exe` suffix.
fn program_stem(program: &Path) -> String {
    let name = program
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name.strip_suffix(".exe")
        .map(str::to_string)
        .unwrap_or(name)
}

/// Classify a shell by its executable name.
pub(crate) fn kind_of(program: &Path) -> ShellKind {
    match program_stem(program).as_str() {
        "zsh" => ShellKind::Zsh,
        "bash" => ShellKind::Bash,
        "fish" => ShellKind::Fish,
        "nu" => ShellKind::Nu,
        "sh" | "dash" | "ash" | "ksh" | "ksh93" | "mksh" | "oksh" | "yash" => ShellKind::Sh,
        "pwsh" | "pwsh-preview" => ShellKind::Pwsh,
        "powershell" => ShellKind::PowerShell,
        "cmd" => ShellKind::Cmd,
        "wsl" => ShellKind::Wsl,
        _ => ShellKind::Other,
    }
}

/// Arguments that make `kind` a login shell (macOS terminals start login
/// shells, which is where users there configure their environment).
fn login_args(kind: ShellKind) -> Vec<String> {
    match kind {
        ShellKind::Zsh | ShellKind::Bash | ShellKind::Fish | ShellKind::Nu | ShellKind::Sh => {
            vec!["-l".into()]
        }
        // Must be PowerShell's first argument.
        ShellKind::Pwsh => vec!["-Login".into()],
        _ => Vec::new(),
    }
}

/// A profile for an arbitrary shell executable, named after the program.
fn program_profile(program: &Path, login: bool) -> ShellProfile {
    let kind = kind_of(program);
    let stem = program_stem(program);
    let name = match kind {
        ShellKind::Nu => "Nushell".to_string(),
        ShellKind::Pwsh => "PowerShell 7".to_string(),
        ShellKind::PowerShell => "Windows PowerShell".to_string(),
        ShellKind::Cmd => "Command Prompt".to_string(),
        _ if stem.is_empty() => "Shell".to_string(),
        _ => stem.clone(),
    };
    let mut args = if login { login_args(kind) } else { Vec::new() };
    if matches!(kind, ShellKind::Pwsh | ShellKind::PowerShell) {
        args.push("-NoLogo".into());
    }
    ShellProfile {
        id: if stem.is_empty() {
            "shell".into()
        } else {
            stem
        },
        name,
        program: program.to_path_buf(),
        args,
        kind,
    }
}

fn wsl_profile(distro: &str) -> ShellProfile {
    ShellProfile {
        id: format!("wsl:{distro}"),
        name: format!("WSL: {distro}"),
        program: "wsl.exe".into(),
        args: vec!["-d".into(), distro.into(), "--cd".into(), "~".into()],
        kind: ShellKind::Wsl,
    }
}

/// WSL only allows these characters in distribution names.
fn is_distro_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Whether `path` is a file the current user may plausibly execute.
fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

// -- Unix ---------------------------------------------------------------------

/// Shells offered on Unix, in order of preference after `$SHELL`.
#[cfg(unix)]
const UNIX_SHELLS: [&str; 6] = ["zsh", "bash", "fish", "nu", "sh", "pwsh"];

/// Paths listed in an `/etc/shells` file.
#[cfg(any(unix, test))]
fn parse_etc_shells(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter(|line| line.starts_with('/'))
        .map(PathBuf::from)
        .collect()
}

/// Turn an ordered list of shell executables (the user's `$SHELL` first) into
/// profiles. Executables that resolve to the same file (per `canonical`) are
/// listed once. The first shell of each name gets the plain name as its id
/// (`zsh`); another installation of the same shell is identified by its path.
#[cfg(any(unix, test))]
fn unix_profiles(
    candidates: &[PathBuf],
    canonical: &dyn Fn(&Path) -> PathBuf,
    login: bool,
) -> Vec<ShellProfile> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut profiles: Vec<ShellProfile> = Vec::new();
    for program in candidates {
        let real = canonical(program);
        if seen.contains(&real) {
            continue;
        }
        seen.push(real);
        let mut profile = program_profile(program, login);
        if profiles.iter().any(|p| p.id == profile.id) {
            let path = program.to_string_lossy();
            profile.name = format!("{} ({path})", profile.name);
            profile.id = path.into_owned();
            if profiles.iter().any(|p| p.id == profile.id) {
                continue;
            }
        }
        profiles.push(profile);
    }
    profiles
}

/// `$SHELL` if it names a usable shell.
/// Unix only: the value must be an absolute Unix path.
#[cfg(unix)]
fn shell_from_env(
    value: Option<std::ffi::OsString>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let path = PathBuf::from(value?);
    // Accounts that must not log in have these as their "shell".
    let refuses_login = matches!(
        program_stem(&path).as_str(),
        "nologin" | "false" | "true" | ""
    );
    (path.is_absolute() && !refuses_login && exists(&path)).then_some(path)
}

#[cfg(unix)]
fn unix_candidates() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    candidates.extend(shell_from_env(std::env::var_os("SHELL"), &is_executable));

    let etc_shells = std::fs::read_to_string("/etc/shells")
        .map(|t| parse_etc_shells(&t))
        .unwrap_or_default();
    // Package-manager locations that a GUI app's PATH (notably on macOS,
    // where apps don't inherit the login shell's PATH) usually lacks.
    let mut extra_dirs: Vec<PathBuf> = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/opt/local/bin",
        "/run/current-system/sw/bin",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    if let Some(home) = dirs::home_dir() {
        extra_dirs.extend(
            [".nix-profile/bin", ".cargo/bin", ".local/bin"]
                .iter()
                .map(|d| home.join(d)),
        );
    }

    for name in UNIX_SHELLS {
        candidates.extend(which::which(name).ok());
        candidates.extend(
            etc_shells
                .iter()
                .filter(|p| p.file_name().is_some_and(|n| n == name) && is_executable(p))
                .cloned(),
        );
        candidates.extend(
            extra_dirs
                .iter()
                .map(|d| d.join(name))
                .filter(|p| is_executable(p)),
        );
    }
    candidates
}

// -- Windows ------------------------------------------------------------------

/// What was found on a Windows machine.
#[cfg(any(windows, test))]
#[derive(Debug, Default)]
struct WindowsShells {
    pwsh: Option<PathBuf>,
    powershell: Option<PathBuf>,
    cmd: Option<PathBuf>,
    git_bash: Option<PathBuf>,
    nu: Option<PathBuf>,
}

/// Profiles for the native Windows shells, the preferred default first.
#[cfg(any(windows, test))]
fn windows_profiles(found: &WindowsShells) -> Vec<ShellProfile> {
    let mut profiles = Vec::new();
    let mut add =
        |id: &str, name: &str, program: &Option<PathBuf>, args: &[&str], kind: ShellKind| {
            if let Some(program) = program {
                profiles.push(ShellProfile {
                    id: id.into(),
                    name: name.into(),
                    program: program.clone(),
                    args: args.iter().map(|a| a.to_string()).collect(),
                    kind,
                });
            }
        };
    add(
        "pwsh",
        "PowerShell 7",
        &found.pwsh,
        &["-NoLogo"],
        ShellKind::Pwsh,
    );
    add(
        "powershell",
        "Windows PowerShell",
        &found.powershell,
        &["-NoLogo"],
        ShellKind::PowerShell,
    );
    add("cmd", "Command Prompt", &found.cmd, &[], ShellKind::Cmd);
    add(
        "git-bash",
        "Git Bash",
        &found.git_bash,
        &["--login", "-i"],
        ShellKind::Bash,
    );
    add("nu", "Nushell", &found.nu, &[], ShellKind::Nu);
    profiles
}

/// Profiles for WSL distributions that `profiles` doesn't list yet.
#[cfg(any(windows, test))]
fn new_wsl_profiles(profiles: &[ShellProfile], distros: &[String]) -> Vec<ShellProfile> {
    distros
        .iter()
        .map(|distro| wsl_profile(distro))
        .filter(|profile| !profiles.iter().any(|p| p.id == profile.id))
        .collect()
}

#[cfg(windows)]
fn find_windows_shells() -> WindowsShells {
    let env_dir = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let existing =
        |candidates: Vec<Option<PathBuf>>| candidates.into_iter().flatten().find(|p| p.is_file());
    let system32 = env_dir("SystemRoot").map(|root| root.join("System32"));

    let pwsh = which::which("pwsh.exe").ok().or_else(|| {
        existing(vec![
            env_dir("ProgramFiles").map(|d| d.join("PowerShell").join("7").join("pwsh.exe"))
        ])
    });
    let powershell = existing(vec![system32.as_ref().map(|d| {
        d.join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe")
    })])
    .or_else(|| which::which("powershell.exe").ok());
    let cmd = existing(vec![
        system32.as_ref().map(|d| d.join("cmd.exe")),
        env_dir("ComSpec"),
    ])
    .or_else(|| which::which("cmd.exe").ok());

    // Not `which bash.exe`: that finds System32\bash.exe, the WSL launcher.
    let git_root_of_git_exe = which::which("git.exe").ok().and_then(|git| {
        git.ancestors()
            .skip(1)
            .take(3)
            .find(|dir| dir.join("git-bash.exe").is_file())
            .map(Path::to_path_buf)
    });
    let bash_in = |root: Option<PathBuf>| root.map(|r| r.join("bin").join("bash.exe"));
    let git_bash = existing(vec![
        bash_in(git_root_of_git_exe),
        bash_in(env_dir("ProgramFiles").map(|d| d.join("Git"))),
        bash_in(env_dir("ProgramW6432").map(|d| d.join("Git"))),
        bash_in(env_dir("ProgramFiles(x86)").map(|d| d.join("Git"))),
        bash_in(env_dir("LocalAppData").map(|d| d.join("Programs").join("Git"))),
        bash_in(
            env_dir("UserProfile")
                .map(|d| d.join("scoop").join("apps").join("git").join("current")),
        ),
    ]);

    WindowsShells {
        pwsh,
        powershell,
        cmd,
        git_bash,
        nu: which::which("nu.exe").ok(),
    }
}

// -- Detection ----------------------------------------------------------------

/// Gives the WSL lister access to the cache once it has been initialised.
type CacheAccess = Box<dyn Fn() -> Option<&'static Mutex<Vec<ShellProfile>>> + Send>;

#[cfg(windows)]
fn detect(cache: CacheAccess) -> Mutex<Vec<ShellProfile>> {
    use std::time::Duration;
    /// How long the first `available_profiles` call waits for `wsl.exe`.
    const WSL_WAIT: Duration = Duration::from_millis(1500);
    /// When a hung `wsl.exe` is killed (it can be slow while the WSL VM boots).
    const WSL_LIMIT: Duration = Duration::from_secs(20);

    let (tx, rx) = std::sync::mpsc::channel::<Vec<String>>();
    let spawned = std::thread::Builder::new()
        .name("psst-wsl-list".into())
        .spawn(move || {
            let distros = super::wsl::list_distros(WSL_LIMIT);
            // Hand the result to the first caller if it is still waiting…
            let _ = tx.send(distros.clone());
            // …and, in case it gave up just then, also merge it into the cache
            // once that caller has published it (adding a profile twice is
            // impossible, see `new_wsl_profiles`).
            for _ in 0..200 {
                if let Some(cache) = cache() {
                    let mut profiles = cache.lock();
                    let new = new_wsl_profiles(&profiles, &distros);
                    profiles.extend(new);
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });

    let mut profiles = windows_profiles(&find_windows_shells());
    if spawned.is_ok() {
        if let Ok(distros) = rx.recv_timeout(WSL_WAIT) {
            let new = new_wsl_profiles(&profiles, &distros);
            profiles.extend(new);
        }
    }
    Mutex::new(profiles)
}

#[cfg(unix)]
fn detect(_cache: CacheAccess) -> Mutex<Vec<ShellProfile>> {
    let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    Mutex::new(unix_profiles(
        &unix_candidates(),
        &canonical,
        cfg!(target_os = "macos"),
    ))
}

#[cfg(not(any(unix, windows)))]
fn detect(_cache: CacheAccess) -> Mutex<Vec<ShellProfile>> {
    Mutex::new(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    fn summary(profiles: &[ShellProfile]) -> Vec<(String, String, String)> {
        profiles
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    p.name.clone(),
                    p.program.to_string_lossy().into_owned(),
                )
            })
            .collect()
    }

    fn row(id: &str, name: &str, program: &str) -> (String, String, String) {
        (id.into(), name.into(), program.into())
    }

    #[test]
    fn kinds_by_program_name() {
        let cases = [
            ("/bin/zsh", ShellKind::Zsh),
            ("/usr/local/bin/bash", ShellKind::Bash),
            ("/opt/homebrew/bin/fish", ShellKind::Fish),
            ("/usr/bin/nu", ShellKind::Nu),
            ("/bin/sh", ShellKind::Sh),
            ("/bin/dash", ShellKind::Sh),
            ("/bin/ksh", ShellKind::Sh),
            ("/usr/bin/pwsh", ShellKind::Pwsh),
            ("pwsh.exe", ShellKind::Pwsh),
            ("PowerShell.EXE", ShellKind::PowerShell),
            ("CMD.EXE", ShellKind::Cmd),
            ("wsl.exe", ShellKind::Wsl),
            ("/usr/bin/xonsh", ShellKind::Other),
            ("/usr/bin/tcsh", ShellKind::Other),
            ("", ShellKind::Other),
            ("/", ShellKind::Other),
        ];
        for (program, kind) in cases {
            assert_eq!(kind_of(Path::new(program)), kind, "{program}");
        }
    }

    #[test]
    fn etc_shells_parsing() {
        let text = "# /etc/shells: valid login shells\n/bin/sh\r\n  /bin/bash  \n\n/usr/bin/zsh # the best\nrelative/path\n#/bin/commented\n";
        assert_eq!(
            parse_etc_shells(text),
            paths(&["/bin/sh", "/bin/bash", "/usr/bin/zsh"])
        );
        assert_eq!(parse_etc_shells(""), paths(&[]));
    }

    #[cfg(unix)]
    #[test]
    fn shell_env_validation() {
        let yes = |_: &Path| true;
        let no = |_: &Path| false;
        assert_eq!(
            shell_from_env(Some("/bin/zsh".into()), &yes),
            Some("/bin/zsh".into())
        );
        assert_eq!(shell_from_env(Some("/bin/zsh".into()), &no), None);
        assert_eq!(shell_from_env(Some("zsh".into()), &yes), None);
        assert_eq!(shell_from_env(Some("".into()), &yes), None);
        assert_eq!(shell_from_env(Some("/usr/sbin/nologin".into()), &yes), None);
        assert_eq!(shell_from_env(Some("/bin/false".into()), &yes), None);
        assert_eq!(shell_from_env(None, &yes), None);
    }

    #[test]
    fn unix_profiles_dedupe_and_name() {
        // A merged-/usr Linux: /bin is a symlink to /usr/bin, sh is dash.
        let canonical = |p: &Path| -> PathBuf {
            match p.to_str().unwrap_or_default() {
                "/bin/bash" => "/usr/bin/bash".into(),
                "/bin/sh" | "/usr/bin/sh" => "/usr/bin/dash".into(),
                other => other.into(),
            }
        };
        let candidates = paths(&[
            "/bin/bash",
            "/usr/bin/zsh",
            "/usr/bin/bash",
            "/bin/bash",
            "/usr/bin/fish",
            "/home/me/.cargo/bin/nu",
            "/usr/bin/sh",
            "/bin/sh",
            "/usr/bin/pwsh",
        ]);
        let profiles = unix_profiles(&candidates, &canonical, false);
        assert_eq!(
            summary(&profiles),
            vec![
                row("bash", "bash", "/bin/bash"),
                row("zsh", "zsh", "/usr/bin/zsh"),
                row("fish", "fish", "/usr/bin/fish"),
                row("nu", "Nushell", "/home/me/.cargo/bin/nu"),
                row("sh", "sh", "/usr/bin/sh"),
                row("pwsh", "PowerShell 7", "/usr/bin/pwsh"),
            ]
        );
        let kinds: Vec<ShellKind> = profiles.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            [
                ShellKind::Bash,
                ShellKind::Zsh,
                ShellKind::Fish,
                ShellKind::Nu,
                ShellKind::Sh,
                ShellKind::Pwsh
            ]
        );
        // Not login shells off macOS; PowerShell never prints its banner.
        assert!(profiles[..5].iter().all(|p| p.args.is_empty()));
        assert_eq!(profiles[5].args, ["-NoLogo"]);
    }

    #[test]
    fn unix_profiles_keep_distinct_installations() {
        // macOS with a Homebrew bash next to the system one, $SHELL = zsh.
        let canonical = |p: &Path| p.to_path_buf();
        let candidates = paths(&[
            "/bin/zsh",
            "/bin/zsh",
            "/bin/bash",
            "/opt/homebrew/bin/bash",
            "/opt/homebrew/bin/fish",
            "/bin/sh",
        ]);
        let profiles = unix_profiles(&candidates, &canonical, true);
        assert_eq!(
            summary(&profiles),
            vec![
                row("zsh", "zsh", "/bin/zsh"),
                row("bash", "bash", "/bin/bash"),
                row(
                    "/opt/homebrew/bin/bash",
                    "bash (/opt/homebrew/bin/bash)",
                    "/opt/homebrew/bin/bash"
                ),
                row("fish", "fish", "/opt/homebrew/bin/fish"),
                row("sh", "sh", "/bin/sh"),
            ]
        );
        // Login shells on macOS, like Terminal.app.
        assert!(profiles.iter().all(|p| p.args == ["-l"]));
        // Ids are unique.
        let mut ids: Vec<&str> = profiles.iter().map(|p| p.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), profiles.len());

        assert_eq!(unix_profiles(&[], &canonical, true), Vec::new());
    }

    #[test]
    fn unix_profile_for_unknown_shell() {
        let canonical = |p: &Path| p.to_path_buf();
        let profiles = unix_profiles(
            &paths(&["/usr/bin/xonsh", "/usr/bin/pwsh"]),
            &canonical,
            true,
        );
        assert_eq!(profiles[0].id, "xonsh");
        assert_eq!(profiles[0].kind, ShellKind::Other);
        assert!(
            profiles[0].args.is_empty(),
            "unknown shells get no guessed flags"
        );
        assert_eq!(profiles[1].args, ["-Login", "-NoLogo"]);
    }

    #[test]
    fn windows_profile_order_and_shape() {
        let found = WindowsShells {
            pwsh: Some(r"C:\Program Files\PowerShell\7\pwsh.exe".into()),
            powershell: Some(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".into()),
            cmd: Some(r"C:\Windows\System32\cmd.exe".into()),
            git_bash: Some(r"C:\Program Files\Git\bin\bash.exe".into()),
            nu: None,
        };
        let mut profiles = windows_profiles(&found);
        let distros = vec!["Ubuntu".to_string(), "Debian-12".to_string()];
        let wsl = new_wsl_profiles(&profiles, &distros);
        profiles.extend(wsl);
        assert_eq!(
            summary(&profiles),
            vec![
                row(
                    "pwsh",
                    "PowerShell 7",
                    r"C:\Program Files\PowerShell\7\pwsh.exe"
                ),
                row(
                    "powershell",
                    "Windows PowerShell",
                    r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
                ),
                row("cmd", "Command Prompt", r"C:\Windows\System32\cmd.exe"),
                row("git-bash", "Git Bash", r"C:\Program Files\Git\bin\bash.exe"),
                row("wsl:Ubuntu", "WSL: Ubuntu", "wsl.exe"),
                row("wsl:Debian-12", "WSL: Debian-12", "wsl.exe"),
            ]
        );
        let kinds: Vec<ShellKind> = profiles.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            [
                ShellKind::Pwsh,
                ShellKind::PowerShell,
                ShellKind::Cmd,
                ShellKind::Bash,
                ShellKind::Wsl,
                ShellKind::Wsl
            ]
        );
        assert_eq!(profiles[3].args, ["--login", "-i"]);
        assert_eq!(profiles[4].args, ["-d", "Ubuntu", "--cd", "~"]);
        // Listing the same distributions again adds nothing.
        assert_eq!(new_wsl_profiles(&profiles, &distros), Vec::new());
    }

    #[test]
    fn windows_default_falls_through() {
        let only_old = WindowsShells {
            powershell: Some("powershell.exe".into()),
            cmd: Some("cmd.exe".into()),
            ..Default::default()
        };
        assert_eq!(windows_profiles(&only_old)[0].id, "powershell");
        let only_cmd = WindowsShells {
            cmd: Some("cmd.exe".into()),
            ..Default::default()
        };
        assert_eq!(windows_profiles(&only_cmd)[0].id, "cmd");
        assert_eq!(windows_profiles(&WindowsShells::default()), Vec::new());
        let with_nu = WindowsShells {
            nu: Some("nu.exe".into()),
            ..Default::default()
        };
        assert_eq!(
            summary(&windows_profiles(&with_nu)),
            vec![row("nu", "Nushell", "nu.exe")]
        );
    }

    #[test]
    fn selection_by_id() {
        let canonical = |p: &Path| p.to_path_buf();
        let profiles = unix_profiles(
            &paths(&["/bin/zsh", "/bin/bash", "/opt/bin/bash"]),
            &canonical,
            false,
        );
        // Every id round-trips to its own profile.
        for profile in &profiles {
            assert_eq!(
                &select_profile(&profiles, Some(&profile.id), false, false),
                profile
            );
        }
        // Unknown or missing id: the default (first) profile.
        assert_eq!(select_profile(&profiles, None, false, false).id, "zsh");
        assert_eq!(
            select_profile(&profiles, Some("nope"), false, false).id,
            "zsh"
        );
        assert_eq!(select_profile(&profiles, Some(""), false, false).id, "zsh");
        assert_eq!(
            select_profile(&profiles, Some("/no/such/shell"), false, false).id,
            "zsh"
        );
        // A WSL id only means something on Windows.
        assert_eq!(
            select_profile(&profiles, Some("wsl:Ubuntu"), false, false).id,
            "zsh"
        );
        let wsl = select_profile(&profiles, Some("wsl:Ubuntu"), true, false);
        assert_eq!((wsl.id.as_str(), wsl.kind), ("wsl:Ubuntu", ShellKind::Wsl));
        assert_eq!(wsl.args, ["-d", "Ubuntu", "--cd", "~"]);
        assert_eq!(
            select_profile(&profiles, Some("wsl:"), true, false).id,
            "zsh"
        );
        assert_eq!(
            select_profile(&profiles, Some("wsl:bad name"), true, false).id,
            "zsh"
        );
    }

    #[test]
    fn selection_falls_back_to_a_safe_shell() {
        let sh = select_profile(&[], None, false, false);
        assert_eq!(
            (sh.id.as_str(), sh.program.to_str(), sh.kind),
            ("sh", Some("/bin/sh"), ShellKind::Sh)
        );
        let cmd = select_profile(&[], Some("zsh"), true, false);
        assert_eq!(
            (cmd.id.as_str(), cmd.program.to_str(), cmd.kind),
            ("cmd", Some("cmd.exe"), ShellKind::Cmd)
        );
    }

    #[cfg(unix)]
    #[test]
    fn selection_accepts_a_path_to_a_shell() {
        let custom = select_profile(&[], Some("/bin/sh"), false, true);
        assert_eq!(custom.id, "/bin/sh");
        assert_eq!(custom.program, Path::new("/bin/sh"));
        assert_eq!(custom.kind, ShellKind::Sh);
        assert_eq!(custom.args, ["-l"]);
        // Directories and non-executables are not shells.
        assert_eq!(select_profile(&[], Some("/"), false, false).id, "sh");
        assert_eq!(
            select_profile(&[], Some("/etc/passwd"), false, false).id,
            "sh"
        );
    }

    #[test]
    fn detection_on_this_machine() {
        let profiles = available_profiles();
        // Cached and stable.
        assert_eq!(profiles, available_profiles());
        let mut ids: Vec<&str> = profiles.iter().map(|p| p.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(
            ids.len(),
            profiles.len(),
            "ids must be unique: {profiles:?}"
        );
        for profile in &profiles {
            assert!(!profile.id.is_empty() && !profile.name.is_empty());
            assert_eq!(default_profile(Some(&profile.id)), *profile);
        }
        let default = default_profile(None);
        assert_eq!(
            Some(&default),
            profiles.first().or(Some(&fallback_profile(cfg!(windows))))
        );
        assert_eq!(default_profile(Some("no-such-profile")), default);
        #[cfg(unix)]
        {
            assert!(!profiles.is_empty(), "a Unix machine has at least /bin/sh");
            assert!(profiles.iter().all(|p| p.program.is_absolute()));
            if let Some(shell) = shell_from_env(std::env::var_os("SHELL"), &is_executable) {
                assert_eq!(profiles[0].program, shell, "$SHELL is the default");
            }
        }
    }
}

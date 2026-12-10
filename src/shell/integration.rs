//! Turning a [`ShellProfile`] into a [`LaunchSpec`]: environment, working
//! directory, shell integration and the initial command.
//!
//! Shell integration makes the shell report its working directory (OSC 7)
//! and mark prompts and commands (OSC 133 A/B/C/D), which
//! [`OscScanner`](super::OscScanner) turns into events. How it gets into the
//! shell depends on the shell:
//!
//! | shell      | mechanism                                                    |
//! |------------|--------------------------------------------------------------|
//! | zsh        | `ZDOTDIR` points at our startup files, which load the user's |
//! | bash       | `--rcfile <script>`, which loads the user's startup files    |
//! | fish       | `--init-command 'source <script>'`                           |
//! | PowerShell | `-NoExit -Command <inline script>`                           |
//! | cmd.exe    | the `PROMPT` variable                                        |
//!
//! The scripts live in `scripts/` and are compiled into the binary.

use super::host::{local_hostname, url_safe_host};
use super::quote::quote_path;
use super::{LaunchSpec, ShellKind, ShellProfile};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const BASH_FILES: [(&str, &str); 1] = [("psst.bash", include_str!("scripts/psst.bash"))];
const FISH_FILES: [(&str, &str); 1] = [("psst.fish", include_str!("scripts/psst.fish"))];
const ZSH_FILES: [(&str, &str); 4] = [
    (".zshenv", include_str!("scripts/zsh/.zshenv")),
    (".zprofile", include_str!("scripts/zsh/.zprofile")),
    (".zshrc", include_str!("scripts/zsh/.zshrc")),
    (".zlogin", include_str!("scripts/zsh/.zlogin")),
];
const POWERSHELL_SCRIPT: &str = include_str!("scripts/psst.ps1");

/// Environment variable through which the scripts receive the initial command.
const INIT_COMMAND_VAR: &str = "PSST_INIT_COMMAND";

/// Variables by which shell startup files and command-line tools recognise
/// the terminal emulator they run in. When Psst itself was started from
/// another terminal they describe that terminal, not ours; the shells we
/// start get them blanked. (`VTE_VERSION`, for one, makes `/etc/profile.d/vte.sh`
/// install its own prompt marks next to ours.)
const FOREIGN_TERMINAL_VARS: [&str; 17] = [
    "VTE_VERSION",
    "WT_SESSION",
    "WT_PROFILE_ID",
    "KITTY_WINDOW_ID",
    "KITTY_PID",
    "ITERM_SESSION_ID",
    "WEZTERM_PANE",
    "ALACRITTY_WINDOW_ID",
    "KONSOLE_VERSION",
    "GNOME_TERMINAL_SCREEN",
    "TERMINATOR_UUID",
    "TILIX_ID",
    "LC_TERMINAL",
    "LC_TERMINAL_VERSION",
    "TMUX",
    "TMUX_PANE",
    "STY",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    Linux,
    MacOs,
    Windows,
}

impl Platform {
    pub(crate) fn current() -> Self {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Linux
        }
    }
}

/// Everything launch preparation needs to know about the machine, so that it
/// can be tested for any platform on any platform.
pub(crate) struct Host<'a> {
    pub platform: Platform,
    pub home: Option<PathBuf>,
    /// Lookup of an environment variable of this process.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// Where the integration scripts are kept.
    pub script_root: PathBuf,
    /// A second location, tried when `script_root` can't be used.
    pub fallback_script_root: &'a dyn Fn() -> Option<PathBuf>,
    pub hostname: String,
}

/// Build the launch spec for `profile`, optionally injecting shell integration
/// (OSC 7 cwd + OSC 133 prompt marks) and an initial command to run.
///
/// * `cwd` is used if it is an existing directory, otherwise the home directory.
/// * Integration is injected for zsh, bash, fish, PowerShell and cmd.exe. It
///   never replaces the user's configuration, and if it can't be set up the
///   shell is simply launched without it.
/// * `initial_command` runs once the shell has started: natively where the
///   shell allows it, otherwise through [`LaunchSpec::pending_input`], which
///   the terminal must type into the PTY.
///
/// This currently never fails; the `Result` is part of the module contract.
pub fn prepare_launch(
    profile: &ShellProfile,
    cwd: Option<&Path>,
    integration: bool,
    initial_command: Option<&str>,
) -> anyhow::Result<LaunchSpec> {
    let env = |name: &str| std::env::var_os(name).map(|value| value.to_string_lossy().into_owned());
    let host = Host {
        platform: Platform::current(),
        home: dirs::home_dir(),
        env: &env,
        script_root: crate::settings::config_dir().join("shell-integration"),
        fallback_script_root: &private_temp_root,
        hostname: local_hostname(),
    };
    Ok(prepare(profile, cwd, integration, initial_command, &host))
}

pub(crate) fn prepare(
    profile: &ShellProfile,
    cwd: Option<&Path>,
    integration: bool,
    initial_command: Option<&str>,
    host: &Host,
) -> LaunchSpec {
    let mut spec = LaunchSpec {
        program: profile.program.clone(),
        args: profile.args.clone(),
        env: base_env(host),
        cwd: cwd
            .filter(|dir| dir.is_dir())
            .map(Path::to_path_buf)
            .or_else(|| host.home.clone().filter(|home| home.is_dir())),
        pending_input: None,
    };
    // (A NUL can't be passed through the environment or an argument.)
    let command = initial_command.map(|c| c.replace('\0', ""));
    let command = command.as_deref().map(str::trim).filter(|c| !c.is_empty());
    // Only shells started the way our profiles start them are touched; a
    // profile with other arguments may not even be interactive.
    let plain = has_only_startup_flags(profile);
    let integrate = integration && plain;

    // Each arm returns whether the shell itself will run `command`.
    let runs_command = match profile.kind {
        ShellKind::Zsh => integrate && zsh(&mut spec, host) && pass_command(&mut spec, command),
        ShellKind::Bash => integrate && bash(&mut spec, host) && pass_command(&mut spec, command),
        ShellKind::Fish => {
            if integrate && fish(&mut spec, host) {
                pass_command(&mut spec, command)
            } else {
                plain && append_command(&mut spec, &["--init-command"], command)
            }
        }
        ShellKind::Pwsh | ShellKind::PowerShell => {
            if integrate {
                powershell(&mut spec);
                pass_command(&mut spec, command)
            } else {
                plain && append_command(&mut spec, &["-NoExit", "-Command"], command)
            }
        }
        ShellKind::Nu => plain && append_command(&mut spec, &["--execute"], command),
        ShellKind::Cmd => {
            if integrate {
                let prompt = cmd_prompt((host.env)("PROMPT").as_deref(), &host.hostname);
                spec.env.push(("PROMPT".into(), prompt));
            }
            false
        }
        ShellKind::Wsl => {
            wsl(&mut spec, cwd, host);
            false
        }
        ShellKind::Sh | ShellKind::Other => false,
    };
    if !runs_command {
        spec.pending_input = command.map(|c| format!("{c}\r"));
    }
    spec
}

/// The environment every shell gets.
fn base_env(host: &Host) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = [
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("TERM_PROGRAM", "Psst"),
        ("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION")),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    let is_set = |name: &str| (host.env)(name).is_some_and(|v| !v.is_empty());
    // Apps started from the Finder have no locale; without one, shells and
    // tools fall back to ASCII and mangle UTF-8 input and file names.
    if host.platform == Platform::MacOs && !["LANG", "LC_ALL", "LC_CTYPE"].iter().any(|v| is_set(v))
    {
        env.push(("LANG".into(), "en_US.UTF-8".into()));
    }
    for name in FOREIGN_TERMINAL_VARS {
        if is_set(name) {
            env.push((name.into(), String::new()));
        }
    }
    env
}

/// Whether `profile` starts its shell with nothing but the flags our own
/// profiles use (login / interactive / no banner).
fn has_only_startup_flags(profile: &ShellProfile) -> bool {
    let allowed: &[&str] = match profile.kind {
        ShellKind::Zsh | ShellKind::Bash | ShellKind::Sh => &["-l", "--login", "-i"],
        ShellKind::Fish | ShellKind::Nu => &["-l", "--login", "-i", "--interactive"],
        ShellKind::Pwsh | ShellKind::PowerShell => &["-l", "-login", "-nologo"],
        ShellKind::Cmd | ShellKind::Wsl | ShellKind::Other => &[],
    };
    let ignore_case = matches!(profile.kind, ShellKind::Pwsh | ShellKind::PowerShell);
    profile.args.iter().all(|arg| {
        allowed.iter().any(|flag| {
            if ignore_case {
                arg.eq_ignore_ascii_case(flag)
            } else {
                arg == flag
            }
        })
    })
}

fn is_login_flag(arg: &str) -> bool {
    arg == "-l" || arg == "--login" || arg.eq_ignore_ascii_case("-login")
}

/// Hand the initial command to an integration script. Always "handled".
fn pass_command(spec: &mut LaunchSpec, command: Option<&str>) -> bool {
    if let Some(command) = command {
        spec.env.push((INIT_COMMAND_VAR.into(), command.into()));
    }
    true
}

/// Hand the initial command to the shell through its own command-line option.
fn append_command(spec: &mut LaunchSpec, option: &[&str], command: Option<&str>) -> bool {
    if let Some(command) = command {
        spec.args.extend(option.iter().map(|o| o.to_string()));
        spec.args.push(command.into());
    }
    true
}

fn zsh(spec: &mut LaunchSpec, host: &Host) -> bool {
    // The user's own ZDOTDIR, for our startup files to restore.
    let user_zdotdir = (host.env)("ZDOTDIR").filter(|z| !z.is_empty());
    if user_zdotdir
        .as_ref()
        .is_some_and(|z| z.contains(char::REPLACEMENT_CHARACTER))
    {
        // Not valid Unicode: we could not hand it back intact.
        return false;
    }
    let Some(dir) = install_scripts("zsh", &ZSH_FILES, host) else {
        return false;
    };
    // Always set, so that a stale value can't leak in from our environment.
    let user_zdotdir = user_zdotdir.filter(|z| Path::new(z) != dir);
    spec.env.push((
        "PSST_USER_ZDOTDIR".into(),
        user_zdotdir.unwrap_or_default(),
    ));
    spec.env.push(("ZDOTDIR".into(), path_string(&dir)));
    true
}

fn bash(spec: &mut LaunchSpec, host: &Host) -> bool {
    let Some(dir) = install_scripts("bash", &BASH_FILES, host) else {
        return false;
    };
    // `--rcfile` is ignored by login shells, so the script reads the login
    // startup files itself when the profile asked for a login shell.
    let login = spec.args.iter().any(|a| is_login_flag(a));
    spec.env.push((
        "PSST_BASH_LOGIN".into(),
        if login { "1".into() } else { String::new() },
    ));
    spec.args = vec![
        "--rcfile".into(),
        path_string(&dir.join(BASH_FILES[0].0)),
        "-i".into(),
    ];
    if host.platform == Platform::Windows {
        // Git Bash / MSYS2: keep /etc/profile from changing to $HOME.
        spec.env.push(("CHERE_INVOKING".into(), "1".into()));
    }
    true
}

fn fish(spec: &mut LaunchSpec, host: &Host) -> bool {
    let Some(dir) = install_scripts("fish", &FISH_FILES, host) else {
        return false;
    };
    let script = quote_path(&dir.join(FISH_FILES[0].0), ShellKind::Fish);
    spec.args
        .extend(["--init-command".to_string(), format!("source {script}")]);
    true
}

fn powershell(spec: &mut LaunchSpec) {
    // `-Login` has to stay PowerShell's first argument.
    spec.args.retain(|arg| is_login_flag(arg));
    spec.args.extend(
        ["-NoLogo", "-NoExit", "-Command"]
            .iter()
            .map(|a| a.to_string()),
    );
    spec.args.push(powershell_command().to_string());
}

/// The PowerShell integration script as a single line without double quotes,
/// so that it survives being passed as one command-line argument on Windows.
fn powershell_command() -> &'static str {
    static COMMAND: OnceLock<String> = OnceLock::new();
    COMMAND.get_or_init(|| minify_powershell(POWERSHELL_SCRIPT))
}

/// Join a PowerShell script into one line: comment lines and blank lines are
/// dropped and statements are separated by `;`. The script has to be written
/// for this (see the header of `scripts/psst.ps1`).
fn minify_powershell(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for line in source
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        if !out.is_empty() {
            let open = out.ends_with(['{', '(', '|', ',']);
            out.push_str(if open { " " } else { "; " });
        }
        out.push_str(line);
    }
    out
}

/// The cmd.exe `PROMPT` with integration: marks around the user's prompt
/// (`existing`, or cmd's default `$P$G`) and the working directory as OSC 7.
/// cmd.exe has no hook before a command runs and no access to its exit
/// status, so 133;D is sent without one and 133;C not at all.
fn cmd_prompt(existing: Option<&str>, hostname: &str) -> String {
    let base = existing.filter(|p| !p.is_empty()).unwrap_or("$P$G");
    if base.contains("]133;") {
        return base.to_string();
    }
    let host = url_safe_host(hostname);
    format!(r"$E]133;D$E\$E]133;A$E\$E]7;file://{host}/$P$E\{base}$E]133;B$E\")
}

fn wsl(spec: &mut LaunchSpec, cwd: Option<&Path>, host: &Host) {
    // Start in the requested directory instead of the profile's `--cd ~`.
    // wsl.exe takes Windows paths as well as paths inside the distribution
    // (which is what a shell in WSL reports as its working directory).
    let target = cwd.and_then(|dir| {
        let text = dir.to_str()?;
        let linux_path =
            host.platform == Platform::Windows && text.starts_with('/') && !text.starts_with("//");
        (linux_path || dir.is_dir()).then(|| text.to_string())
    });
    let cd_value = spec.args.iter().position(|a| a == "--cd").map(|i| i + 1);
    if let (Some(target), Some(index)) = (target, cd_value) {
        if index < spec.args.len() {
            spec.args[index] = target;
        }
    }

    // Forward our terminal identification into the distribution.
    let mut wslenv = (host.env)("WSLENV").unwrap_or_default();
    for name in ["COLORTERM", "TERM_PROGRAM", "TERM_PROGRAM_VERSION"] {
        let listed = wslenv
            .split(':')
            .any(|entry| entry.split('/').next() == Some(name));
        if !listed {
            if !wslenv.is_empty() && !wslenv.ends_with(':') {
                wslenv.push(':');
            }
            wslenv.push_str(name);
        }
    }
    spec.env.push(("WSLENV".into(), wslenv));
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Make sure `files` exist with the right content in `<root>/<subdir>` and
/// return that directory. `None` if no usable location could be written.
fn install_scripts(subdir: &str, files: &[(&str, &str)], host: &Host) -> Option<PathBuf> {
    let install = |root: &Path| -> Option<PathBuf> {
        let dir = root.join(subdir);
        if !is_plain_text_path(&dir) {
            return None;
        }
        for (name, content) in files {
            if let Err(err) = write_if_changed(&dir.join(name), content) {
                log::warn!(
                    "shell integration: can't write {}: {err}",
                    dir.join(name).display()
                );
                return None;
            }
        }
        Some(dir)
    };
    install(&host.script_root).or_else(|| install(&(host.fallback_script_root)()?))
}

/// Whether `path` can be passed to a shell as text: valid Unicode without
/// control characters. (Spaces, quotes and the like are fine; they are quoted.)
fn is_plain_text_path(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|text| !text.chars().any(char::is_control))
}

/// Write `content` (with LF line endings) to `path` unless it is already there.
fn write_if_changed(path: &Path, content: &str) -> std::io::Result<()> {
    // A Windows checkout may have given the embedded scripts CRLF endings.
    let content = content.replace("\r\n", "\n");
    if std::fs::read(path).is_ok_and(|existing| existing == content.as_bytes()) {
        return Ok(());
    }
    crate::settings::write_atomic(path, content.as_bytes())
}

/// A directory under the system temp directory that only this user can
/// write to, created on first use and kept for the life of the process.
fn private_temp_root() -> Option<PathBuf> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| {
        let base = std::env::temp_dir();
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or_default();
        (0..8u32).find_map(|attempt| {
            let name = format!(
                "psst-shell-{}-{:08x}",
                std::process::id(),
                seed.wrapping_add(attempt)
            );
            let dir = base.join(name);
            // `create` fails if the path exists, so nobody else can have
            // prepared (and keep control of) this directory.
            #[allow(unused_mut)]
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&dir).ok().map(|()| dir)
        })
    })
    .clone()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A fake machine for [`prepare`].
    pub(crate) struct TestHost {
        pub platform: Platform,
        pub vars: HashMap<String, String>,
        pub dir: tempfile::TempDir,
        pub script_root: PathBuf,
        pub fallback: Option<PathBuf>,
    }

    impl TestHost {
        pub(crate) fn new(platform: Platform) -> Self {
            let dir = tempfile::tempdir().expect("temp dir");
            let script_root = dir.path().join("config").join("shell-integration");
            std::fs::create_dir_all(dir.path().join("home")).expect("home dir");
            Self {
                platform,
                vars: HashMap::new(),
                dir,
                script_root,
                fallback: None,
            }
        }

        pub(crate) fn var(mut self, name: &str, value: &str) -> Self {
            self.vars.insert(name.into(), value.into());
            self
        }

        pub(crate) fn home(&self) -> PathBuf {
            self.dir.path().join("home")
        }

        pub(crate) fn prepare(
            &self,
            profile: &ShellProfile,
            cwd: Option<&Path>,
            integration: bool,
            command: Option<&str>,
        ) -> LaunchSpec {
            let env = |name: &str| self.vars.get(name).cloned();
            let fallback = || self.fallback.clone();
            let host = Host {
                platform: self.platform,
                home: Some(self.home()),
                env: &env,
                script_root: self.script_root.clone(),
                fallback_script_root: &fallback,
                hostname: "testhost".into(),
            };
            prepare(profile, cwd, integration, command, &host)
        }
    }

    pub(crate) fn profile(program: &str, args: &[&str], kind: ShellKind) -> ShellProfile {
        ShellProfile {
            id: "test".into(),
            name: "Test".into(),
            program: program.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            kind,
        }
    }

    fn env_of<'a>(spec: &'a LaunchSpec, name: &str) -> Option<&'a str> {
        let mut values = spec
            .env
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str());
        let value = values.next();
        assert!(values.next().is_none(), "{name} is set twice");
        value
    }

    const LINUX: Platform = Platform::Linux;
    const MACOS: Platform = Platform::MacOs;
    const WINDOWS: Platform = Platform::Windows;

    #[test]
    fn base_environment() {
        for platform in [LINUX, MACOS, WINDOWS] {
            for kind in [
                ShellKind::Zsh,
                ShellKind::Bash,
                ShellKind::Fish,
                ShellKind::Pwsh,
                ShellKind::PowerShell,
                ShellKind::Cmd,
                ShellKind::Nu,
                ShellKind::Sh,
                ShellKind::Wsl,
                ShellKind::Other,
            ] {
                for integration in [false, true] {
                    let host = TestHost::new(platform);
                    let spec = host.prepare(&profile("shell", &[], kind), None, integration, None);
                    assert_eq!(env_of(&spec, "TERM"), Some("xterm-256color"));
                    assert_eq!(env_of(&spec, "COLORTERM"), Some("truecolor"));
                    assert_eq!(env_of(&spec, "TERM_PROGRAM"), Some("Psst"));
                    assert_eq!(
                        env_of(&spec, "TERM_PROGRAM_VERSION"),
                        Some(env!("CARGO_PKG_VERSION"))
                    );
                    assert_eq!(spec.program, Path::new("shell"));
                    assert_eq!(spec.pending_input, None);
                    assert_eq!(spec.cwd, Some(host.home()));
                }
            }
        }
    }

    #[test]
    fn macos_gets_a_utf8_locale_when_it_has_none() {
        let sh = profile("/bin/sh", &["-l"], ShellKind::Sh);
        let spec = TestHost::new(MACOS).prepare(&sh, None, true, None);
        assert_eq!(env_of(&spec, "LANG"), Some("en_US.UTF-8"));
        // An empty variable is as good as none.
        let spec = TestHost::new(MACOS)
            .var("LC_ALL", "")
            .prepare(&sh, None, true, None);
        assert_eq!(env_of(&spec, "LANG"), Some("en_US.UTF-8"));
        for name in ["LANG", "LC_ALL", "LC_CTYPE"] {
            let spec = TestHost::new(MACOS)
                .var(name, "de_DE.UTF-8")
                .prepare(&sh, None, true, None);
            assert_eq!(env_of(&spec, "LANG"), None, "{name} is set");
        }
        for platform in [LINUX, WINDOWS] {
            let spec = TestHost::new(platform).prepare(&sh, None, true, None);
            assert_eq!(env_of(&spec, "LANG"), None);
        }
    }

    #[test]
    fn foreign_terminal_variables_are_blanked() {
        let sh = profile("/bin/sh", &[], ShellKind::Sh);
        let host = TestHost::new(LINUX)
            .var("VTE_VERSION", "8001")
            .var("TMUX", "/tmp/tmux-1000/default,1,0")
            .var("KITTY_PID", "");
        let spec = host.prepare(&sh, None, false, None);
        assert_eq!(env_of(&spec, "VTE_VERSION"), Some(""));
        assert_eq!(env_of(&spec, "TMUX"), Some(""));
        // Unset or already empty variables are not introduced.
        assert_eq!(env_of(&spec, "KITTY_PID"), None);
        assert_eq!(env_of(&spec, "WT_SESSION"), None);
    }

    #[test]
    fn working_directory() {
        let host = TestHost::new(LINUX);
        let sh = profile("/bin/sh", &[], ShellKind::Sh);
        let dir = host.dir.path().join("project");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("file.txt");
        std::fs::write(&file, "x").unwrap();

        assert_eq!(
            host.prepare(&sh, Some(&dir), true, None).cwd,
            Some(dir.clone())
        );
        // Not a directory, missing, or not given: home.
        assert_eq!(
            host.prepare(&sh, Some(&file), true, None).cwd,
            Some(host.home())
        );
        assert_eq!(
            host.prepare(&sh, Some(&dir.join("gone")), true, None).cwd,
            Some(host.home())
        );
        assert_eq!(host.prepare(&sh, None, true, None).cwd, Some(host.home()));
        // No usable home either: inherit.
        std::fs::remove_dir(host.home()).unwrap();
        assert_eq!(host.prepare(&sh, None, true, None).cwd, None);
        assert_eq!(host.prepare(&sh, Some(&dir), true, None).cwd, Some(dir));
    }

    #[test]
    fn zsh_uses_zdotdir() {
        let host = TestHost::new(MACOS).var("ZDOTDIR", "/Users/me/.config/zsh");
        let zsh = profile("/bin/zsh", &["-l"], ShellKind::Zsh);
        let spec = host.prepare(&zsh, None, true, Some("make test"));
        let dir = host.script_root.join("zsh");
        assert_eq!(spec.args, ["-l"]);
        assert_eq!(env_of(&spec, "ZDOTDIR"), dir.to_str());
        assert_eq!(
            env_of(&spec, "PSST_USER_ZDOTDIR"),
            Some("/Users/me/.config/zsh")
        );
        assert_eq!(env_of(&spec, INIT_COMMAND_VAR), Some("make test"));
        assert_eq!(spec.pending_input, None);
        for (name, content) in ZSH_FILES {
            assert_eq!(
                std::fs::read_to_string(dir.join(name)).unwrap(),
                content,
                "{name}"
            );
        }

        // Without a ZDOTDIR of the user's (or with ours, inherited), the
        // variable is passed empty rather than left to chance.
        let spec = TestHost::new(LINUX).prepare(&zsh, None, true, None);
        assert_eq!(env_of(&spec, "PSST_USER_ZDOTDIR"), Some(""));
        assert_eq!(env_of(&spec, INIT_COMMAND_VAR), None);
        let host = TestHost::new(LINUX);
        let ours = host.script_root.join("zsh");
        let host = host.var("ZDOTDIR", ours.to_str().unwrap());
        assert_eq!(
            env_of(&host.prepare(&zsh, None, true, None), "PSST_USER_ZDOTDIR"),
            Some("")
        );

        // A ZDOTDIR that can't be passed on intact: zsh starts without integration.
        let odd = TestHost::new(LINUX).var("ZDOTDIR", "/home/me/caf\u{fffd}");
        assert_eq!(
            env_of(&odd.prepare(&zsh, None, true, None), "ZDOTDIR"),
            None
        );

        // Integration off: untouched, and the command is typed instead.
        let spec = host.prepare(&zsh, None, false, Some("make test"));
        assert_eq!(spec.args, ["-l"]);
        assert_eq!(env_of(&spec, "ZDOTDIR"), None);
        assert_eq!(env_of(&spec, INIT_COMMAND_VAR), None);
        assert_eq!(spec.pending_input.as_deref(), Some("make test\r"));
    }

    #[test]
    fn bash_uses_rcfile() {
        let host = TestHost::new(LINUX);
        let script = host.script_root.join("bash").join("psst.bash");
        let bash = profile("/bin/bash", &[], ShellKind::Bash);
        let spec = host.prepare(&bash, None, true, Some("  ls -la \n"));
        assert_eq!(spec.args, ["--rcfile", script.to_str().unwrap(), "-i"]);
        assert_eq!(env_of(&spec, "PSST_BASH_LOGIN"), Some(""));
        assert_eq!(env_of(&spec, INIT_COMMAND_VAR), Some("ls -la"));
        assert_eq!(env_of(&spec, "CHERE_INVOKING"), None);
        assert_eq!(spec.pending_input, None);
        assert_eq!(std::fs::read_to_string(&script).unwrap(), BASH_FILES[0].1);

        // macOS login shell: `-l` would make bash ignore --rcfile, so the
        // script gets told to act as one.
        let login = profile("/bin/bash", &["-l"], ShellKind::Bash);
        let spec = TestHost::new(MACOS).prepare(&login, None, true, None);
        assert_eq!(spec.args.len(), 3);
        assert_eq!(
            (spec.args[0].as_str(), spec.args[2].as_str()),
            ("--rcfile", "-i")
        );
        assert_eq!(env_of(&spec, "PSST_BASH_LOGIN"), Some("1"));

        // Git Bash.
        let git_bash = profile(
            r"C:\Program Files\Git\bin\bash.exe",
            &["--login", "-i"],
            ShellKind::Bash,
        );
        let spec = TestHost::new(WINDOWS).prepare(&git_bash, None, true, None);
        assert_eq!(
            (spec.args[0].as_str(), spec.args[2].as_str()),
            ("--rcfile", "-i")
        );
        assert_eq!(env_of(&spec, "PSST_BASH_LOGIN"), Some("1"));
        assert_eq!(env_of(&spec, "CHERE_INVOKING"), Some("1"));

        // Integration off.
        let spec = host.prepare(&login, None, false, Some("ls"));
        assert_eq!(spec.args, ["-l"]);
        assert_eq!(env_of(&spec, "PSST_BASH_LOGIN"), None);
        assert_eq!(spec.pending_input.as_deref(), Some("ls\r"));
    }

    #[test]
    fn fish_uses_init_command() {
        let mut host = TestHost::new(MACOS);
        host.script_root = host
            .dir
            .path()
            .join("it's my config")
            .join("shell-integration");
        let fish = profile("/opt/homebrew/bin/fish", &["-l"], ShellKind::Fish);
        let spec = host.prepare(&fish, None, true, Some("cargo run"));
        let script = host.script_root.join("fish").join("psst.fish");
        // fish single quotes escape `\` and `'` (Windows paths have both).
        let escaped = script.to_str().unwrap().replace('\\', "\\\\").replace('\'', "\\'");
        let source = format!("source '{escaped}'");
        assert_eq!(spec.args, ["-l", "--init-command", source.as_str()]);
        assert_eq!(env_of(&spec, INIT_COMMAND_VAR), Some("cargo run"));
        assert_eq!(spec.pending_input, None);
        assert_eq!(std::fs::read_to_string(&script).unwrap(), FISH_FILES[0].1);

        // Integration off: fish still runs the command itself.
        let spec = host.prepare(&fish, None, false, Some("cargo run"));
        assert_eq!(spec.args, ["-l", "--init-command", "cargo run"]);
        assert_eq!(env_of(&spec, INIT_COMMAND_VAR), None);
        assert_eq!(spec.pending_input, None);
        assert_eq!(host.prepare(&fish, None, false, None).args, ["-l"]);
    }

    #[test]
    fn powershell_gets_an_inline_script() {
        for (program, kind) in [
            ("pwsh.exe", ShellKind::Pwsh),
            ("powershell.exe", ShellKind::PowerShell),
        ] {
            let host = TestHost::new(WINDOWS);
            let spec = host.prepare(
                &profile(program, &["-NoLogo"], kind),
                None,
                true,
                Some("npm test"),
            );
            assert_eq!(spec.args[..3], ["-NoLogo", "-NoExit", "-Command"]);
            assert_eq!(spec.args.len(), 4);
            assert_eq!(spec.args[3], powershell_command());
            assert_eq!(env_of(&spec, INIT_COMMAND_VAR), Some("npm test"));
            assert_eq!(spec.pending_input, None);
            assert!(
                !host.script_root.exists(),
                "PowerShell needs no script files"
            );

            let spec = host.prepare(
                &profile(program, &["-NoLogo"], kind),
                None,
                false,
                Some("npm test"),
            );
            assert_eq!(spec.args, ["-NoLogo", "-NoExit", "-Command", "npm test"]);
            assert_eq!(env_of(&spec, INIT_COMMAND_VAR), None);
            assert_eq!(spec.pending_input, None);
            assert_eq!(
                host.prepare(&profile(program, &["-NoLogo"], kind), None, false, None)
                    .args,
                ["-NoLogo"]
            );
        }
        // `-Login` (macOS) stays first.
        let spec = TestHost::new(MACOS).prepare(
            &profile("pwsh", &["-Login", "-NoLogo"], ShellKind::Pwsh),
            None,
            true,
            None,
        );
        assert_eq!(spec.args[..4], ["-Login", "-NoLogo", "-NoExit", "-Command"]);
        assert_eq!(spec.args.len(), 5);
    }

    #[test]
    fn powershell_script_is_one_safe_argument() {
        let command = powershell_command();
        assert!(
            !command.contains('"'),
            "double quotes would need escaping on the Windows command line"
        );
        assert!(!command.contains('\n') && !command.contains('\r'));
        assert!(!command.ends_with('\\'));
        assert!(
            !command.contains("<#"),
            "block comments are not supported by the minifier"
        );
        assert!(
            command.len() < 8000,
            "must stay well below the Windows command-line limit"
        );
        assert!(
            command.contains("]133;A")
                && command.contains("]133;D;")
                && command.contains("]7;file://")
        );
        // No comment made it through, and no `else` got separated from its brace.
        for line in POWERSHELL_SCRIPT.lines().map(str::trim) {
            assert!(!line.contains(" # "), "trailing comment: {line}");
            assert!(
                !line.starts_with("else") && !line.starts_with("catch"),
                "must follow its brace: {line}"
            );
        }
        assert!(!command.contains("; else") && !command.contains("; catch"));
    }

    #[test]
    fn powershell_minifier() {
        let source = "# comment\r\nif ($a) {\r\n    $b = 1\r\n\r\n    # inner\r\n    $c = @(\r\n        1,\r\n        2\r\n    )\r\n} else {\r\n    $d |\r\n        Out-Null\r\n}\r\n$e\r\n";
        assert_eq!(
            minify_powershell(source),
            "if ($a) { $b = 1; $c = @( 1, 2; ); } else { $d | Out-Null; }; $e"
        );
        assert_eq!(minify_powershell(""), "");
        assert_eq!(minify_powershell("# only\n\n"), "");
    }

    #[test]
    fn cmd_gets_a_prompt() {
        let cmd = profile("cmd.exe", &[], ShellKind::Cmd);
        let spec = TestHost::new(WINDOWS).prepare(&cmd, None, true, Some("dir"));
        assert_eq!(
            env_of(&spec, "PROMPT"),
            Some(r"$E]133;D$E\$E]133;A$E\$E]7;file://testhost/$P$E\$P$G$E]133;B$E\")
        );
        assert!(spec.args.is_empty());
        // cmd can't run a command and stay open without quoting trouble: type it.
        assert_eq!(spec.pending_input.as_deref(), Some("dir\r"));

        // The user's own prompt is kept inside the marks.
        let spec = TestHost::new(WINDOWS)
            .var("PROMPT", "$T $P$G")
            .prepare(&cmd, None, true, None);
        assert_eq!(
            env_of(&spec, "PROMPT"),
            Some(r"$E]133;D$E\$E]133;A$E\$E]7;file://testhost/$P$E\$T $P$G$E]133;B$E\")
        );
        assert_eq!(cmd_prompt(Some(""), "h"), cmd_prompt(None, "h"));
        // Already marked (by the user, or a nested Psst): left alone.
        let marked = r"$E]133;A$E\$P$G";
        assert_eq!(cmd_prompt(Some(marked), "h"), marked);
        // A host name that could break the prompt is left out.
        assert!(cmd_prompt(None, "bad$host").contains("file:///$P"));

        let spec = TestHost::new(WINDOWS).prepare(&cmd, None, false, None);
        assert_eq!(env_of(&spec, "PROMPT"), None);
    }

    #[test]
    fn wsl_start_directory_and_environment() {
        let wsl = profile("wsl.exe", &["-d", "Ubuntu", "--cd", "~"], ShellKind::Wsl);
        let host = TestHost::new(WINDOWS);
        let spec = host.prepare(&wsl, None, true, Some("htop"));
        assert_eq!(spec.args, ["-d", "Ubuntu", "--cd", "~"]);
        assert_eq!(
            env_of(&spec, "WSLENV"),
            Some("COLORTERM:TERM_PROGRAM:TERM_PROGRAM_VERSION")
        );
        assert_eq!(spec.pending_input.as_deref(), Some("htop\r"));

        // An existing (Windows) directory.
        let dir = host.dir.path().join("project");
        std::fs::create_dir(&dir).unwrap();
        let spec = host.prepare(&wsl, Some(&dir), true, None);
        assert_eq!(spec.args, ["-d", "Ubuntu", "--cd", dir.to_str().unwrap()]);
        // A directory inside the distribution, as its shell reported it.
        let spec = host.prepare(&wsl, Some(Path::new("/home/me/src")), true, None);
        assert_eq!(spec.args, ["-d", "Ubuntu", "--cd", "/home/me/src"]);
        // Something that no longer exists.
        let spec = host.prepare(&wsl, Some(Path::new(r"C:\no\such\dir")), true, None);
        assert_eq!(spec.args, ["-d", "Ubuntu", "--cd", "~"]);

        // An existing WSLENV is extended, not replaced or duplicated.
        let spec = TestHost::new(WINDOWS)
            .var("WSLENV", "FOO/p:TERM_PROGRAM/u")
            .prepare(&wsl, None, true, None);
        assert_eq!(
            env_of(&spec, "WSLENV"),
            Some("FOO/p:TERM_PROGRAM/u:COLORTERM:TERM_PROGRAM_VERSION")
        );
        let spec = TestHost::new(WINDOWS)
            .var("WSLENV", "FOO:")
            .prepare(&wsl, None, true, None);
        assert_eq!(
            env_of(&spec, "WSLENV"),
            Some("FOO:COLORTERM:TERM_PROGRAM:TERM_PROGRAM_VERSION")
        );

        // A profile without `--cd` keeps its arguments.
        let bare = profile("wsl.exe", &["-d", "Ubuntu"], ShellKind::Wsl);
        assert_eq!(
            host.prepare(&bare, Some(&dir), true, None).args,
            ["-d", "Ubuntu"]
        );
        let dangling = profile("wsl.exe", &["--cd"], ShellKind::Wsl);
        assert_eq!(
            host.prepare(&dangling, Some(&dir), true, None).args,
            ["--cd"]
        );
    }

    #[test]
    fn shells_without_integration() {
        let host = TestHost::new(LINUX);
        // nu runs the command itself.
        let nu = profile("/usr/bin/nu", &[], ShellKind::Nu);
        let spec = host.prepare(&nu, None, true, Some("ls | length"));
        assert_eq!(spec.args, ["--execute", "ls | length"]);
        assert_eq!(spec.pending_input, None);
        assert!(host.prepare(&nu, None, true, None).args.is_empty());
        // sh and unknown shells get it typed.
        for kind in [ShellKind::Sh, ShellKind::Other] {
            let spec = host.prepare(&profile("/bin/x", &[], kind), None, true, Some("ls"));
            assert!(spec.args.is_empty());
            assert_eq!(spec.pending_input.as_deref(), Some("ls\r"));
            assert_eq!(spec.env.len(), 4, "only the base environment");
        }
        assert!(
            !host.script_root.exists(),
            "nothing to write for these shells"
        );
    }

    #[test]
    fn blank_initial_command_is_no_command() {
        let host = TestHost::new(LINUX);
        for kind in [
            ShellKind::Bash,
            ShellKind::Fish,
            ShellKind::Nu,
            ShellKind::Sh,
            ShellKind::Pwsh,
        ] {
            for integration in [false, true] {
                let p = profile("x", &[], kind);
                let blank = host.prepare(&p, None, integration, Some(" \t\n"));
                assert_eq!(blank, host.prepare(&p, None, integration, None), "{kind:?}");
                assert_eq!(blank.pending_input, None);
                assert_eq!(env_of(&blank, INIT_COMMAND_VAR), None);
            }
        }
    }

    #[test]
    fn nul_bytes_in_the_initial_command_are_dropped() {
        let host = TestHost::new(LINUX);
        let spec = host.prepare(
            &profile("/bin/bash", &[], ShellKind::Bash),
            None,
            true,
            Some("echo a\0b"),
        );
        assert_eq!(env_of(&spec, INIT_COMMAND_VAR), Some("echo ab"));
        let spec = host.prepare(
            &profile("/bin/sh", &[], ShellKind::Sh),
            None,
            true,
            Some("\0"),
        );
        assert_eq!(spec.pending_input, None);
    }

    #[test]
    fn profiles_with_custom_arguments_are_left_alone() {
        let host = TestHost::new(LINUX);
        let cases = [
            profile("/bin/bash", &["--norc"], ShellKind::Bash),
            profile("/bin/bash", &["-c", "htop"], ShellKind::Bash),
            profile("/bin/zsh", &["-f"], ShellKind::Zsh),
            profile("/usr/bin/fish", &["--private"], ShellKind::Fish),
            profile("pwsh", &["-NoProfile"], ShellKind::Pwsh),
            profile("pwsh", &["-File", "x.ps1"], ShellKind::Pwsh),
            profile("nu", &["--no-config-file"], ShellKind::Nu),
        ];
        for p in cases {
            let spec = host.prepare(&p, None, true, Some("ls"));
            assert_eq!(spec.args, p.args, "{:?}", p.args);
            assert_eq!(spec.env.len(), 4, "only the base environment: {:?}", p.args);
            assert_eq!(spec.pending_input.as_deref(), Some("ls\r"));
        }
        // PowerShell flags are matched without case.
        let spec = host.prepare(
            &profile("pwsh", &["-nologo"], ShellKind::Pwsh),
            None,
            true,
            None,
        );
        assert!(spec.args.contains(&"-Command".to_string()));
    }

    #[test]
    fn scripts_are_only_rewritten_when_they_differ() {
        let host = TestHost::new(LINUX);
        let bash = profile("/bin/bash", &[], ShellKind::Bash);
        let script = host.script_root.join("bash").join("psst.bash");
        host.prepare(&bash, None, true, None);

        // Preparing again must not touch the file.
        let modified = std::fs::metadata(&script).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let spec = host.prepare(&bash, None, true, None);
        assert_eq!(spec.args[0], "--rcfile");
        assert_eq!(
            std::fs::metadata(&script).unwrap().modified().unwrap(),
            modified
        );
        let leftovers: Vec<_> = std::fs::read_dir(script.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(leftovers, ["psst.bash"], "no temp files left behind");

        // Outdated or tampered content is replaced.
        std::fs::write(&script, "echo old version\n").unwrap();
        host.prepare(&bash, None, true, None);
        assert_eq!(std::fs::read_to_string(&script).unwrap(), BASH_FILES[0].1);
        // A deleted file comes back.
        std::fs::remove_file(&script).unwrap();
        host.prepare(&bash, None, true, None);
        assert!(script.is_file());
    }

    #[test]
    fn crlf_checkouts_still_install_lf_scripts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("script.sh");
        write_if_changed(&path, "a\r\nb\r\n").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"a\nb\n");
        for (_, content) in BASH_FILES.iter().chain(&FISH_FILES).chain(&ZSH_FILES) {
            assert!(!content.is_empty());
        }
    }

    #[test]
    fn unusable_script_location_falls_back() {
        let bash = profile("/bin/bash", &[], ShellKind::Bash);
        let fish = profile("/usr/bin/fish", &[], ShellKind::Fish);

        // A location whose path can't be written into a command line.
        let mut host = TestHost::new(LINUX);
        host.script_root = host.dir.path().join("bad\nname");
        let fallback = host.dir.path().join("fallback");
        host.fallback = Some(fallback.clone());
        let spec = host.prepare(&fish, None, true, None);
        assert!(
            // fish-quoted, so Windows backslashes come doubled.
            spec.args[1].contains(&fallback.to_str().unwrap().replace('\\', "\\\\")),
            "{:?}",
            spec.args
        );
        assert!(!host.script_root.exists());
        assert!(fallback.join("fish").join("psst.fish").is_file());

        // A location that can't be written (a file is in the way).
        let mut host = TestHost::new(LINUX);
        std::fs::write(host.dir.path().join("blocker"), "").unwrap();
        host.script_root = host.dir.path().join("blocker").join("shell-integration");
        host.fallback = Some(fallback.clone());
        let spec = host.prepare(&bash, None, true, None);
        assert_eq!(
            spec.args[1],
            fallback.join("bash").join("psst.bash").to_str().unwrap()
        );

        // Nowhere to write at all: the shell starts plain, command typed.
        host.fallback = None;
        for p in [&bash, &profile("/bin/zsh", &["-l"], ShellKind::Zsh)] {
            let spec = host.prepare(p, None, true, Some("ls"));
            assert_eq!(spec.args, p.args);
            assert_eq!(spec.env.len(), 4, "{:?}", spec.env);
            assert_eq!(spec.pending_input.as_deref(), Some("ls\r"));
        }
        // fish still has its own way to run the command.
        let spec = host.prepare(&fish, None, true, Some("ls"));
        assert_eq!(spec.args, ["--init-command", "ls"]);
        assert_eq!(spec.pending_input, None);
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_script_location_falls_back() {
        use std::os::unix::ffi::OsStrExt;
        let mut host = TestHost::new(LINUX);
        host.script_root = host
            .dir
            .path()
            .join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        let spec = host.prepare(&profile("/bin/zsh", &[], ShellKind::Zsh), None, true, None);
        assert_eq!(env_of(&spec, "ZDOTDIR"), None);
        assert!(!host.script_root.exists());
    }

    #[test]
    fn private_temp_root_is_created_once() {
        let first = private_temp_root().expect("temp dir is writable in tests");
        assert!(first.is_dir());
        assert_eq!(private_temp_root(), Some(first.clone()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&first).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        let _ = std::fs::remove_dir_all(first);
    }

    #[test]
    fn public_entry_point() {
        // Integration off, so nothing is written to the real config directory.
        let sh = profile("/bin/sh", &[], ShellKind::Sh);
        let spec = prepare_launch(
            &sh,
            Some(Path::new("/definitely/not/here")),
            false,
            Some("echo hi"),
        )
        .unwrap();
        assert_eq!(spec.program, Path::new("/bin/sh"));
        assert_eq!(spec.pending_input.as_deref(), Some("echo hi\r"));
        assert_eq!(spec.cwd, dirs::home_dir().filter(|h| h.is_dir()));
        assert_eq!(env_of(&spec, "TERM_PROGRAM"), Some("Psst"));
    }

    // -- The scripts themselves ------------------------------------------------

    /// Path of a shell to test against: `$PSST_TEST_<NAME>` or from PATH.
    pub(crate) fn test_shell(name: &str) -> Option<PathBuf> {
        let var = format!("PSST_TEST_{}", name.to_uppercase());
        match std::env::var_os(var) {
            Some(path) if !path.is_empty() => Some(PathBuf::from(path)),
            _ => which::which(name).ok(),
        }
    }

    fn script_path(relative: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/shell/scripts")
            .join(relative)
    }

    fn assert_syntax_ok(shell: &Path, args: &[&str], script: &Path) {
        let output = crate::util::command(shell)
            .args(args)
            .arg(script)
            .output()
            .expect("run shell");
        assert!(
            output.status.success(),
            "{} rejects {}:\n{}",
            shell.display(),
            script.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn bash_script_syntax() {
        let Some(bash) = test_shell("bash") else {
            eprintln!("skipped: bash not found");
            return;
        };
        assert_syntax_ok(&bash, &["-n"], &script_path("psst.bash"));
    }

    #[test]
    fn fish_script_syntax() {
        let Some(fish) = test_shell("fish") else {
            eprintln!("skipped: fish not found");
            return;
        };
        assert_syntax_ok(&fish, &["-n"], &script_path("psst.fish"));
    }

    #[test]
    fn zsh_script_syntax() {
        let Some(zsh) = test_shell("zsh") else {
            eprintln!("skipped: zsh not found");
            return;
        };
        for (name, _) in ZSH_FILES {
            assert_syntax_ok(&zsh, &["-n"], &script_path("zsh").join(name));
        }
    }

    #[test]
    fn powershell_script_syntax() {
        let Some(pwsh) = test_shell("pwsh") else {
            eprintln!("skipped: pwsh not found");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("minified.ps1");
        std::fs::write(&file, powershell_command()).unwrap();
        let check = "$errors = $null; $tokens = $null; \
            [void][System.Management.Automation.Language.Parser]::ParseFile($env:PSST_TEST_SCRIPT, [ref]$tokens, [ref]$errors); \
            $errors | ForEach-Object { [Console]::Error.WriteLine($_.ToString()) }; exit $errors.Count";
        let output = crate::util::command(&pwsh)
            .args(["-NoProfile", "-NonInteractive", "-Command", check])
            .env("PSST_TEST_SCRIPT", &file)
            .output()
            .expect("run pwsh");
        assert!(
            output.status.success(),
            "parse errors:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn scripts_have_no_carriage_returns_or_tabs() {
        let all = BASH_FILES
            .iter()
            .chain(&FISH_FILES)
            .chain(&ZSH_FILES)
            .chain(&[("psst.ps1", POWERSHELL_SCRIPT)]);
        for (name, content) in all {
            // (CRLF from a Windows checkout is tolerated and stripped at install time.)
            assert!(
                !content.replace("\r\n", "\n").contains('\r'),
                "{name} has a stray CR"
            );
            assert!(!content.contains('\t'), "{name} has a tab");
            assert!(
                content.is_ascii(),
                "{name} must be ASCII so no shell misreads it"
            );
        }
    }
}

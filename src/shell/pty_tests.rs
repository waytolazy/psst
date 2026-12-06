//! End-to-end tests: real shells in a real PTY, launched exactly as
//! [`prepare`](super::integration::prepare) says, with their output fed to
//! [`OscScanner`]. Each test is skipped when its shell is not installed.
//!
//! `BENCHLAB_TEST_<SHELL>` (e.g. `BENCHLAB_TEST_BASH=/opt/bash-3.2/bin/bash`) picks
//! the binary to test instead of the one on `PATH`.

use super::integration::tests::{profile, test_shell, TestHost};
use super::integration::Platform;
use super::{quote_path, LaunchSpec, OscScanner, ShellEvent, ShellKind};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// How long to wait for a shell to get somewhere before failing the test.
const TIMEOUT: Duration = Duration::from_secs(40);

/// A shell running in a PTY.
struct Session {
    child: Box<dyn Child + Send + Sync>,
    writer: Box<dyn Write + Send>,
    output_rx: Receiver<Vec<u8>>,
    scanner: OscScanner,
    events: Vec<ShellEvent>,
    output: Vec<u8>,
    /// How much of `output` has been searched for terminal queries.
    answered: usize,
    _master: Box<dyn MasterPty + Send>,
}

impl Session {
    /// Spawn `spec` the way the terminal pane does, with `HOME` (and the XDG
    /// directories) pointing into `home` so the developer's own shell
    /// configuration can't influence the test.
    fn spawn(spec: &LaunchSpec, home: &Path) -> Session {
        let pty = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 200,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");
        let mut command = CommandBuilder::new(&spec.program);
        command.args(&spec.args);
        command.env("HOME", home);
        command.env("XDG_CONFIG_HOME", home.join(".config"));
        command.env("XDG_DATA_HOME", home.join(".local/share"));
        command.env("XDG_CACHE_HOME", home.join(".cache"));
        for name in [
            "PROMPT_COMMAND",
            "PS0",
            "PS1",
            "ENV",
            "BASH_ENV",
            "HISTFILE",
            "ZDOTDIR",
            "VTE_VERSION",
        ] {
            command.env_remove(name);
        }
        for (name, value) in &spec.env {
            command.env(name, value);
        }
        if let Some(cwd) = &spec.cwd {
            command.cwd(cwd);
        }
        let child = pty.slave.spawn_command(command).expect("spawn shell");
        drop(pty.slave);

        let mut reader = pty.master.try_clone_reader().expect("pty reader");
        let writer = pty.master.take_writer().expect("pty writer");
        let (tx, output_rx) = channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Session {
            child,
            writer,
            output_rx,
            scanner: OscScanner::new(),
            events: Vec::new(),
            output: Vec::new(),
            answered: 0,
            _master: pty.master,
        }
    }

    fn send(&mut self, text: &str) {
        self.writer
            .write_all(text.as_bytes())
            .expect("write to pty");
        self.writer.flush().expect("flush pty");
    }

    /// Everything the shell has printed, as text.
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.output).into_owned()
    }

    fn count(&self, event: &ShellEvent) -> usize {
        self.events.iter().filter(|e| *e == event).count()
    }

    fn absorb(&mut self, chunk: &[u8]) {
        let events = self.scanner.feed(chunk);
        self.events.extend(events);
        self.output.extend_from_slice(chunk);
        self.answer_terminal_queries();
    }

    /// Read output until `done` holds; panic with a transcript on timeout.
    fn wait_until(&mut self, what: &str, done: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self
                .output_rx
                .recv_timeout(left.min(Duration::from_millis(200)))
            {
                Ok(chunk) => self.absorb(&chunk),
                Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
                Err(_) => panic!(
                    "gave up waiting for {what}\nevents: {:#?}\noutput: {}",
                    self.events,
                    self.text().escape_debug()
                ),
            }
        }
    }

    /// Keep reading until the shell has been quiet for a moment.
    fn settle(&mut self) {
        while let Ok(chunk) = self.output_rx.recv_timeout(Duration::from_millis(250)) {
            self.absorb(&chunk);
        }
    }

    /// Reply to the queries fish and PowerShell block on at startup, as a
    /// terminal emulator would.
    fn answer_terminal_queries(&mut self) {
        const QUERIES: [(&[u8], &str); 3] = [
            (b"\x1b[6n", "\x1b[1;1R"),
            (b"\x1b[c", "\x1b[?62;22c"),
            (b"\x1b[0c", "\x1b[?62;22c"),
        ];
        loop {
            let pending = &self.output[self.answered..];
            let first = QUERIES
                .iter()
                .filter_map(|(query, reply)| {
                    let at = pending.windows(query.len()).position(|w| w == *query)?;
                    Some((at + query.len(), *reply))
                })
                .min_by_key(|(end, _)| *end);
            let Some((end, reply)) = first else {
                break;
            };
            self.answered += end;
            self.send(reply);
        }
        // Keep a few bytes in case a query is split across reads.
        self.answered = self.answered.max(self.output.len().saturating_sub(3));
    }

    /// Wait for the next prompt after the `n` already seen.
    fn wait_for_prompt(&mut self, n: usize) {
        self.wait_until(&format!("prompt #{}", n + 1), |s| {
            s.count(&ShellEvent::PromptStart) > n
        });
    }

    /// Type `line`, press Enter and wait for the prompt that follows.
    /// Returns the events the command produced.
    fn run(&mut self, line: &str) -> Vec<ShellEvent> {
        let prompts = self.count(&ShellEvent::PromptStart);
        let first_new = self.events.len();
        self.send(line);
        self.send("\r");
        self.wait_for_prompt(prompts);
        // Let the rest of the prompt (its text and end mark) arrive.
        self.settle();
        self.events[first_new..].to_vec()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The screen lines after rendering `output` with the terminal emulator the
/// app uses (tall enough that nothing scrolls away).
fn rendered(output: &[u8]) -> Vec<String> {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::Processor;

    let mut term = Term::new(Config::default(), &TermSize::new(200, 400), VoidListener);
    let mut parser: Processor = Processor::new();
    parser.advance(&mut term, output);
    let mut lines: Vec<String> = Vec::new();
    for cell in term.grid().display_iter() {
        let row = usize::try_from(cell.point.line.0).unwrap_or_default();
        if lines.len() <= row {
            lines.resize(row + 1, String::new());
        }
        lines[row].push(cell.c);
    }
    lines
        .iter()
        .map(|line| line.trim_end().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

/// Integration must be invisible: on screen there is the user's prompt and
/// what they typed, and no trace of our escape sequences.
fn assert_clean_screen(session: &Session, expected_line: &str) {
    let lines = rendered(&session.output);
    assert!(
        lines.iter().any(|line| line == expected_line),
        "no line {expected_line:?} in {lines:#?}"
    );
    for line in &lines {
        assert!(
            !line.contains("133;") && !line.contains("7;file:"),
            "escape sequence leaked: {line:?}"
        );
        assert!(!line.contains("__benchlab"), "internal name leaked: {line:?}");
    }
}

fn finished(code: i32) -> ShellEvent {
    ShellEvent::CommandFinished {
        exit_code: Some(code),
    }
}

/// `needle` occurs in `haystack` in order (not necessarily adjacent).
fn in_order(haystack: &[ShellEvent], needle: &[ShellEvent]) -> bool {
    let mut rest = haystack.iter();
    needle.iter().all(|n| rest.any(|h| h == n))
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
    std::fs::write(path, content).expect("write file");
}

/// A directory with an awkward name, canonicalised (shells report physical
/// or logical paths; the temp dir may be a symlink on macOS).
fn awkward_dir(host: &TestHost) -> PathBuf {
    let dir = host
        .dir
        .path()
        .canonicalize()
        .expect("canonical temp dir")
        .join("my dir é 100%");
    std::fs::create_dir_all(&dir).expect("create dir");
    dir
}

/// The scenario every integrated shell must pass: prompts are marked, the
/// working directory is tracked (through an awkward path), exit codes are
/// reported, and `$?` and the user's prompt are untouched.
///
/// `status_var` is how the shell spells "exit status of the last command".
fn exercise(
    session: &mut Session,
    host: &TestHost,
    kind: ShellKind,
    prompt: &str,
    status_var: &str,
) {
    session.wait_for_prompt(0);

    let events = session.run("cd /tmp");
    assert!(
        events.contains(&ShellEvent::Cwd("/tmp".into())),
        "cd /tmp: {events:?}"
    );
    assert!(
        in_order(
            &events,
            &[
                ShellEvent::CommandExecuted,
                finished(0),
                ShellEvent::PromptStart
            ]
        ),
        "{events:?}"
    );

    let events = session.run("false");
    assert!(
        in_order(
            &events,
            &[
                ShellEvent::CommandExecuted,
                finished(1),
                ShellEvent::PromptStart
            ]
        ),
        "false: {events:?}"
    );

    // `$?` as the user sees it: the command line right after `false`.
    session.run("false");
    let events = session.run(&format!("echo \"status=<{status_var}>\""));
    assert!(
        session.text().contains("status=<1>"),
        "$? was clobbered: {}",
        session.text().escape_debug()
    );
    assert!(events.contains(&finished(0)), "{events:?}");

    // A directory that needs percent-encoding, entered via quote_path.
    let dir = awkward_dir(host);
    let events = session.run(&format!("cd {}", quote_path(&dir, kind)));
    assert!(
        events.contains(&ShellEvent::Cwd(dir.clone())),
        "cd {dir:?}: {events:?}"
    );

    // An empty command line runs nothing and finishes nothing.
    let events = session.run("");
    assert!(
        !events.contains(&ShellEvent::CommandExecuted),
        "empty line: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, ShellEvent::CommandFinished { .. })),
        "empty line: {events:?}"
    );

    assert!(
        session.text().contains(prompt),
        "the user's prompt {prompt:?} is gone: {}",
        session.text().escape_debug()
    );
}

// -- bash ---------------------------------------------------------------------

const BASHRC: &str = r#"
PS1='USERPROMPT[\W]> '
user_hook() { USER_HOOK_SAW=$?; }
PROMPT_COMMAND='user_hook'
alias printf='echo ALIASED-PRINTF'
alias local='echo ALIASED-LOCAL'
"#;

#[test]
fn bash_integration() {
    let Some(bash) = test_shell("bash") else {
        eprintln!("skipped: bash not found");
        return;
    };
    let host = TestHost::new(Platform::Linux);
    write(&host.home().join(".bashrc"), BASHRC);
    let spec = host.prepare(
        &profile(&bash.to_string_lossy(), &[], ShellKind::Bash),
        None,
        true,
        None,
    );
    let mut session = Session::spawn(&spec, &host.home());
    exercise(&mut session, &host, ShellKind::Bash, "USERPROMPT[", "$?");

    // Prompt end marks follow prompt starts.
    assert!(in_order(
        &session.events,
        &[ShellEvent::PromptStart, ShellEvent::CommandStart]
    ));
    // The user's PROMPT_COMMAND still runs, and sees the command's status.
    session.run("(exit 42)");
    session.run("echo \"hook=<$USER_HOOK_SAW>\"");
    assert!(
        session.text().contains("hook=<42>"),
        "{}",
        session.text().escape_debug()
    );
    // `$_` survives our hooks.
    session.run("true last-arg-value");
    session.run("echo \"underscore=<$_>\"");
    assert!(
        session.text().contains("underscore=<last-arg-value>"),
        "{}",
        session.text().escape_debug()
    );
    // Nothing of ours leaks into the environment of child processes.
    session.run("env | grep -c -E '^BENCHLAB_(INIT|BASH|USER)'; echo \"leak-check-done\"");
    assert!(
        session.text().contains("0\r\nleak-check-done"),
        "{}",
        session.text().escape_debug()
    );
    assert!(
        !session.text().contains("ALIASED"),
        "user aliases broke the hooks"
    );
    assert_clean_screen(&session, "USERPROMPT[tmp]> false");
}

#[test]
fn bash_login_shell_and_initial_command() {
    let Some(bash) = test_shell("bash") else {
        eprintln!("skipped: bash not found");
        return;
    };
    let host = TestHost::new(Platform::MacOs);
    write(
        &host.home().join(".bash_profile"),
        "echo profile-was-read\nPS1='LOGIN> '\n",
    );
    write(
        &host.home().join(".bashrc"),
        "echo bashrc-must-not-be-read\n",
    );
    let login = profile(&bash.to_string_lossy(), &["-l"], ShellKind::Bash);
    let spec = host.prepare(&login, None, true, Some("echo init-$((40 + 2)); (exit 3)"));
    assert_eq!(spec.pending_input, None);
    let mut session = Session::spawn(&spec, &host.home());
    session.wait_for_prompt(0);
    let text = session.text();
    assert!(text.contains("profile-was-read"), "{}", text.escape_debug());
    assert!(
        !text.contains("bashrc-must-not-be-read"),
        "{}",
        text.escape_debug()
    );
    assert!(text.contains("init-42"), "{}", text.escape_debug());
    // The initial command is reported like a typed one, before the first prompt.
    assert!(
        in_order(
            &session.events,
            &[
                ShellEvent::CommandExecuted,
                finished(3),
                ShellEvent::PromptStart
            ]
        ),
        "{:?}",
        session.events
    );
    assert_eq!(session.count(&ShellEvent::CommandExecuted), 1);
    // It is in the history, and its variable is gone.
    session.run("history | grep -c 'init-' ; echo \"var=<${BENCHLAB_INIT_COMMAND-unset}> login=<${BENCHLAB_BASH_LOGIN-unset}>\"");
    let text = session.text();
    assert!(
        text.contains("2\r\nvar=<unset> login=<unset>"),
        "{}",
        text.escape_debug()
    );
    session.run("false");
    assert_eq!(
        session
            .events
            .iter()
            .rev()
            .find(|e| matches!(e, ShellEvent::CommandFinished { .. })),
        Some(&finished(1))
    );
}

#[test]
fn bash_without_integration_gets_the_command_typed() {
    let Some(bash) = test_shell("bash") else {
        eprintln!("skipped: bash not found");
        return;
    };
    let host = TestHost::new(Platform::Linux);
    write(&host.home().join(".bashrc"), "PS1='PLAIN> '\n");
    let spec = host.prepare(
        &profile(&bash.to_string_lossy(), &[], ShellKind::Bash),
        None,
        false,
        Some("echo typed-$((40 + 2))"),
    );
    let mut session = Session::spawn(&spec, &host.home());
    session.send(
        spec.pending_input
            .as_deref()
            .expect("command must be typed"),
    );
    session.wait_until("typed command output", |s| s.text().contains("typed-42"));
    assert_eq!(session.events, Vec::new(), "a plain shell emits no marks");
}

// -- zsh ----------------------------------------------------------------------

#[test]
fn zsh_integration() {
    let Some(zsh) = test_shell("zsh") else {
        eprintln!("skipped: zsh not found");
        return;
    };
    let host = TestHost::new(Platform::MacOs);
    let home = host.home();
    // A user who keeps their zsh files in ~/.config/zsh via ~/.zshenv.
    write(&home.join(".zshenv"), "ZDOTDIR=$HOME/.config/zsh\n");
    write(
        &home.join(".config/zsh/.zprofile"),
        "echo zprofile-was-read\n",
    );
    write(&home.join(".config/zsh/.zlogin"), "echo zlogin-was-read\n");
    write(
        &home.join(".config/zsh/.zshrc"),
        "echo \"zshrc-was-read zdotdir=<$ZDOTDIR>\"\n\
         setopt ksh_arrays no_unset sh_word_split\n\
         alias -g print='echo ALIASED-PRINT'\n\
         theme_precmd() { THEME_SAW=$?; PS1='USERPROMPT[%?]%# ' }\n\
         precmd_functions+=(theme_precmd)\n",
    );
    let login = profile(&zsh.to_string_lossy(), &["-l"], ShellKind::Zsh);
    let spec = host.prepare(&login, None, true, None);
    let mut session = Session::spawn(&spec, &home);
    exercise(&mut session, &host, ShellKind::Zsh, "USERPROMPT[", "$?");

    let text = session.text();
    let user_zdotdir = home.join(".config/zsh");
    assert!(
        text.contains("zprofile-was-read") && text.contains("zlogin-was-read"),
        "{}",
        text.escape_debug()
    );
    assert!(
        text.contains(&format!(
            "zshrc-was-read zdotdir=<{}>",
            user_zdotdir.display()
        )),
        "{}",
        text.escape_debug()
    );
    assert!(in_order(
        &session.events,
        &[ShellEvent::PromptStart, ShellEvent::CommandStart]
    ));

    // After startup ZDOTDIR is the user's again, and unexported as they had it.
    session.run(
        "echo \"zdotdir=<$ZDOTDIR> exported=<$(env | grep -c '^ZDOTDIR=')> saw=<$THEME_SAW>\"",
    );
    session.run("(exit 42)");
    session.run("echo \"theme=<$THEME_SAW>\"; env | grep -c -E '^BENCHLAB_(INIT|BASH|USER)'; echo leak-check-done");
    let text = session.text();
    assert!(
        text.contains(&format!(
            "zdotdir=<{}> exported=<0>",
            user_zdotdir.display()
        )),
        "{}",
        text.escape_debug()
    );
    assert!(text.contains("theme=<42>"), "{}", text.escape_debug());
    assert!(
        text.contains("0\r\nleak-check-done"),
        "{}",
        text.escape_debug()
    );
    assert!(!text.contains("ALIASED"), "user aliases broke the hooks");
    assert_clean_screen(&session, "USERPROMPT[0]% false");
}

#[test]
fn zsh_initial_command_exported_zdotdir_and_histfile() {
    let Some(zsh) = test_shell("zsh") else {
        eprintln!("skipped: zsh not found");
        return;
    };
    let mut host = TestHost::new(Platform::Linux);
    let home = host.home();
    let user_zdotdir = home.join("zdot");
    write(
        &user_zdotdir.join(".zshrc"),
        "PS1='Z> '\n[[ -f /nonexistent ]]\n",
    );
    host = host.var("ZDOTDIR", user_zdotdir.to_str().expect("utf-8 temp dir"));
    let spec = host.prepare(
        &profile(&zsh.to_string_lossy(), &[], ShellKind::Zsh),
        None,
        true,
        Some("echo init-$((40 + 2)); typeset -g FROM_INIT=yes; (exit 3)"),
    );
    let ours = host.script_root.join("zsh");
    let mut spec_with_histfile = spec.clone();
    // What macOS's /etc/zshrc does while ZDOTDIR points at our directory.
    spec_with_histfile.env.push((
        "HISTFILE".into(),
        ours.join(".zsh_history").to_string_lossy().into_owned(),
    ));
    let mut session = Session::spawn(&spec_with_histfile, &home);
    session.wait_for_prompt(0);
    assert!(session.text().contains("init-42"));
    assert!(
        in_order(
            &session.events,
            &[
                ShellEvent::CommandExecuted,
                finished(3),
                ShellEvent::PromptStart
            ]
        ),
        "{:?}",
        session.events
    );
    session.run("echo \"zdotdir=<$ZDOTDIR> exported=<$(env | grep -c '^ZDOTDIR=')> init=<$FROM_INIT> var=<${BENCHLAB_INIT_COMMAND-unset}>\"");
    session.run("echo \"histfile=<$HISTFILE>\"; fc -l 1 | grep -c 'init-'");
    let text = session.text();
    assert!(
        text.contains(&format!(
            "zdotdir=<{}> exported=<1> init=<yes> var=<unset>",
            user_zdotdir.display()
        )),
        "{}",
        text.escape_debug()
    );
    // HISTFILE follows the user's ZDOTDIR again, and the initial command is in the history.
    assert!(
        text.contains(&format!(
            "histfile=<{}>\r\n1\r\n",
            user_zdotdir.join(".zsh_history").display()
        )),
        "{}",
        text.escape_debug()
    );
}

// -- fish ---------------------------------------------------------------------

#[test]
fn fish_integration() {
    let Some(fish) = test_shell("fish") else {
        eprintln!("skipped: fish not found");
        return;
    };
    let host = TestHost::new(Platform::Linux);
    let home = host.home();
    write(
        &home.join(".config/fish/config.fish"),
        "function fish_prompt; echo -n \"USERPROMPT[$status]> \"; end\nfunction fish_greeting; end\n",
    );
    let spec = host.prepare(
        &profile(&fish.to_string_lossy(), &[], ShellKind::Fish),
        None,
        true,
        Some("echo init-(math 40 + 2); false"),
    );
    assert_eq!(spec.pending_input, None);
    let mut session = Session::spawn(&spec, &home);
    exercise(
        &mut session,
        &host,
        ShellKind::Fish,
        "USERPROMPT[",
        "$status",
    );
    assert!(session.text().contains("init-42"));
    assert!(
        in_order(
            &session.events,
            &[
                ShellEvent::CommandExecuted,
                finished(1),
                ShellEvent::PromptStart
            ]
        ),
        "{:?}",
        session.events
    );
    session.run("echo \"var=<$BENCHLAB_INIT_COMMAND>\"");
    assert!(session.text().contains("var=<>"));
    assert_clean_screen(&session, "USERPROMPT[0]> false");
}

// -- PowerShell ---------------------------------------------------------------

#[test]
fn powershell_integration() {
    let Some(pwsh) = test_shell("pwsh") else {
        eprintln!("skipped: pwsh not found");
        return;
    };
    let host = TestHost::new(Platform::Linux);
    let home = host.home();
    write(
        &home.join(".config/powershell/Microsoft.PowerShell_profile.ps1"),
        "Set-StrictMode -Version Latest\nfunction prompt { $ok = $?; \"USERPROMPT[$ok]> \" }\n",
    );
    let spec = host.prepare(
        &profile(&pwsh.to_string_lossy(), &["-NoLogo"], ShellKind::Pwsh),
        None,
        true,
        Some("Write-Output \"init-$(40 + 2)\""),
    );
    assert_eq!(spec.pending_input, None);
    let mut session = Session::spawn(&spec, &home);
    session.wait_for_prompt(0);
    assert!(session.text().contains("init-42"));
    assert!(
        in_order(
            &session.events,
            &[
                ShellEvent::CommandExecuted,
                finished(0),
                ShellEvent::PromptStart
            ]
        ),
        "{:?}",
        session.events
    );

    let events = session.run("Set-Location /tmp");
    assert!(
        events.contains(&ShellEvent::Cwd("/tmp".into())),
        "{events:?}"
    );
    assert!(
        in_order(
            &events,
            &[
                ShellEvent::CommandExecuted,
                finished(0),
                ShellEvent::PromptStart
            ]
        ),
        "{events:?}"
    );

    // A failing cmdlet, then a native command's exit code.
    let events = session.run("Get-Item /nonexistent-benchlab-test");
    assert!(events.contains(&finished(1)), "{events:?}");
    let events = session.run("/bin/sh -c 'exit 7'");
    assert!(events.contains(&finished(7)), "{events:?}");
    // The wrapped prompt and the next command line still see `$?`.
    assert!(
        session.text().contains("USERPROMPT[False]> "),
        "{}",
        session.text().escape_debug()
    );
    session.run("\"status=<$?> code=<$LASTEXITCODE>\"");
    assert!(
        session.text().contains("status=<False> code=<7>"),
        "{}",
        session.text().escape_debug()
    );

    let dir = awkward_dir(&host);
    let events = session.run(&format!(
        "Set-Location {}",
        quote_path(&dir, ShellKind::Pwsh)
    ));
    assert!(events.contains(&ShellEvent::Cwd(dir.clone())), "{events:?}");

    let events = session.run("");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, ShellEvent::CommandFinished { .. })),
        "{events:?}"
    );
    assert!(in_order(
        &session.events,
        &[
            ShellEvent::PromptStart,
            ShellEvent::CommandStart,
            ShellEvent::CommandExecuted
        ]
    ));
    // Our hooks leave no trace in `$Error`: only Get-Item's failure is there.
    session.run("\"var=<$env:BENCHLAB_INIT_COMMAND> errors=<$($Error.Count)>\"");
    assert!(
        session.text().contains("var=<> errors=<1>"),
        "{}",
        session.text().escape_debug()
    );
}

// -- nushell ------------------------------------------------------------------

#[test]
fn nushell_runs_the_initial_command_itself() {
    let Some(nu) = test_shell("nu") else {
        eprintln!("skipped: nu not found");
        return;
    };
    let host = TestHost::new(Platform::Linux);
    let spec = host.prepare(
        &profile(&nu.to_string_lossy(), &[], ShellKind::Nu),
        None,
        true,
        Some("print $\"init-(40 + 2)\""),
    );
    assert_eq!(spec.pending_input, None);
    let mut session = Session::spawn(&spec, &host.home());
    session.wait_until("initial command output", |s| s.text().contains("init-42"));
    // …and stays interactive afterwards.
    session.send("print $\"still-(1 + 1)-here\"\r");
    session.wait_until("interactive prompt", |s| s.text().contains("still-2-here"));
}

// -- quoting, verified by the shells themselves ---------------------------------

/// Paths that exercise every quoting rule.
fn nasty_paths() -> Vec<String> {
    [
        "/plain/path.txt",
        "/with space/file name.txt",
        "/it's/a \"quoted\" `tick` path",
        "/dollar/$HOME/${x}/$(echo no)/!bang",
        "/glob/*.rs/what?/[abc]/{a,b}",
        "/unicode/日本語/é/🦀",
        "/back\\slash/trailing\\",
        "/semi;colon&amp|pipe<lt>gt(paren)#hash~tilde^caret%percent",
        "/typographic/it\u{2019}s \u{2018}quoted\u{201a}\u{201b}",
        "~/not-home",
        "-starts-with-dash",
        "name=value",
        "=equals",
        "%percent%",
        "a,b@c+d:e",
        " leading and trailing ",
        "'",
        "''",
        "\\",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Ask `shell` to print the quoted form of each path and compare.
fn assert_round_trip(
    shell: &Path,
    kind: ShellKind,
    paths: &[String],
    script: impl Fn(&str) -> Vec<String>,
) {
    for path in paths {
        let quoted = quote_path(Path::new(path), kind);
        let output = crate::util::command(shell)
            .args(script(&quoted))
            .env("HOME", "/nonexistent-home")
            .env("XDG_CONFIG_HOME", "/nonexistent-home/.config")
            .output()
            .expect("run shell");
        let printed = String::from_utf8_lossy(&output.stdout);
        // A leading `-` is deliberately rewritten to `./-`.
        let expected = if path.starts_with('-') {
            format!("./{path}")
        } else {
            path.clone()
        };
        assert_eq!(
            printed.trim_end_matches(['\r', '\n']),
            expected,
            "{kind:?} read {quoted:?} wrongly (stderr: {})",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn quoting_round_trips_through_posix_shells() {
    let print = |quoted: &str| vec!["-c".to_string(), format!("printf '%s\\n' {quoted}")];
    let mut with_newline = nasty_paths();
    with_newline.push("/new\nline/tab\tbell\x07".into());
    for (name, kind, paths) in [
        ("bash", ShellKind::Bash, &with_newline),
        ("zsh", ShellKind::Zsh, &with_newline),
        ("sh", ShellKind::Sh, &nasty_paths()),
        ("dash", ShellKind::Other, &nasty_paths()),
    ] {
        match test_shell(name) {
            Some(shell) => assert_round_trip(&shell, kind, paths, print),
            None => eprintln!("skipped: {name} not found"),
        }
    }
}

#[test]
fn quoting_keeps_non_utf8_names_in_bash() {
    use std::os::unix::ffi::OsStrExt;
    let Some(bash) = test_shell("bash") else {
        eprintln!("skipped: bash not found");
        return;
    };
    let raw: &[u8] = b"/tmp/caf\xe9 \xff'x";
    let quoted = quote_path(Path::new(std::ffi::OsStr::from_bytes(raw)), ShellKind::Bash);
    let output = crate::util::command(bash)
        .args(["-c", &format!("printf '%s' {quoted}")])
        .output()
        .expect("run bash");
    assert_eq!(output.stdout, raw);
}

#[test]
fn quoting_round_trips_through_fish() {
    let Some(fish) = test_shell("fish") else {
        eprintln!("skipped: fish not found");
        return;
    };
    let print = |quoted: &str| vec!["-c".to_string(), format!("printf '%s\\n' {quoted}")];
    assert_round_trip(&fish, ShellKind::Fish, &nasty_paths(), print);
}

#[test]
fn quoting_round_trips_through_powershell() {
    let Some(pwsh) = test_shell("pwsh") else {
        eprintln!("skipped: pwsh not found");
        return;
    };
    // One process for all paths: PowerShell starts slowly.
    let paths = nasty_paths();
    // As arguments of a command, which is where a dropped path ends up.
    let mut script =
        vec!["function Show-Argument($value) { [Console]::Out.WriteLine($value) }".to_string()];
    script.extend(paths.iter().map(|p| {
        format!(
            "Show-Argument {}",
            quote_path(Path::new(p), ShellKind::Pwsh)
        )
    }));
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("quotes.ps1");
    std::fs::write(&file, script.join("\n")).expect("write script");
    let output = crate::util::command(pwsh)
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(&file)
        .output()
        .expect("run pwsh");
    let printed = String::from_utf8_lossy(&output.stdout);
    let expected: Vec<String> = paths
        .iter()
        .map(|p| {
            if p.starts_with('-') {
                format!("./{p}")
            } else {
                p.clone()
            }
        })
        .collect();
    assert_eq!(
        printed.lines().collect::<Vec<_>>(),
        expected,
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn quoting_round_trips_through_nushell() {
    let Some(nu) = test_shell("nu") else {
        eprintln!("skipped: nu not found");
        return;
    };
    // `^printf` is an external command: the path goes through nu's argument
    // handling (globbing, tilde expansion) exactly as a dropped path would.
    let print = |quoted: &str| {
        vec![
            "--no-config-file".to_string(),
            "-c".to_string(),
            format!("^printf '%s\\n' {quoted}"),
        ]
    };
    let mut paths = nasty_paths();
    paths.push("/new\nline/tab\t".into());
    assert_round_trip(&nu, ShellKind::Nu, &paths, print);
}

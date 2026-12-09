# Psst: rules for contributors (human and agent)

Psst is a terminal-first dev workspace written **100% in Rust** (eframe/egui 0.38
with wgpu, alacritty_terminal, portable-pty). It must ship on **macOS and Windows**
(and Linux). The look is **OLED**: true `#000000` black backgrounds and white/gray
text. Color is used sparingly (errors, diff +/-, terminal ANSI).

## Architecture

- `src/app.rs`: app shell (tab bar, activity bar, sidebar, status bar, overlays, command dispatch, shortcuts).
- `src/workspace.rs`: tabs, split-pane tree, drag and drop of paths onto panes.
- `src/bus.rs`: **the contract**. `AppCommand` (modules → app), `Ctx` (per-frame context passed to every `ui`), `PaneView` (trait for anything living in a pane), `PaneState` (persistence), `DragPaths` (DnD payload).
- `src/theme.rs` / `src/settings.rs`: theme colors and persisted settings (`Settings::load/save`, TOML in `config_dir()`).
- Modules: `term/` (terminal pane), `shell/` (shell detection, integration, OSC scanner), `explorer/`, `editor/`, `git/`, `lsp/`, `preview/`, `settings_ui.rs`, `palette.rs`, `spaces.rs`, `fonts.rs`, `util.rs`.

Modules never call each other for app-level actions. They push an `AppCommand` via
`ctx.send(..)`, and the app dispatches it after the frame.

## Hard rules

0. **Rust only.** All product code, tests and dev tools are Rust (dev tools go in
   `examples/` or `tests/`). No Python or any other language, not even for throwaway
   file editing: use the edit/write tools. The only exceptions are the shell-integration
   scripts injected into the user's shell (zsh/bash/fish/PowerShell, which must be
   written in those shells' languages) and thin `scripts/*.sh` wrappers around cargo.

1. **Stay in your lane.** Only edit the files your task says you own. Do not edit
   `app.rs`, `workspace.rs`, `bus.rs`, `lib.rs`, `main.rs` or other modules. If you
   need a contract change, keep your module compiling against the current contract
   and describe the change you want in your final report. Public signatures in your
   module's stub are the contract: keep them source-compatible (you may add things).
2. **Dependencies:** you may add crates to `[dependencies]` in `Cargo.toml` (pure Rust
   preferred, must build on macOS and Windows without extra system libraries). Append
   them under a comment naming your module. Don't change existing entries.
3. **Zero warnings:** `scripts/check-all.sh` (clippy with `-D warnings` for Linux,
   Windows and macOS targets) must pass. No deprecated APIs.
4. **No panics in the UI path.** No `unwrap()`/`expect()` on IO, user data, process
   output or parsing. Index carefully (UTF-8 boundaries!). Never `panic!` on bad input.
5. **Never block the UI thread** on anything that can be slow: process spawning and
   waiting (git, LSP, `wsl.exe`), network, large file reads (>1 MB), recursive
   directory walks. Use a background thread plus a channel and call
   `egui_ctx.request_repaint()` when results arrive.
6. **Spawn processes with `crate::util::command(..)`**, never `std::process::Command::new`,
   so Windows doesn't flash console windows.
7. **Cross-platform:** paths via `Path`/`PathBuf` (never assume `/`), CRLF-aware text
   handling, `cfg(windows)`/`cfg(target_os = "macos")` gates where needed. Shortcut
   primary modifier: Cmd on macOS. Use `egui::Modifiers::COMMAND` for in-widget
   shortcuts like save and find.
8. **Theme:** never hardcode colors. Use `ctx.theme` (`bg`, `panel`, `surface`,
   `surface_active`, `border`, `text`, `text_dim`, `text_faint`, `accent`, `selection`,
   `error`, `warning`, `success`, `info`, `term_*`, `ansi`). Keep it minimal and crisp:
   1px borders, small radii, no shadows, no gradients.
   **No circles or pills anywhere:** only rounded squares and rounded rectangles.
   Take radii from `theme::radius`, draw dots/status/badges with `theme::marker`
   / `theme::marker_outline`, and never call `circle_*` or use circle glyphs.
9. **Tests:** write unit tests for all logic (parsers, encoders, state machines).
   Factor logic into pure functions so it can be tested without a GUI. Tests that need
   unix tools must be `#[cfg(unix)]`. Run `cargo test` (all must pass).
10. **Quality bar:** readable, idiomatic, documented public items, no dead code, no
    TODO stubs left in place of required features. If something truly can't be done,
    say so in the report rather than faking it.

## egui 0.38 notes (APIs changed recently, so read the source when unsure)

Source: `~/.cargo/registry/src/index.crates.io-*/egui-0.38.0/src`.
- `eframe::App` has `fn ui(&mut self, ui: &mut egui::Ui, frame)` and `fn logic(..)`. Panels: `egui::Panel::left(id).show(ui, ..)`, `egui::CentralPanel::no_frame().show(ui, ..)`.
- `egui::Id::new` is deprecated, so use `Id::unique(..)`. `ui.id()` is deprecated, so use `ui.scope_id()`.
- `TextureHandle::size_vec2` is now `resolution_vec2`. `Visuals::code_bg_color` was removed. `raw.dropped_files` items are `Arc<dyn DroppedFile>` with `.path()`.
- Popups: `egui::Popup::menu(&response).show(|ui| ..)`, `response.context_menu(|ui| ..)`. Modals: `egui::Modal::new(id)`.
- **Clipboard keys:** egui-winit turns Cmd/Ctrl+C/X/V into `Event::Copy`, `Event::Cut` and `Event::Paste(String)` and does **not** emit the `Key` event. On Windows/Linux that means Ctrl+C arrives as `Event::Copy`.
- App-level shortcuts are consumed before panes draw (see `app.rs::shortcuts`): on macOS Cmd+T/W/D/P/O/B/Q/1-9, Cmd+Shift+P/D/E/G/H, Cmd+Alt+Arrows; on Windows/Linux Ctrl+Shift+T/W/D/E/P/O/K/G/H/B/Q/1/Enter, Ctrl+Alt+Arrows, Alt+1..9, Ctrl+Tab. Plain Ctrl+letter is never taken by the app on Windows/Linux, so it reaches the shell.

## Tools

- `scripts/check-all.sh`: clippy for Linux, Windows and macOS (the macOS check uses a stub C compiler and never links).
- `scripts/shot.sh out.png [wait_secs] ['xdotool cmd' ...]`: runs `target/debug/psst` under Xvfb, optionally sends input with xdotool, and saves a PNG you can look at with the read tool. Example:
  `cargo build && scripts/shot.sh /tmp/a.png 5 "xdotool type 'ls -la'" "xdotool key Return"`
  Set `PSST_ARGS=/some/dir` to open a folder. `PSST_CONFIG_DIR` is a fresh temp dir per run.

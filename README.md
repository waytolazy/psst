<div align="center">
  <img src="assets/icon.png" width="112" alt="Terax" />
  <h1>Terax-RS</h1>
  <p><strong>A terminal-first dev workspace, written 100% in Rust.</strong></p>
  <p>Native GPU UI · no webview · no JavaScript · no telemetry · no account</p>
</div>

---

Terax-RS is a from-scratch Rust take on [Terax](https://github.com/crynta/terax-ai).
Terax is Tauri + React; Terax-RS has **no web stack at all**. The whole UI is drawn
natively on the GPU with [egui](https://github.com/emilk/egui) (wgpu: Metal on macOS,
DirectX 12 on Windows, Vulkan/GL on Linux). The AI features are intentionally left out.

The default theme is **OLED**: true `#000000` black everywhere, so OLED pixels switch
fully off, with crisp white and gray text.

## Features

**Terminal**
- Native PTY (`portable-pty`: ConPTY on Windows, openpty on macOS/Linux) with the `alacritty_terminal` VT engine
- GPU-rendered grid with true color, wide/emoji characters, seamless box drawing, and cursor styles
- Tabs, horizontal and vertical splits, pane zoom, and background streaming for hidden tabs
- Shell integration (zsh, bash, fish, PowerShell, cmd): cwd tracking (OSC 7) and command blocks with exit status (OSC 133)
- Editor-like command input bar (optional), inline search (regex), link and file-path detection, OSC 8 hyperlinks
- Mouse reporting, bracketed paste, OSC 52 clipboard, selection (word, line, block)
- Drag files from the explorer or the desktop into a terminal as shell-safe quoted paths
- Shell profiles: zsh, bash, fish, nu, PowerShell 7, Windows PowerShell, cmd, Git Bash, and every installed **WSL** distro
- Local dev-server detection with one-click preview

**Code editor**
- Syntax highlighting (syntect) with OLED, Kanagawa, Catppuccin, Rosé Pine, Everforest, Dracula, Solarized, Nord, Tokyo Night, GitHub, and Xcode themes
- Find and replace (regex), go to line, comment toggling, smart indent, and preserved line endings (CRLF/LF) and BOM
- Vim mode
- Opt-in language servers (rust-analyzer, typescript-language-server, pyright, gopls, clangd, or your own): diagnostics, completion, hover, go to definition, formatting
- Rendered Markdown preview and an image viewer

**Source control**
- Stage and unstage files **and individual hunks**, discard, commit (Cmd/Ctrl+Enter), amend, and push with upstream awareness, plus fetch and pull
- Branch display including detached HEAD, and ahead/behind counts
- History with a real commit graph (lanes for merges and branches), search and filter, commit details, and "open on remote"

**File explorer**
- Lazy tree, fuzzy search, keyboard navigation, inline rename and create, delete to trash, and drag to move
- Live updates when files change on disk, and .gitignore awareness

**Workspace**
- **Spaces** restore tabs, working directories, and split layouts across launches
- Command palette and quick file open
- Web preview pane (native child webview on macOS and Windows)
- Theme editor with presets, custom themes, import/export, and background images

## Shortcuts

| Action | macOS | Windows / Linux |
|---|---|---|
| Command palette | ⌘⇧P | Ctrl+Shift+P |
| Go to file | ⌘P | Ctrl+Shift+O |
| New terminal tab | ⌘T | Ctrl+Shift+T |
| Close pane | ⌘W | Ctrl+Shift+W |
| Split right / down | ⌘D / ⌘⇧D | Ctrl+Shift+D / Ctrl+Shift+E |
| Zoom pane | ⌘⇧↩ | Ctrl+Shift+Enter |
| UI zoom in / out / reset | ⌘= / ⌘- / ⌘0 | Ctrl+Shift+= / - / 0 |
| Focus pane in direction | ⌘⌥ + arrows | Ctrl+Alt + arrows |
| Next / previous tab | Ctrl+Tab / Ctrl+Shift+Tab | Ctrl+Tab / Ctrl+Shift+Tab |
| Go to tab N | ⌘1…⌘9 | Alt+1…Alt+9 |
| Toggle sidebar | ⌘B | Ctrl+Shift+B |
| Explorer / Source control / History | ⌘⇧E / ⌘⇧G / ⌘⇧H | Ctrl+Shift+1 / Ctrl+Shift+G / Ctrl+Shift+H |
| Open folder | ⌘O | Ctrl+Shift+K |
| Settings | ⌘, | Ctrl+, |
| Terminal: copy / paste | ⌘C / ⌘V | Ctrl+Shift+C / Ctrl+Shift+V (Ctrl+C copies when text is selected) |
| Terminal: find | ⌘F | Ctrl+Shift+F |

On Windows and Linux, app shortcuts use Ctrl+**Shift**, so plain Ctrl+letter always reaches your shell.

## Install

Download the build for your OS from the latest
[GitHub Actions run](../../actions) or [Releases](../../releases):

- **macOS:** unzip `Terax-aarch64-apple-darwin.zip` (Apple Silicon) or `Terax-x86_64-apple-darwin.zip` (Intel) and move `Terax.app` to Applications. The build is ad-hoc signed rather than notarized, so the first time either right-click it and choose **Open**, or run `xattr -cr /Applications/Terax.app`.
- **Windows:** unzip and run `Terax.exe`. The web preview uses the Edge WebView2 runtime, which ships with Windows 10 and 11.
- **Linux:** extract `terax` from the tarball and run it.

## Build from source

You only need stable Rust (https://rustup.rs). There's no Node and no system webview SDK.

```bash
cargo run --release              # run
cargo run --release -- ~/code/x  # open a folder
cargo test                       # tests
scripts/check-all.sh             # clippy for Linux + Windows + macOS targets
scripts/bundle-macos.sh          # build dist/Terax.app (on macOS, after cargo build --release)
```

Settings, themes and spaces live in:
- macOS: `~/Library/Application Support/terax-rs/`
- Windows: `%APPDATA%\terax-rs\`
- Linux: `~/.config/terax-rs/`

## Tech

Rust, eframe/egui 0.38 (wgpu), alacritty_terminal, portable-pty, syntect, egui_commonmark,
notify, ignore, fuzzy-matcher, lsp-types, wry (web preview on macOS and Windows only), and the git CLI.

## License

MIT OR Apache-2.0

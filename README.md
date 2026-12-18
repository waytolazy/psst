<div align="center">
  <img src="assets/icon.png" width="112" alt="Psst" />
  <h1>Psst</h1>
  <p><strong>A terminal-first dev workspace, written 100% in Rust.</strong></p>
  <p>Native GPU UI · no webview · no JavaScript · no telemetry · no account</p>
</div>

---

Psst is a terminal-first workspace inspired by [Terax](https://github.com/crynta/terax-ai),
rebuilt from scratch in Rust. Terax is Tauri + React; Psst has **no web stack at all**. The whole UI is drawn
natively on the GPU with [egui](https://github.com/emilk/egui) (wgpu: Metal on macOS,
DirectX 12 on Windows, Vulkan/GL on Linux). The AI features are intentionally left out.

The default theme is **OLED**: true `#000000` black everywhere, so OLED pixels switch
fully off, with crisp white and gray text.

## Features

**New tab menu (+)**: Terminal, Blocks, **Agents**, Privacy, Editor, Preview, Git Graph
- **Agents** (⌘⇧L / Ctrl+Shift+L): launch **1 to 50** coding agents at once (Claude, Codex, Gemini, Pi, OpenCode or Grok). Two ways to open them:
  - **Grid in one tab:** up to 16 panes, evenly split.
  - **One tab each:** up to 50 consecutive tabs ("Claude 1" … "Claude 50"), started a few per frame so the UI never freezes.

  The launcher shows which agents are installed, previews the layout and remembers your start commands (aliases and flags work). With many tabs, the **⌄ N** button in the tab bar lists them all.
- An agent that rings the bell or sends a desktop notification (OSC 9 / OSC 777) while you're elsewhere puts a dot on its tab. Notifications also show a toast with **Show** and bounce the dock or flash the taskbar.
- **Privacy:** a terminal that keeps no shell history and is never saved in spaces.
- **Blocks:** a terminal with the editor-like command input.

**Terminal**
- Native PTY (`portable-pty`: ConPTY on Windows, openpty on macOS/Linux) with the `alacritty_terminal` VT engine
- GPU-rendered grid with true color, wide/emoji characters, seamless box drawing, and cursor styles
- Tabs, horizontal and vertical splits, pane zoom, and background streaming for hidden tabs
- Shell integration (zsh, bash, fish, PowerShell, cmd): cwd tracking (OSC 7) and command blocks with exit status (OSC 133)
- Editor-like command input bar (optional), inline search (regex), link and file-path detection, OSC 8 hyperlinks
- Mouse reporting, bracketed paste, OSC 52 clipboard, selection (drag, word, line)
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

## Memory

Measured on 18 Dec 2026 on an 8 GB M3 MacBook (macOS 26.6) with `footprint`, which reports the same number as Activity Monitor's Memory column. Each total is the app plus any helper processes macOS assigns to it; shells and the programs running in them are not counted. Fresh window with one zsh, default settings, two rounds.

| | Psst | Terax | Ghostty | Terminal.app |
|---|---|---|---|---|
| Idle, 15 s after launch | 276 MB | 233 MB | 189 MB | 58 MB |
| After printing 500,000 lines | 302 MB | 236 MB | 190 MB | 64 MB |

- Each app keeps its default scrollback. Psst's is 10,000 lines.
- Psst and Terax are terminal-first workspaces. Ghostty and Terminal.app are terminals only.
- **Everyday use:** my own Psst window with two shells running AI agents, sampled every 10 s for 5 minutes: 167 to 266 MB, 177 MB on average, and a 287 MB peak after an hour.

## Install

Download the build for your OS from the latest
[GitHub Actions run](../../actions) or [Releases](../../releases):

- **macOS:** unzip `Psst-aarch64-apple-darwin.zip` (Apple Silicon) or `Psst-x86_64-apple-darwin.zip` (Intel) and move `Psst.app` to Applications. The build is ad-hoc signed rather than notarized, so the first time either right-click it and choose **Open**, or run `xattr -cr /Applications/Psst.app`.
- **Windows:** unzip and run `Psst.exe`. The web preview uses the Edge WebView2 runtime, which ships with Windows 10 and 11.
- **Linux:** extract `psst` from the tarball and run it.

## Build from source

You only need stable Rust (https://rustup.rs). There's no Node and no system webview SDK.

```bash
cargo run --release              # run
cargo run --release -- ~/code/x  # open a folder
cargo test                       # tests
scripts/check-all.sh             # clippy for Linux + Windows + macOS targets
scripts/bundle-macos.sh          # build dist/Psst.app (on macOS, after cargo build --release)
```

Settings, themes and spaces live in:
- macOS: `~/Library/Application Support/psst/`
- Windows: `%APPDATA%\psst\`
- Linux: `~/.config/psst/`

## Tech

Rust, eframe/egui 0.38 (wgpu), alacritty_terminal, portable-pty, syntect, egui_commonmark,
notify, ignore, fuzzy-matcher, lsp-types, wry (web preview on macOS and Windows only), and the git CLI.

## License

MIT OR Apache-2.0

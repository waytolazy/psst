//! The application shell: header/tab bar, activity bar + sidebar, status bar,
//! workspace, overlays (palette, settings, toasts, confirmations), command
//! dispatch, spaces persistence.

use crate::bus::{AppCommand, Ctx, NotifyKind, PaneState, PaneView, SplitDir};
use crate::editor::EditorPane;
use crate::explorer::Explorer;
use crate::git::{GitDiffView, GitHistoryView, GitPanel};
use crate::lsp::LspManager;
use crate::palette::{AppAction, Mode as PaletteMode, Palette, PaletteItem, PaletteResult};
use crate::preview::{normalize_url, PreviewPane};
use crate::settings::Settings;
use crate::settings_ui::{SettingsWindow, ThemeStore};
use crate::shell::{self, ShellProfile};
use crate::spaces::{self, SpaceState, SpacesFile};
use crate::agents::{self, Agent, Arrangement, LaunchRequest, Launcher};
use crate::term::{SpawnExtras, TerminalPane};
use crate::workspace::TabLabel;
use crate::theme::Theme;
use crate::workspace::{remap_index, PaneId, Workspace};
use egui::{Align, Color32, Key, Layout, Modifiers, RichText, Sense, Stroke, Vec2};
use egui_phosphor::regular as icon;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub struct Space {
    pub name: String,
    pub root: PathBuf,
    pub ws: Workspace,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SidebarView {
    Explorer,
    Git,
}

struct Toast {
    text: String,
    kind: NotifyKind,
    born: Instant,
    /// Optional action button.
    action: Option<(String, AppCommand)>,
}

enum Confirm {
    ClosePane(PaneId),
    CloseTab(usize),
    CloseSpace(usize),
    Quit,
}

/// One agent tab of a "one tab each" launch, not spawned yet.
struct PendingAgentTab {
    space: usize,
    agent: Agent,
    command: String,
    cwd: PathBuf,
    /// 1-based position in the batch.
    index: usize,
    count: usize,
}

struct BgPending {
    key: (PathBuf, u32),
    rx: std::sync::mpsc::Receiver<Option<egui::ColorImage>>,
}

struct BgImage {
    key: (PathBuf, u32),
    tex: Option<egui::TextureHandle>,
}

pub struct PsstApp {
    settings: Settings,
    themes: ThemeStore,
    theme: Theme,
    spaces: Vec<Space>,
    active_space: usize,
    explorer: Explorer,
    git: GitPanel,
    lsp: LspManager,
    sidebar: SidebarView,
    sidebar_open: bool,
    palette: Palette,
    settings_win: SettingsWindow,
    toasts: Vec<Toast>,
    confirm: Option<Confirm>,
    /// Whether the confirm dialog was already on screen last frame.
    confirm_shown: bool,
    rename_space: Option<String>,
    preview_prompt: Option<String>,
    /// "+" → Editor: name of the file to create (relative to the root).
    new_file_prompt: Option<String>,
    launcher: Launcher,
    /// Agent tabs waiting to be spawned (a few per frame).
    spawn_queue: VecDeque<PendingAgentTab>,
    /// First tab of the batch being spawned (focused when the batch is done).
    spawn_first: Option<(usize, PaneId)>,
    /// (space, active tab, tab count) last drawn: reveal the active tab on change.
    last_tab_key: Option<(usize, usize, usize)>,
    profiles: Vec<ShellProfile>,
    dev_servers_seen: HashSet<String>,
    bg: Option<BgImage>,
    /// Background image being decoded on a worker thread.
    bg_pending: Option<BgPending>,
    /// False when this run did not load `spaces.json` (folder argument):
    /// saving would replace the stored spaces with this run's single one.
    persist_spaces: bool,
    cmds: Vec<AppCommand>,
    last_save: Instant,
    last_git_refresh: Instant,
    quit_confirmed: bool,
    first_frame: bool,
}

/// Primary shortcut modifier: Cmd on macOS, Ctrl+Shift elsewhere (so plain
/// Ctrl+letter still reaches the shell).
pub fn primary() -> Modifiers {
    if cfg!(target_os = "macos") {
        Modifiers::COMMAND
    } else {
        Modifiers::CTRL | Modifiers::SHIFT
    }
}

/// Human label for a shortcut.
pub fn shortcut_label(mods: Modifiers, key: &str) -> String {
    let mut s = String::new();
    if cfg!(target_os = "macos") {
        if mods.ctrl {
            s.push('⌃');
        }
        if mods.alt {
            s.push('⌥');
        }
        if mods.shift {
            s.push('⇧');
        }
        if mods.mac_cmd || mods.command {
            s.push('⌘');
        }
        s.push_str(key);
    } else {
        if mods.ctrl || mods.command {
            s.push_str("Ctrl+");
        }
        if mods.alt {
            s.push_str("Alt+");
        }
        if mods.shift {
            s.push_str("Shift+");
        }
        s.push_str(key);
    }
    s
}

/// Consume a key press with *exactly* these modifiers.
fn take_shortcut(ctx: &egui::Context, mods: Modifiers, key: Key) -> bool {
    ctx.input_mut(|i| {
        let mut hit = false;
        i.events.retain(|e| match e {
            egui::Event::Key { key: k, pressed: true, modifiers: m, .. }
                if !hit && *k == key && m.matches_exact(mods) =>
            {
                hit = true;
                false
            }
            _ => true,
        });
        hit
    })
}

impl PsstApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let settings = Settings::load();
        let themes = ThemeStore::load();
        let theme = themes.get(&settings.theme);
        crate::fonts::install(&cc.egui_ctx, &settings);
        egui_extras::install_image_loaders(&cc.egui_ctx);
        theme.apply(&cc.egui_ctx);
        cc.egui_ctx.set_zoom_factor(settings.ui_scale);

        let cwd_root = std::env::args_os()
            .nth(1)
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .and_then(|p| dunce::canonicalize(p).ok());
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let default_root = cwd_root.clone().unwrap_or_else(|| {
            std::env::current_dir()
                .ok()
                .filter(|d| d.parent().is_some() && *d != home && d.is_dir())
                .unwrap_or_else(|| home.clone())
        });

        let profiles = shell::available_profiles();
        let mut app = PsstApp {
            explorer: Explorer::new(default_root.clone()),
            git: GitPanel::new(),
            lsp: LspManager::new(),
            settings,
            themes,
            theme,
            spaces: Vec::new(),
            active_space: 0,
            sidebar: SidebarView::Explorer,
            sidebar_open: true,
            palette: Palette::default(),
            settings_win: SettingsWindow::default(),
            toasts: Vec::new(),
            confirm: None,
            rename_space: None,
            preview_prompt: None,
            new_file_prompt: None,
            launcher: Launcher::default(),
            spawn_queue: VecDeque::new(),
            spawn_first: None,
            last_tab_key: None,
            profiles,
            dev_servers_seen: HashSet::new(),
            bg: None,
            bg_pending: None,
            persist_spaces: cwd_root.is_none(),
            cmds: Vec::new(),
            last_save: Instant::now(),
            last_git_refresh: Instant::now() - Duration::from_secs(60),
            quit_confirmed: false,
            confirm_shown: false,
            first_frame: true,
        };

        // Restore spaces (unless a folder was passed on the command line).
        if app.settings.restore_spaces && cwd_root.is_none() {
            let file = SpacesFile::load();
            let mut kept = Vec::with_capacity(file.spaces.len());
            for st in &file.spaces {
                let restore = st.root.is_dir();
                if restore {
                    let sp = app.restore_space(st, &cc.egui_ctx);
                    app.spaces.push(sp);
                }
                kept.push(restore);
            }
            app.active_space = remap_index(file.active, &kept);
        }
        if app.spaces.is_empty() {
            app.spaces.push(Space {
                name: spaces::name_for(&default_root),
                root: default_root.clone(),
                ws: Workspace::new(),
            });
        }
        let root = app.root().to_path_buf();
        app.explorer.set_root(root.clone());
        app.lsp.configure(&app.settings.lsp, &root);
        let waker_ctx = cc.egui_ctx.clone();
        app.lsp.set_waker(move || waker_ctx.request_repaint());
        // UI zoom: egui's built-in Ctrl+-/=/0 would steal those keys from the
        // shell on Windows/Linux, so it's only kept on macOS (Cmd+-/=/0); the
        // other platforms get Ctrl+Shift+-/=/0 via `shortcuts`.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = cfg!(target_os = "macos"));
        if app.space().ws.is_empty() {
            app.open_terminal(&cc.egui_ctx, Some(root), None, None, None);
        }
        app
    }

    fn restore_space(&self, st: &SpaceState, egui_ctx: &egui::Context) -> Space {
        let mut ws = Workspace::new();
        let kept: Vec<bool> = st.tabs.iter().map(|tab| ws.restore_tab(tab, &mut |ps| self.make_pane(ps, &st.root, egui_ctx))).collect();
        ws.active_tab = remap_index(st.active_tab, &kept);
        Space { name: st.name.clone(), root: st.root.clone(), ws }
    }

    fn make_pane(&self, ps: &PaneState, root: &Path, egui_ctx: &egui::Context) -> Option<Box<dyn PaneView>> {
        match ps {
            PaneState::Terminal { cwd, profile } => {
                let cwd = cwd.clone().filter(|c| c.is_dir()).unwrap_or_else(|| root.to_path_buf());
                let prof = self.profile(profile.as_deref());
                match TerminalPane::spawn(&prof, Some(&cwd), None, &self.settings, egui_ctx) {
                    Ok(t) => Some(Box::new(t)),
                    Err(e) => {
                        log::error!("restore terminal: {e:#}");
                        None
                    }
                }
            }
            PaneState::Editor { path } => {
                if path.is_file() {
                    EditorPane::open(path).ok().map(|e| Box::new(e) as Box<dyn PaneView>)
                } else {
                    None
                }
            }
            PaneState::Diff { path, staged } => Some(Box::new(GitDiffView::new(root, path, *staged))),
            PaneState::GitHistory => Some(Box::new(GitHistoryView::new(root))),
            PaneState::Preview { url } => Some(Box::new(PreviewPane::new(url))),
        }
    }

    fn profile(&self, id: Option<&str>) -> ShellProfile {
        let id = id.or(self.settings.terminal.shell.as_deref());
        if let Some(id) = id {
            if let Some(p) = self.profiles.iter().find(|p| p.id == id) {
                return p.clone();
            }
        }
        shell::default_profile(id)
    }

    fn space(&self) -> &Space {
        &self.spaces[self.active_space]
    }

    fn space_mut(&mut self) -> &mut Space {
        &mut self.spaces[self.active_space]
    }

    fn root(&self) -> &Path {
        &self.space().root
    }

    fn notify(&mut self, kind: NotifyKind, text: impl Into<String>) {
        let text = text.into();
        if kind == NotifyKind::Error {
            log::error!("{text}");
        }
        self.toasts.push(Toast { text, kind, born: Instant::now(), action: None });
    }

    /// Open a terminal: new tab, or a split of the active pane.
    fn open_terminal(
        &mut self,
        egui_ctx: &egui::Context,
        cwd: Option<PathBuf>,
        profile: Option<&str>,
        command: Option<&str>,
        split: Option<SplitDir>,
    ) {
        let cwd = cwd.or_else(|| self.active_terminal_cwd()).unwrap_or_else(|| self.root().to_path_buf());
        let prof = self.profile(profile);
        match TerminalPane::spawn(&prof, Some(&cwd), command, &self.settings, egui_ctx) {
            Ok(t) => {
                let ws = &mut self.space_mut().ws;
                match split {
                    Some(dir) => ws.split_active(dir, Box::new(t)),
                    None => ws.add_tab(Box::new(t)),
                };
            }
            Err(e) => self.notify(NotifyKind::Error, format!("Could not start {}: {e:#}", prof.name)),
        }
    }

    /// cwd of the active pane if it is a terminal.
    fn active_terminal_cwd(&mut self) -> Option<PathBuf> {
        let ws = &mut self.space_mut().ws;
        let id = ws.active_pane_id()?;
        ws.get_as::<TerminalPane>(id).and_then(|t| t.cwd())
    }

    fn open_file(&mut self, path: &Path, at: Option<(u32, u32)>) {
        let ws = &mut self.space_mut().ws;
        let existing = ws.find(|p| {
            p.as_any_mut().downcast_mut::<EditorPane>().is_some_and(|e| same_path(e.path(), path))
        });
        let id = match existing {
            Some(id) => {
                ws.focus(id);
                id
            }
            None => match EditorPane::open(path) {
                Ok(e) => self.space_mut().ws.add_tab(Box::new(e)),
                Err(e) => {
                    self.notify(NotifyKind::Error, format!("Cannot open {}: {e:#}", path.display()));
                    return;
                }
            },
        };
        if let Some((line, col)) = at {
            if let Some(e) = self.space_mut().ws.get_as::<EditorPane>(id) {
                e.goto(line, col);
            }
        }
    }

    fn open_pane_tab(&mut self, pane: Box<dyn PaneView>, matches: impl Fn(&PaneState) -> bool) {
        let ws = &mut self.space_mut().ws;
        if let Some(id) = ws.find(|p| p.state().is_some_and(|s| matches(&s))) {
            ws.focus(id);
        } else {
            ws.add_tab(pane);
        }
    }

    fn set_root(&mut self, root: PathBuf) {
        let root = dunce::canonicalize(&root).unwrap_or(root);
        // If another space already has this root, switch to it.
        if let Some(i) = self.spaces.iter().position(|s| same_path(&s.root, &root)) {
            self.switch_space(i);
            return;
        }
        let sp = self.space_mut();
        sp.root = root.clone();
        sp.name = spaces::name_for(&root);
        self.explorer.set_root(root.clone());
        self.lsp.configure(&self.settings.lsp, &root);
        self.git.refresh(&root);
        self.last_git_refresh = Instant::now();
    }

    fn switch_space(&mut self, i: usize) {
        if i < self.spaces.len() && i != self.active_space {
            self.active_space = i;
            let root = self.root().to_path_buf();
            self.explorer.set_root(root.clone());
            self.lsp.configure(&self.settings.lsp, &root);
            self.git.refresh(&root);
            self.last_git_refresh = Instant::now();
        }
    }

    fn new_space(&mut self, egui_ctx: &egui::Context, root: PathBuf) {
        let root = dunce::canonicalize(&root).unwrap_or(root);
        self.spaces.push(Space { name: spaces::name_for(&root), root: root.clone(), ws: Workspace::new() });
        self.switch_space(self.spaces.len() - 1);
        self.open_terminal(egui_ctx, Some(root), None, None, None);
    }

    fn close_space(&mut self, i: usize) {
        if self.spaces.len() <= 1 || i >= self.spaces.len() {
            return;
        }
        let mut sp = self.spaces.remove(i);
        shift_queued_spaces(&mut self.spawn_queue, &mut self.spawn_first, i);
        close_space_panes(&mut sp, &mut self.lsp);
        if self.active_space >= self.spaces.len() || self.active_space > i {
            self.active_space = self.active_space.saturating_sub(1);
        }
        let root = self.root().to_path_buf();
        self.explorer.set_root(root.clone());
        self.git.refresh(&root);
    }

    fn save_spaces(&self) {
        if !self.settings.restore_spaces || !self.persist_spaces {
            return;
        }
        let file = SpacesFile {
            spaces: self
                .spaces
                .iter()
                .map(|s| {
                    let (tabs, active_tab) = s.ws.tab_states();
                    SpaceState { name: s.name.clone(), root: s.root.clone(), tabs, active_tab }
                })
                .collect(),
            active: self.active_space,
        };
        if let Err(e) = file.save() {
            log::warn!("saving spaces: {e:#}");
        }
    }

    // ------------------------------------------------------------------ actions

    fn palette_items(&self) -> Vec<PaletteItem> {
        let p = primary();
        let k = |key: &str| shortcut_label(p, key);
        let mut v = vec![
            PaletteItem::new("New Terminal Tab", k("T"), AppAction::NewTerminal),
            PaletteItem::new("Launch Agents…", "", AppAction::LaunchAgents),
            PaletteItem::new("New Blocks Terminal", "", AppAction::NewBlocksTerminal),
            PaletteItem::new("New Privacy Terminal", "", AppAction::NewPrivateTerminal),
            PaletteItem::new("New File…", "", AppAction::NewFile),
            PaletteItem::new("Split Right", k("D"), AppAction::SplitRight),
            PaletteItem::new("Split Down", if cfg!(target_os = "macos") { shortcut_label(p | Modifiers::SHIFT, "D") } else { k("E") }, AppAction::SplitDown),
            PaletteItem::new("Close Pane", k("W"), AppAction::ClosePane),
            PaletteItem::new("Toggle Pane Zoom", k("Enter"), AppAction::ToggleZoom),
            PaletteItem::new("Next Tab", "Ctrl+Tab", AppAction::NextTab),
            PaletteItem::new("Previous Tab", "Ctrl+Shift+Tab", AppAction::PrevTab),
            PaletteItem::new("Toggle Sidebar", k("B"), AppAction::ToggleSidebar),
            PaletteItem::new("Show Explorer", k("E").replace('E', if cfg!(target_os = "macos") { "E" } else { "1" }), AppAction::ShowExplorer),
            PaletteItem::new("Show Source Control", k("G"), AppAction::ShowGit),
            PaletteItem::new("Git History", k("H"), AppAction::GitHistory),
            PaletteItem::new("Open Folder…", k("O").replace("O", if cfg!(target_os = "macos") { "O" } else { "K" }), AppAction::OpenFolder),
            PaletteItem::new("Go to File…", if cfg!(target_os = "macos") { k("P") } else { k("O") }, AppAction::QuickOpen),
            PaletteItem::new("Settings", shortcut_label(Modifiers::COMMAND, ","), AppAction::OpenSettings),
            PaletteItem::new("Open Web Preview…", "", AppAction::OpenPreview),
            PaletteItem::new("New Space…", "", AppAction::NewSpace),
            PaletteItem::new("Rename Space…", "", AppAction::RenameSpace),
            PaletteItem::new("Close Space", "", AppAction::CloseSpace),
            PaletteItem::new("Quit", shortcut_label(Modifiers::COMMAND, "Q"), AppAction::Quit),
        ];
        for prof in &self.profiles {
            v.push(PaletteItem::new(format!("New Terminal: {}", prof.name), "", AppAction::NewTerminalWith(prof.id.clone())));
        }
        for (i, s) in self.spaces.iter().enumerate() {
            v.push(PaletteItem::new(format!("Switch to Space: {}", s.name), "", AppAction::SwitchSpace(i)));
        }
        for t in self.themes.all() {
            v.push(PaletteItem::new(format!("Theme: {}", t.name), "", AppAction::SetTheme(t.name.clone())));
        }
        v
    }

    fn do_action(&mut self, a: AppAction, egui_ctx: &egui::Context) {
        match a {
            AppAction::NewTerminal => self.open_terminal(egui_ctx, None, None, None, None),
            AppAction::NewTerminalWith(id) => self.open_terminal(egui_ctx, None, Some(&id), None, None),
            AppAction::SplitRight => self.split_terminal(egui_ctx, SplitDir::Horizontal),
            AppAction::SplitDown => self.split_terminal(egui_ctx, SplitDir::Vertical),
            AppAction::ClosePane => {
                if let Some(id) = self.space().ws.active_pane_id() {
                    self.request_close_pane(id);
                }
            }
            AppAction::ToggleZoom => self.space_mut().ws.toggle_zoom(),
            AppAction::NextTab => self.space_mut().ws.cycle_tab(1),
            AppAction::PrevTab => self.space_mut().ws.cycle_tab(-1),
            AppAction::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            AppAction::ShowExplorer => {
                self.sidebar_open = true;
                self.sidebar = SidebarView::Explorer;
                self.explorer.focus_search();
            }
            AppAction::ShowGit => {
                self.sidebar_open = true;
                self.sidebar = SidebarView::Git;
                let root = self.root().to_path_buf();
                self.git.refresh(&root);
            }
            AppAction::GitHistory => self.cmds.push(AppCommand::OpenGitHistory),
            AppAction::OpenFolder => {
                if let Some(dir) = rfd::FileDialog::new().set_directory(self.root()).pick_folder() {
                    self.set_root(dir);
                }
            }
            AppAction::QuickOpen => {
                let root = self.root().to_path_buf();
                self.palette.show(PaletteMode::Files, &root, egui_ctx);
            }
            AppAction::OpenSettings => self.settings_win.open = true,
            AppAction::OpenPreview => self.preview_prompt = Some("http://localhost:3000".into()),
            AppAction::NewSpace => {
                if let Some(dir) = rfd::FileDialog::new().set_directory(self.root()).pick_folder() {
                    self.new_space(egui_ctx, dir);
                }
            }
            AppAction::SwitchSpace(i) => self.switch_space(i),
            AppAction::RenameSpace => self.rename_space = Some(self.space().name.clone()),
            AppAction::CloseSpace => {
                if self.spaces.len() > 1 {
                    self.confirm_or(Confirm::CloseSpace(self.active_space));
                } else {
                    self.notify(NotifyKind::Info, "Can't close the only space");
                }
            }
            AppAction::SetTheme(name) => {
                self.settings.theme = name;
                self.apply_theme(egui_ctx);
                self.persist_settings();
            }
            AppAction::LaunchAgents => self.open_launcher(egui_ctx),
            AppAction::NewBlocksTerminal => {
                self.new_terminal_tab(egui_ctx, SpawnExtras { input_bar: Some(true), ..Default::default() })
            }
            AppAction::NewPrivateTerminal => {
                self.new_terminal_tab(egui_ctx, SpawnExtras { private: true, ..Default::default() })
            }
            AppAction::NewFile => self.new_file_prompt = Some(String::new()),
            AppAction::Quit => egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    fn split_terminal(&mut self, egui_ctx: &egui::Context, dir: SplitDir) {
        self.open_terminal(egui_ctx, None, None, None, Some(dir));
    }

    fn apply_theme(&mut self, egui_ctx: &egui::Context) {
        self.theme = self.themes.get(&self.settings.theme);
        // The background texture is reloaded by `paint_background` only when
        // the image path or blur changes.
        self.theme.apply(egui_ctx);
    }

    fn persist_settings(&mut self) {
        if let Err(e) = self.settings.save() {
            self.notify(NotifyKind::Error, format!("Saving settings failed: {e:#}"));
        }
    }

    /// Does closing need confirmation?
    fn needs_confirm(&self, c: &Confirm) -> bool {
        let ws_check = |ws: &Workspace, ids: &[PaneId]| {
            ids.iter().any(|id| {
                ws.pane(*id).is_some_and(|p| p.is_dirty() || (p.is_busy() && self.settings.terminal.confirm_close_running))
            })
        };
        match c {
            Confirm::ClosePane(id) => ws_check(&self.space().ws, &[*id]),
            Confirm::CloseTab(t) => ws_check(&self.space().ws, &self.space().ws.tabs.get(*t).map(|t| t.panes()).unwrap_or_default()),
            Confirm::CloseSpace(i) => self.spaces.get(*i).is_some_and(|s| ws_check(&s.ws, &s.ws.pane_ids())),
            Confirm::Quit => self.spaces.iter().any(|s| {
                s.ws.pane_ids().iter().any(|id| s.ws.pane(*id).is_some_and(|p| p.is_dirty()))
            }),
        }
    }

    fn confirm_or(&mut self, c: Confirm) {
        if self.needs_confirm(&c) {
            self.confirm = Some(c);
        } else {
            self.execute_confirmed(c);
        }
    }

    fn request_close_pane(&mut self, id: PaneId) {
        self.confirm_or(Confirm::ClosePane(id));
    }

    fn execute_confirmed(&mut self, c: Confirm) {
        match c {
            Confirm::ClosePane(id) => self.close_pane_now(id),
            Confirm::CloseTab(t) => {
                if let Some(tab) = self.space().ws.tabs.get(t) {
                    for id in tab.panes() {
                        self.close_pane_now(id);
                    }
                }
            }
            Confirm::CloseSpace(i) => self.close_space(i),
            Confirm::Quit => {
                self.quit_confirmed = true;
            }
        }
    }

    fn close_pane_now(&mut self, id: PaneId) {
        let ws = &mut self.space_mut().ws;
        if let Some(path) = ws.get_as::<EditorPane>(id).map(|e| e.path().to_path_buf()) {
            self.lsp.did_close(&path);
        }
        self.space_mut().ws.close_pane(id);
    }

    // ------------------------------------------------------------------ commands

    fn dispatch(&mut self, egui_ctx: &egui::Context) {
        let cmds = std::mem::take(&mut self.cmds);
        for c in cmds {
            match c {
                AppCommand::OpenFile(p) => self.open_file(&p, None),
                AppCommand::OpenFileAt { path, line, col } => self.open_file(&path, Some((line, col))),
                AppCommand::OpenTerminal { cwd, profile } => {
                    self.open_terminal(egui_ctx, cwd, profile.as_deref(), None, None)
                }
                AppCommand::RunInTerminal { cwd, command } => {
                    self.open_terminal(egui_ctx, cwd, None, Some(&command), None)
                }
                AppCommand::SendToTerminal(text) => {
                    let ws = &mut self.space_mut().ws;
                    let target = ws.last_terminal.filter(|id| ws.pane(*id).is_some());
                    match target {
                        Some(id) => {
                            if let Some(t) = ws.get_as::<TerminalPane>(id) {
                                t.send_text(&text);
                            }
                            ws.focus(id);
                        }
                        None => {
                            self.open_terminal(egui_ctx, None, None, None, None);
                            let ws = &mut self.space_mut().ws;
                            if let Some(id) = ws.last_terminal {
                                if let Some(t) = ws.get_as::<TerminalPane>(id) {
                                    t.send_text(&text);
                                }
                            }
                        }
                    }
                }
                AppCommand::SplitTerminal(dir) => self.split_terminal(egui_ctx, dir),
                AppCommand::OpenDiff { path, staged } => {
                    let root = self.root().to_path_buf();
                    let p2 = path.clone();
                    self.open_pane_tab(Box::new(GitDiffView::new(&root, &path, staged)), move |s| {
                        matches!(s, PaneState::Diff { path, staged: st } if *path == p2 && *st == staged)
                    });
                }
                AppCommand::OpenGitHistory => {
                    let root = self.root().to_path_buf();
                    self.open_pane_tab(Box::new(GitHistoryView::new(&root)), |s| matches!(s, PaneState::GitHistory));
                }
                AppCommand::OpenPreview(url) => {
                    let u2 = url.clone();
                    self.open_pane_tab(Box::new(PreviewPane::new(&url)), move |s| {
                        matches!(s, PaneState::Preview { url } if *url == u2)
                    });
                }
                AppCommand::DevServerDetected(url) => {
                    if self.settings.detect_dev_servers && self.dev_servers_seen.insert(url.clone()) {
                        self.toasts.push(Toast {
                            text: format!("Dev server at {url}"),
                            kind: NotifyKind::Info,
                            born: Instant::now(),
                            action: Some(("Preview".into(), AppCommand::OpenPreview(url))),
                        });
                    }
                }
                AppCommand::OpenSettings => self.settings_win.open = true,
                AppCommand::OpenCommandPalette => {
                    let root = self.root().to_path_buf();
                    self.palette.show(PaletteMode::Commands, &root, egui_ctx);
                }
                AppCommand::SetWorkspaceRoot(p) => self.set_root(p),
                AppCommand::RevealInExplorer(p) => {
                    self.sidebar_open = true;
                    self.sidebar = SidebarView::Explorer;
                    self.explorer.reveal(&p);
                }
                AppCommand::PathRenamed { from, to } => {
                    self.lsp.did_rename(&from, &to);
                    for sp in &mut self.spaces {
                        for (_, p) in sp.ws.panes_mut() {
                            p.on_path_renamed(&from, &to);
                        }
                    }
                }
                AppCommand::PathDeleted(path) => {
                    for sp in &mut self.spaces {
                        for (_, p) in sp.ws.panes_mut() {
                            p.on_path_deleted(&path);
                        }
                    }
                }
                AppCommand::RefreshGit => {
                    let root = self.root().to_path_buf();
                    self.git.refresh(&root);
                    self.last_git_refresh = Instant::now();
                }
                AppCommand::Notify { text, kind } => self.notify(kind, text),
                AppCommand::OpenExternal(target) => {
                    if let Err(e) = open::that_detached(&target) {
                        self.notify(NotifyKind::Error, format!("Cannot open {target}: {e}"));
                    }
                }
                AppCommand::CloseActivePane => {
                    if let Some(id) = self.space().ws.active_pane_id() {
                        self.request_close_pane(id);
                    }
                }
                AppCommand::FocusPane { space, pane } => {
                    if space < self.spaces.len() && self.spaces[space].ws.pane(pane).is_some() {
                        self.switch_space(space);
                        self.space_mut().ws.focus(pane);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------ shortcuts

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.palette.open
            || self.confirm.is_some()
            || self.rename_space.is_some()
            || self.preview_prompt.is_some()
            || self.new_file_prompt.is_some()
            || self.launcher.open
        {
            return;
        }
        let p = primary();
        let mac = cfg!(target_os = "macos");
        let act = |m: Modifiers, k: Key| take_shortcut(ctx, m, k);
        let mut actions = Vec::new();
        // Command palette: Cmd+Shift+P / Ctrl+Shift+P (same on all platforms).
        if act(Modifiers::COMMAND | Modifiers::SHIFT, Key::P) {
            self.cmds.push(AppCommand::OpenCommandPalette);
        }
        if mac {
            if act(Modifiers::COMMAND, Key::P) {
                actions.push(AppAction::QuickOpen);
            }
            if act(Modifiers::COMMAND | Modifiers::SHIFT, Key::D) {
                actions.push(AppAction::SplitDown);
            }
            if act(Modifiers::COMMAND | Modifiers::SHIFT, Key::E) {
                actions.push(AppAction::ShowExplorer);
            }
            if act(Modifiers::COMMAND, Key::O) {
                actions.push(AppAction::OpenFolder);
            }
            if act(Modifiers::COMMAND | Modifiers::SHIFT, Key::G) {
                actions.push(AppAction::ShowGit);
            }
            if act(Modifiers::COMMAND | Modifiers::SHIFT, Key::H) {
                actions.push(AppAction::GitHistory);
            }
            if act(Modifiers::COMMAND, Key::B) {
                actions.push(AppAction::ToggleSidebar);
            }
            if act(Modifiers::COMMAND, Key::Q) {
                actions.push(AppAction::Quit);
            }
            if act(Modifiers::COMMAND | Modifiers::SHIFT, Key::CloseBracket) {
                actions.push(AppAction::NextTab);
            }
            if act(Modifiers::COMMAND | Modifiers::SHIFT, Key::OpenBracket) {
                actions.push(AppAction::PrevTab);
            }
        } else {
            if act(p, Key::O) {
                actions.push(AppAction::QuickOpen);
            }
            if act(p, Key::E) {
                actions.push(AppAction::SplitDown);
            }
            if act(p, Key::Num1) {
                actions.push(AppAction::ShowExplorer);
            }
            if act(p, Key::K) {
                actions.push(AppAction::OpenFolder);
            }
            if act(p, Key::G) {
                actions.push(AppAction::ShowGit);
            }
            if act(p, Key::H) {
                actions.push(AppAction::GitHistory);
            }
            if act(p, Key::B) {
                actions.push(AppAction::ToggleSidebar);
            }
            if act(p, Key::Q) {
                actions.push(AppAction::Quit);
            }
        }
        if act(p, Key::T) {
            actions.push(AppAction::NewTerminal);
        }
        if act(p, Key::W) {
            actions.push(AppAction::ClosePane);
        }
        if act(p, Key::D) {
            actions.push(AppAction::SplitRight);
        }
        // Pane zoom: Cmd+Shift+Enter / Ctrl+Shift+Enter (Cmd+Enter is left for
        // widgets such as the commit box).
        if act(Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter) {
            actions.push(AppAction::ToggleZoom);
        }
        if !mac {
            let zoom = |ctx: &egui::Context, f: f32| {
                let z = if f == 0.0 { 1.0 } else { (ctx.zoom_factor() * f).clamp(0.5, 3.0) };
                ctx.set_zoom_factor(z);
            };
            if act(p, Key::Equals) || act(p, Key::Plus) {
                zoom(ctx, 1.1);
            }
            if act(p, Key::Minus) {
                zoom(ctx, 1.0 / 1.1);
            }
            if act(p, Key::Num0) {
                zoom(ctx, 0.0);
            }
        }
        // Agent launcher: Cmd+Shift+L / Ctrl+Shift+L.
        if act(Modifiers::COMMAND | Modifiers::SHIFT, Key::L) {
            actions.push(AppAction::LaunchAgents);
        }
        if act(Modifiers::COMMAND, Key::Comma) {
            actions.push(AppAction::OpenSettings);
        }
        if act(Modifiers::CTRL, Key::Tab) {
            actions.push(AppAction::NextTab);
        }
        if act(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab) {
            actions.push(AppAction::PrevTab);
        }
        // Pane focus: Cmd+Alt+Arrows (mac) / Ctrl+Alt+Arrows.
        let nav = Modifiers::COMMAND | Modifiers::ALT;
        let dirs = [(Key::ArrowLeft, -1.0, 0.0), (Key::ArrowRight, 1.0, 0.0), (Key::ArrowUp, 0.0, -1.0), (Key::ArrowDown, 0.0, 1.0)];
        for (k, dx, dy) in dirs {
            if act(nav, k) {
                self.space_mut().ws.focus_direction(dx, dy);
            }
        }
        // Tab by number: Cmd+1..9 (mac) / Alt+1..9.
        let num_mod = if mac { Modifiers::COMMAND } else { Modifiers::ALT };
        let nums = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
        for (i, k) in nums.into_iter().enumerate() {
            if act(num_mod, k) {
                let n = self.space().ws.tabs.len();
                if n > 0 {
                    self.space_mut().ws.select_tab(if i == 8 { n - 1 } else { i });
                }
            }
        }
        for a in actions {
            self.do_action(a, ctx);
        }
    }

    // ------------------------------------------------------------------ ui pieces

    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        let t = self.theme.clone();
        let mut select = None;
        let mut close = None;
        let mut moved = None;
        // Scroll the active tab into view whenever it changes (with 50 tabs it
        // is usually off-screen).
        let key = (self.active_space, self.space().ws.active_tab, self.space().ws.tabs.len());
        let reveal = self.last_tab_key != Some(key);
        self.last_tab_key = Some(key);
        // macOS: the bar is the window's title bar. Its empty space moves the
        // window and a double click zooms it. Registered before the tabs so
        // they take priority.
        #[cfg(target_os = "macos")]
        {
            let bg = ui.interact(ui.max_rect(), ui.scope_id().with("titlebar-drag"), Sense::click_and_drag());
            if bg.drag_started() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if bg.double_clicked() {
                let zoomed = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!zoomed));
            }
        }
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            #[cfg(target_os = "macos")]
            crate::titlebar::window_controls(ui, &t);
            let ws = &self.space().ws;
            let compact = ws.tabs.len() > 8;
            egui::ScrollArea::horizontal()
                .max_width((ui.available_width() - 190.0).max(80.0))
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        for i in 0..ws.tabs.len() {
                            let label = ws.tab_title(i);
                            let active = i == ws.active_tab;
                            let r = tab_button(ui, &t, &label, active, i, compact, active && reveal);
                            if r.clicked {
                                select = Some(i);
                            }
                            if r.close || r.middle {
                                close = Some(i);
                            }
                            if let Some(to) = r.dropped_on {
                                moved = Some((to, i));
                            }
                        }
                    });
                });
            // With many tabs, a list of all of them (the strip only shows some).
            let n_tabs = self.space().ws.tabs.len();
            if n_tabs > 6 {
                let label = RichText::new(format!("{} {n_tabs}", icon::CARET_DOWN)).size(12.0).color(t.text_dim.0);
                let all = ui.add(egui::Button::new(label).frame(false).min_size(Vec2::new(36.0, 24.0))).on_hover_text("All tabs");
                egui::Popup::menu(&all).show(|ui| {
                    ui.set_width(240.0);
                    crate::theme::scroll(ui, egui::ScrollArea::vertical().max_height(420.0), |ui| {
                        let ws = &self.spaces[self.active_space].ws;
                        for i in 0..ws.tabs.len() {
                            let label = ws.tab_title(i);
                            let mut text = format!("{}  {}", label.icon, label.title);
                            if label.attention {
                                text.push_str("  ");
                                text.push_str(icon::SQUARE);
                            }
                            let active = i == ws.active_tab;
                            let color = if active { t.text.0 } else { t.text_dim.0 };
                            let r = ui.add(
                                egui::Button::new(RichText::new(text).color(color))
                                    .selected(active)
                                    .min_size(Vec2::new(ui.available_width(), 22.0)),
                            );
                            if r.clicked() {
                                select = Some(i);
                            }
                        }
                    });
                });
            }
            ui.add_space(6.0);
            let plus = ui
                .add(
                    egui::Button::new(RichText::new(icon::PLUS).size(15.0).color(t.text_dim.0))
                        .fill(t.surface.0)
                        .corner_radius(crate::theme::radius::LARGE)
                        .min_size(Vec2::splat(28.0)),
                )
                .on_hover_text("New tab");
            egui::Popup::menu(&plus).show(|ui| self.new_tab_menu(ui));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, &t, icon::GEAR_SIX, "Settings").clicked() {
                    self.settings_win.open = true;
                }
                if icon_button(ui, &t, icon::SQUARE_SPLIT_VERTICAL, "Split down").clicked() {
                    self.cmds.push(AppCommand::SplitTerminal(SplitDir::Vertical));
                }
                if icon_button(ui, &t, icon::SQUARE_SPLIT_HORIZONTAL, "Split right").clicked() {
                    self.cmds.push(AppCommand::SplitTerminal(SplitDir::Horizontal));
                }
            });
        });
        if let Some((from, to)) = moved {
            self.space_mut().ws.move_tab(from, to);
        }
        if let Some(i) = select {
            self.space_mut().ws.select_tab(i);
        }
        if let Some(i) = close {
            self.confirm_or(Confirm::CloseTab(i));
        }
    }

    /// The "+" menu (mirrors Psst): Terminal, Blocks, Agents ▸, Privacy,
    /// Editor, Preview, Git Graph, plus a shell picker.
    fn new_tab_menu(&mut self, ui: &mut egui::Ui) {
        let t = self.theme.clone();
        ui.set_width(230.0);
        let p = primary();
        let item = |ui: &mut egui::Ui, ic: &str, label: &str, hint: &str| {
            let mut job = egui::text::LayoutJob::default();
            let fmt = |color: Color32| egui::TextFormat { color, font_id: egui::FontId::proportional(13.0), ..Default::default() };
            job.append(&format!("{ic}   {label}"), 0.0, fmt(t.text.0));
            let r = ui.add(egui::Button::new(job).frame(false).min_size(Vec2::new(ui.available_width(), 24.0)));
            if !hint.is_empty() {
                ui.painter().text(
                    r.rect.right_center() - Vec2::new(6.0, 0.0),
                    egui::Align2::RIGHT_CENTER,
                    hint,
                    egui::FontId::proportional(11.0),
                    t.text_faint.0,
                );
            }
            r
        };
        if item(ui, icon::TERMINAL_WINDOW, "Terminal", &shortcut_label(p, "T")).clicked() {
            self.cmds.push(AppCommand::OpenTerminal { cwd: None, profile: None });
        }
        if item(ui, icon::ROWS, "Blocks", "").on_hover_text("Terminal with the editor-like command input").clicked() {
            self.new_terminal_tab(ui.ctx(), SpawnExtras { input_bar: Some(true), ..Default::default() });
        }
        let agents_hint = shortcut_label(Modifiers::COMMAND | Modifiers::SHIFT, "L");
        if item(ui, icon::ROBOT, "Agents…", &agents_hint).on_hover_text("Launch 1–50 coding agents").clicked() {
            self.open_launcher(ui.ctx());
        }
        if item(ui, icon::DETECTIVE, "Privacy", "").on_hover_text("No shell history, not saved in spaces").clicked() {
            self.new_terminal_tab(ui.ctx(), SpawnExtras { private: true, ..Default::default() });
        }
        if item(ui, icon::FILE_PLUS, "Editor", "").on_hover_text("Create a new file and edit it").clicked() {
            self.new_file_prompt = Some(String::new());
        }
        if item(ui, icon::GLOBE, "Preview", "").clicked() {
            self.preview_prompt = Some("http://localhost:3000".into());
        }
        if item(ui, icon::TREE_STRUCTURE, "Git Graph", "").clicked() {
            self.cmds.push(AppCommand::OpenGitHistory);
        }
        if self.profiles.len() > 1 {
            ui.separator();
            ui.menu_button(format!("{}   Shell", icon::LIST), |ui| {
                ui.set_min_width(180.0);
                for prof in self.profiles.clone() {
                    if ui.button(&prof.name).clicked() {
                        self.cmds.push(AppCommand::OpenTerminal { cwd: None, profile: Some(prof.id.clone()) });
                    }
                }
            });
        }
    }

    fn open_launcher(&mut self, egui_ctx: &egui::Context) {
        self.launcher.show(&self.settings, egui_ctx);
    }

    /// New terminal tab with extra options (privacy, input bar).
    fn new_terminal_tab(&mut self, egui_ctx: &egui::Context, extras: SpawnExtras) {
        let cwd = self.active_terminal_cwd().unwrap_or_else(|| self.root().to_path_buf());
        let prof = self.profile(None);
        match TerminalPane::spawn_with(&prof, Some(&cwd), None, &extras, &self.settings, egui_ctx) {
            Ok(term) => {
                self.space_mut().ws.add_tab(Box::new(term));
            }
            Err(e) => self.notify(NotifyKind::Error, format!("Could not start {}: {e:#}", prof.name)),
        }
    }

    /// Start the agents of a launch request: a grid tab right away (at most
    /// 16 panes), or one tab per agent through the spawn queue.
    fn launch_agents(&mut self, egui_ctx: &egui::Context, req: &LaunchRequest) {
        let cwd = self.active_terminal_cwd().unwrap_or_else(|| self.root().to_path_buf());
        let count = req.count.clamp(1, agents::MAX_INSTANCES);
        match req.arrangement.effective(count) {
            Arrangement::Grid => {
                let prof = self.profile(None);
                let mut panes: Vec<Box<dyn PaneView>> = Vec::new();
                let mut error = None;
                for _ in 0..count {
                    match TerminalPane::spawn_with(&prof, Some(&cwd), Some(&req.command), &SpawnExtras::default(), &self.settings, egui_ctx) {
                        Ok(term) => panes.push(Box::new(term)),
                        Err(e) => error = Some(e),
                    }
                }
                if let Some(e) = error {
                    self.notify(NotifyKind::Error, format!("Could not start {}: {e:#}", prof.name));
                }
                if !panes.is_empty() {
                    let title = agents::group_title(&req.agent, panes.len());
                    self.space_mut().ws.add_grid_tab(panes, Some(title));
                }
            }
            Arrangement::Tabs => {
                if count > 1 {
                    self.notify(NotifyKind::Info, format!("Launching {count} × {}…", req.agent.label));
                }
                let space = self.active_space;
                self.spawn_queue.extend((1..=count).map(|index| PendingAgentTab {
                    space,
                    agent: req.agent,
                    command: req.command.clone(),
                    cwd: cwd.clone(),
                    index,
                    count,
                }));
            }
        }
    }

    /// Spawn a few queued agent tabs per frame so launching 50 never freezes
    /// the UI. Tabs open in order right after each other; the first one is
    /// focused when the batch is done.
    fn drain_spawn_queue(&mut self, egui_ctx: &egui::Context) {
        const PER_FRAME: usize = 3;
        for _ in 0..PER_FRAME {
            let Some(job) = self.spawn_queue.pop_front() else { return };
            if job.space >= self.spaces.len() {
                continue; // its space was closed meanwhile
            }
            let prof = self.profile(None);
            match TerminalPane::spawn_with(&prof, Some(&job.cwd), Some(&job.command), &SpawnExtras::default(), &self.settings, egui_ctx) {
                Ok(term) => {
                    let ws = &mut self.spaces[job.space].ws;
                    let id = ws.add_tab(Box::new(term));
                    if let Some(ti) = ws.tab_of(id) {
                        ws.tabs[ti].title = Some(agents::tab_title(&job.agent, job.index, job.count));
                    }
                    if job.index == 1 {
                        self.spawn_first = Some((job.space, id));
                    }
                }
                Err(e) => self.notify(NotifyKind::Error, format!("Could not start {} {}: {e:#}", job.agent.label, job.index)),
            }
            if job.index == job.count {
                if let Some((space, id)) = self.spawn_first.take() {
                    if space == self.active_space {
                        self.spaces[space].ws.focus(id);
                    }
                }
            }
        }
        egui_ctx.request_repaint();
    }

    /// Draw the agent launcher dialog.
    fn launcher_ui(&mut self, ctx: &egui::Context) {
        let t = self.theme.clone();
        let mut changed = false;
        let request = self.launcher.ui(ctx, &t, &mut self.settings, &mut changed);
        if changed {
            self.persist_settings();
        }
        if let Some(req) = request {
            self.launch_agents(ctx, &req);
        }
    }

    /// Create `name` (relative to the workspace root) and open it.
    fn create_and_open(&mut self, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let path = self.root().join(name);
        let result = (|| -> std::io::Result<()> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => Ok(()),
                // Already there: just open it.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && path.is_file() => Ok(()),
                Err(e) => Err(e),
            }
        })();
        match result {
            Ok(()) => {
                self.cmds.push(AppCommand::OpenFile(path));
                self.cmds.push(AppCommand::RefreshGit);
            }
            Err(e) => self.notify(NotifyKind::Error, format!("Cannot create {name}: {e}")),
        }
    }

    fn activity_bar(&mut self, ui: &mut egui::Ui) {
        let t = self.theme.clone();
        ui.vertical_centered(|ui| {
            ui.add_space(6.0);
            let items = [(SidebarView::Explorer, icon::FILES, "Explorer"), (SidebarView::Git, icon::GIT_BRANCH, "Source Control")];
            for (view, ic, tip) in items {
                let active = self.sidebar_open && self.sidebar == view;
                let color = if active { t.accent.0 } else { t.text_faint.0 };
                let r = ui.add(egui::Button::new(RichText::new(ic).size(20.0).color(color)).frame(false)).on_hover_text(tip);
                if view == SidebarView::Git {
                    let n = self.git.change_count();
                    if n > 0 {
                        let c = r.rect.right_bottom() - Vec2::new(4.0, 4.0);
                        let text = if n > 99 { "99+".to_string() } else { n.to_string() };
                        let galley = ui.painter().layout_no_wrap(text, egui::FontId::proportional(9.0), t.bg.0);
                        let badge = egui::Rect::from_center_size(c, Vec2::new((galley.size().x + 6.0).max(14.0), 13.0));
                        ui.painter().rect(badge, crate::theme::radius::SMALL, t.text.0, Stroke::new(1.5, t.pane_fill(t.panel)), egui::StrokeKind::Outside);
                        ui.painter().galley(badge.center() - galley.size() / 2.0, galley, t.bg.0);
                    }
                }
                if r.clicked() {
                    if active {
                        self.sidebar_open = false;
                    } else {
                        self.sidebar_open = true;
                        self.sidebar = view;
                        if view == SidebarView::Git {
                            let root = self.root().to_path_buf();
                            self.git.refresh(&root);
                        }
                    }
                }
                ui.add_space(8.0);
            }
            if ui
                .add(egui::Button::new(RichText::new(icon::TREE_STRUCTURE).size(20.0).color(t.text_faint.0)).frame(false))
                .on_hover_text("Git history")
                .clicked()
            {
                self.cmds.push(AppCommand::OpenGitHistory);
            }
            ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                ui.add_space(6.0);
                if ui
                    .add(egui::Button::new(RichText::new(icon::GEAR_SIX).size(20.0).color(t.text_faint.0)).frame(false))
                    .on_hover_text("Settings")
                    .clicked()
                {
                    self.settings_win.open = true;
                }
                if ui
                    .add(egui::Button::new(RichText::new(icon::MAGNIFYING_GLASS).size(20.0).color(t.text_faint.0)).frame(false))
                    .on_hover_text("Command palette")
                    .clicked()
                {
                    self.cmds.push(AppCommand::OpenCommandPalette);
                }
            });
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let t = self.theme.clone();
        let dim = |s: String| RichText::new(s).size(11.5).color(t.text_dim.0);
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            // Space switcher.
            let name = self.space().name.clone();
            let r = ui.add(egui::Button::new(dim(format!("{} {name}", icon::STACK))).frame(false)).on_hover_text("Spaces");
            egui::Popup::menu(&r).show(|ui| {
                ui.set_min_width(200.0);
                for i in 0..self.spaces.len() {
                    let label = format!("{}  {}", if i == self.active_space { icon::CHECK } else { "  " }, self.spaces[i].name);
                    if ui.button(label).on_hover_text(self.spaces[i].root.display().to_string()).clicked() {
                        self.switch_space(i);
                    }
                }
                ui.separator();
                if ui.button(format!("{} New space…", icon::PLUS)).clicked() {
                    self.do_action(AppAction::NewSpace, ui.ctx());
                }
                if ui.button(format!("{} Rename space…", icon::PENCIL_SIMPLE)).clicked() {
                    self.rename_space = Some(self.space().name.clone());
                }
                if self.spaces.len() > 1 && ui.button(format!("{} Close space", icon::X)).clicked() {
                    self.confirm_or(Confirm::CloseSpace(self.active_space));
                }
            });
            let root = self.root().display().to_string();
            if ui.add(egui::Button::new(dim(format!("{} {}", icon::FOLDER_SIMPLE, short_path(&root)))).frame(false)).on_hover_text("Open folder…").clicked() {
                self.do_action(AppAction::OpenFolder, ui.ctx());
            }
            if let Some(b) = self.git.branch_label() {
                if ui.add(egui::Button::new(dim(format!("{} {b}", icon::GIT_BRANCH))).frame(false)).clicked() {
                    self.do_action(AppAction::ShowGit, ui.ctx());
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                for s in self.lsp.status() {
                    ui.label(dim(s));
                }
                let id = self.space().ws.active_pane_id();
                let shell = id.and_then(|id| {
                    let ws = &mut self.spaces[self.active_space].ws;
                    ws.get_as::<TerminalPane>(id).map(|t| t.profile().name.clone())
                });
                if let Some(s) = shell {
                    ui.label(dim(s));
                }
            });
        });
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        let t = self.theme.clone();
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() / 2.0 - 90.0).max(10.0));
            ui.label(RichText::new(crate::APP_NAME).size(32.0).color(t.text.0));
            ui.add_space(14.0);
            let p = primary();
            let rows = [
                ("New terminal", shortcut_label(p, "T"), AppAction::NewTerminal),
                ("Go to file", if cfg!(target_os = "macos") { shortcut_label(p, "P") } else { shortcut_label(p, "O") }, AppAction::QuickOpen),
                ("Command palette", shortcut_label(p | if cfg!(target_os = "macos") { Modifiers::SHIFT } else { Modifiers::NONE }, "P"), AppAction::QuickOpen),
                ("Open folder", if cfg!(target_os = "macos") { shortcut_label(p, "O") } else { shortcut_label(p, "K") }, AppAction::OpenFolder),
            ];
            for (i, (label, sc, a)) in rows.into_iter().enumerate() {
                let r = ui.add(egui::Button::new(RichText::new(format!("{label}   {sc}")).color(t.text_dim.0)).frame(false));
                if r.clicked() {
                    if i == 2 {
                        self.cmds.push(AppCommand::OpenCommandPalette);
                    } else {
                        self.do_action(a, ui.ctx());
                    }
                }
            }
        });
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        const LIFE: Duration = Duration::from_secs(6);
        self.toasts.retain(|t| t.born.elapsed() < LIFE * if t.action.is_some() { 3 } else { 1 } || t.kind == NotifyKind::Error && t.born.elapsed() < LIFE * 2);
        if self.toasts.is_empty() {
            return;
        }
        let t = self.theme.clone();
        let mut dismiss = None;
        let mut run = None;
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-12.0, -34.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_max_width(380.0);
                for (i, toast) in self.toasts.iter().enumerate().rev().take(5) {
                    let accent = match toast.kind {
                        NotifyKind::Info => t.text_dim.0,
                        NotifyKind::Success => t.success.0,
                        NotifyKind::Warning => t.warning.0,
                        NotifyKind::Error => t.error.0,
                    };
                    egui::Frame::new()
                        .fill(t.panel.0)
                        .stroke(Stroke::new(1.0, t.border.0))
                        .corner_radius(crate::theme::radius::MEDIUM)
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (mark, _) = ui.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
                                crate::theme::marker(ui.painter(), mark.center(), 7.0, accent);
                                ui.add(egui::Label::new(RichText::new(&toast.text).color(t.text.0)).wrap());
                                if let Some((label, cmd)) = &toast.action {
                                    if ui.button(label).clicked() {
                                        run = Some(cmd.clone());
                                        dismiss = Some(i);
                                    }
                                }
                                if ui.add(egui::Button::new(RichText::new(icon::X).color(t.text_faint.0)).frame(false)).clicked() {
                                    dismiss = Some(i);
                                }
                            });
                        });
                    ui.add_space(6.0);
                }
            });
        if let Some(i) = dismiss {
            self.toasts.remove(i);
        }
        if let Some(c) = run {
            self.cmds.push(c);
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let t = self.theme.clone();
        let frame = egui::Frame::new().fill(t.panel.0).stroke(Stroke::new(1.0, t.border.0)).corner_radius(8).inner_margin(16);

        if let Some(c) = &self.confirm {
            let msg = match c {
                Confirm::ClosePane(_) | Confirm::CloseTab(_) => "This tab has unsaved changes or a running process. Close it anyway?",
                Confirm::CloseSpace(_) => "This space has unsaved changes or running processes. Close it anyway?",
                Confirm::Quit => "You have unsaved changes. Quit anyway?",
            };
            // Cancel is the default: it takes focus when the dialog opens, so
            // Enter only discards when the user has moved focus to the
            // destructive button (egui activates a focused button on Enter).
            let just_opened = !self.confirm_shown;
            let mut result = None;
            let m = egui::Modal::new(egui::Id::unique("confirm")).frame(frame).show(ctx, |ui| {
                ui.set_max_width(360.0);
                ui.label(RichText::new(msg).color(t.text.0));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let cancel = ui.button("Cancel");
                    if just_opened {
                        cancel.request_focus();
                    }
                    if cancel.clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        result = Some(false);
                    }
                    let b = ui.add(egui::Button::new(RichText::new("Discard & close").color(t.error.0)));
                    if b.clicked() {
                        result = Some(true);
                    }
                });
            });
            self.confirm_shown = true;
            if m.should_close() && result.is_none() {
                result = Some(false);
            }
            if let Some(ok) = result {
                let c = self.confirm.take().expect("checked");
                self.confirm_shown = false;
                if ok {
                    self.execute_confirmed(c);
                    if self.quit_confirmed {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            }
        }

        if let Some(mut name) = self.rename_space.take() {
            let mut done = None;
            egui::Modal::new(egui::Id::unique("rename_space")).frame(frame).show(ctx, |ui| {
                ui.label("Space name");
                let r = ui.add(egui::TextEdit::singleline(&mut name).desired_width(280.0));
                r.request_focus();
                if ui.input(|i| i.key_pressed(Key::Enter)) {
                    done = Some(true);
                }
                if ui.input(|i| i.key_pressed(Key::Escape)) {
                    done = Some(false);
                }
            });
            match done {
                Some(true) => {
                    let n = name.trim();
                    if !n.is_empty() {
                        self.space_mut().name = n.to_string();
                    }
                }
                Some(false) => {}
                None => self.rename_space = Some(name),
            }
        }

        if let Some(mut name) = self.new_file_prompt.take() {
            let mut done = None;
            egui::Modal::new(egui::Id::unique("new_file_prompt")).frame(frame).show(ctx, |ui| {
                ui.label("New file");
                ui.label(RichText::new("Path relative to the workspace root; folders are created.").small().color(t.text_faint.0));
                let r = ui.add(egui::TextEdit::singleline(&mut name).hint_text("src/notes.md").desired_width(320.0));
                r.request_focus();
                if ui.input(|i| i.key_pressed(Key::Enter)) {
                    done = Some(true);
                }
                if ui.input(|i| i.key_pressed(Key::Escape)) {
                    done = Some(false);
                }
            });
            match done {
                Some(true) => self.create_and_open(&name),
                Some(false) => {}
                None => self.new_file_prompt = Some(name),
            }
        }

        if let Some(mut url) = self.preview_prompt.take() {
            let mut done = None;
            egui::Modal::new(egui::Id::unique("preview_prompt")).frame(frame).show(ctx, |ui| {
                ui.label("Preview URL");
                let r = ui.add(egui::TextEdit::singleline(&mut url).desired_width(320.0));
                r.request_focus();
                if ui.input(|i| i.key_pressed(Key::Enter)) {
                    done = Some(true);
                }
                if ui.input(|i| i.key_pressed(Key::Escape)) {
                    done = Some(false);
                }
            });
            match done {
                Some(true) => {
                    let u = url.trim();
                    if !u.is_empty() {
                        let u = normalize_url(u).unwrap_or_else(|| u.to_string());
                        self.cmds.push(AppCommand::OpenPreview(u));
                    }
                }
                Some(false) => {}
                None => self.preview_prompt = Some(url),
            }
        }
    }

    fn paint_background(&mut self, ui: &egui::Ui) {
        let Some(path) = self.theme.background_image.clone() else { return };
        let key = (path.clone(), self.theme.background_blur.max(0.0) as u32);
        if let Some(p) = &self.bg_pending {
            use std::sync::mpsc::TryRecvError;
            let result = match p.rx.try_recv() {
                Ok(img) => Some(img),
                Err(TryRecvError::Disconnected) => Some(None),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(img) = result {
                if let Some(p) = self.bg_pending.take().filter(|p| p.key == key) {
                    let tex = img.map(|ci| ui.ctx().load_texture("bg-image", ci, egui::TextureOptions::LINEAR));
                    if tex.is_none() {
                        self.notify(NotifyKind::Warning, format!("Cannot load background image {}", path.display()));
                    }
                    self.bg = Some(BgImage { key: p.key, tex });
                }
            }
        }
        // Keep painting the previous texture while the new one decodes.
        let wanted = self.bg.as_ref().is_none_or(|b| b.key != key) && self.bg_pending.as_ref().is_none_or(|p| p.key != key);
        if wanted {
            let (tx, rx) = std::sync::mpsc::channel();
            let (p, blur, ctx) = (path.clone(), key.1, ui.ctx().clone());
            std::thread::spawn(move || {
                let _ = tx.send(decode_bg_image(&p, blur));
                ctx.request_repaint();
            });
            self.bg_pending = Some(BgPending { key, rx });
        }
        if let Some(tex) = self.bg.as_ref().and_then(|b| b.tex.as_ref()) {
            let screen = ui.ctx().content_rect();
            // Cover-fit.
            let size = tex.resolution_vec2();
            let scale = (screen.width() / size.x).max(screen.height() / size.y);
            let draw = egui::Rect::from_center_size(screen.center(), size * scale);
            let alpha = (self.theme.background_opacity.clamp(0.0, 1.0) * 255.0) as u8;
            ui.ctx().layer_painter(egui::LayerId::background()).image(
                tex.id(),
                draw,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::from_white_alpha(alpha),
            );
        }
    }
}

/// Remove the queued jobs of closed space `closed` and renumber later ones.
fn shift_queued_spaces(queue: &mut VecDeque<PendingAgentTab>, first: &mut Option<(usize, PaneId)>, closed: usize) {
    queue.retain(|j| j.space != closed);
    for j in queue.iter_mut().filter(|j| j.space > closed) {
        j.space -= 1;
    }
    match first {
        Some((s, _)) if *s == closed => *first = None,
        Some((s, _)) if *s > closed => *s -= 1,
        _ => {}
    }
}

/// Decode, downscale and blur a background image (slow: run off the UI thread).
fn decode_bg_image(path: &Path, blur: u32) -> Option<egui::ColorImage> {
    let img = image::open(path).ok()?;
    // Downscale huge images first: blur cost and VRAM.
    let img = if img.width() > 2560 || img.height() > 2560 { img.thumbnail(2560, 2560) } else { img };
    let img = if blur > 0 { img.blur(blur as f32) } else { img };
    let rgba = img.to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
}

/// Close every pane of a space, telling the LSP about closed documents.
fn close_space_panes(sp: &mut Space, lsp: &mut LspManager) {
    for id in sp.ws.pane_ids() {
        if let Some(e) = sp.ws.get_as::<EditorPane>(id) {
            let p = e.path().to_path_buf();
            lsp.did_close(&p);
        }
    }
    sp.ws.close_all();
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || (a.canonicalize().ok().is_some_and(|x| b.canonicalize().ok().is_some_and(|y| x == y)))
}

fn short_path(p: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        let h = home.display().to_string();
        if let Some(rest) = p.strip_prefix(&h) {
            return format!("~{rest}");
        }
    }
    p.to_string()
}

struct TabResp {
    clicked: bool,
    close: bool,
    middle: bool,
    dropped_on: Option<usize>,
}

#[derive(Clone, Copy)]
struct TabDrag(usize);

/// One tab in the strip. `compact`: many tabs, so they're narrower.
/// `reveal`: scroll this tab into view.
fn tab_button(
    ui: &mut egui::Ui,
    t: &Theme,
    tab: &TabLabel,
    active: bool,
    index: usize,
    compact: bool,
    reveal: bool,
) -> TabResp {
    let font = egui::FontId::proportional(13.0);
    let (ic, title, dirty) = (tab.icon, tab.title.as_str(), tab.dirty);
    let label = if ic.is_empty() { title.to_string() } else { format!("{ic}  {title}") };
    let galley = ui.painter().layout_no_wrap(label, font, if active { t.text.0 } else { t.text_dim.0 });
    let (min_w, max_w) = if compact { (72.0, 160.0) } else { (90.0, 240.0) };
    let w = (galley.size().x + 40.0).clamp(min_w, max_w);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 30.0), Sense::click_and_drag());
    if reveal {
        resp.scroll_to_me(Some(Align::Center));
    }
    let hovered = resp.hovered();
    if active || hovered {
        let fill = if active { t.surface_active.0 } else { t.surface.0 };
        let stroke = if active { Stroke::new(1.0, t.border.0) } else { Stroke::NONE };
        ui.painter().rect(rect, crate::theme::radius::LARGE, fill, stroke, egui::StrokeKind::Inside);
    }
    // Attention: a bright marker at the left edge (bell / agent waiting).
    let lead = if tab.attention {
        crate::theme::marker(ui.painter(), egui::pos2(rect.left() + 8.0, rect.center().y), 6.0, t.accent.0);
        16.0
    } else {
        10.0
    };
    let text_rect = egui::Rect::from_min_max(rect.min + Vec2::new(lead, 0.0), rect.max - Vec2::new(24.0, 0.0));
    ui.painter().with_clip_rect(text_rect).galley(
        egui::pos2(text_rect.left(), rect.center().y - galley.size().y / 2.0),
        galley,
        t.text.0,
    );
    let close_rect = egui::Rect::from_center_size(egui::pos2(rect.right() - 13.0, rect.center().y), Vec2::splat(16.0));
    let close_resp = ui.interact(close_rect, ui.scope_id().with(("tab-close", index)), Sense::click());
    if close_resp.hovered() {
        ui.painter().rect_filled(close_rect, crate::theme::radius::SMALL, t.surface_active.0);
    }
    if dirty && !close_resp.hovered() && !hovered {
        crate::theme::marker(ui.painter(), close_rect.center(), 7.0, t.text.0);
    } else if hovered || active {
        ui.painter().text(close_rect.center(), egui::Align2::CENTER_CENTER, icon::X, egui::FontId::proportional(11.0), t.text_dim.0);
    }

    resp.dnd_set_drag_payload(TabDrag(index));
    let mut dropped_on = None;
    if let Some(p) = resp.dnd_release_payload::<TabDrag>() {
        dropped_on = Some(p.0);
    }
    if resp.dnd_hover_payload::<TabDrag>().is_some() {
        ui.painter().line_segment([rect.left_top(), rect.left_bottom()], Stroke::new(2.0, t.accent.0));
    }
    TabResp {
        clicked: resp.clicked() && !close_resp.clicked(),
        close: close_resp.clicked(),
        middle: resp.middle_clicked(),
        dropped_on,
    }
}

fn icon_button(ui: &mut egui::Ui, t: &Theme, ic: &str, tip: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(ic).size(15.0).color(t.text_dim.0)).frame(false).min_size(Vec2::new(24.0, 24.0)))
        .on_hover_text(tip)
}

impl eframe::App for PsstApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.lsp.poll();
        if !self.spawn_queue.is_empty() {
            self.drain_spawn_queue(ctx);
        }
        // Explorer background results (renames, watcher events) are processed
        // even while the sidebar shows something else.
        self.explorer.poll(ctx, &self.settings, &mut self.cmds);
        if self.last_git_refresh.elapsed() > Duration::from_secs(3) {
            let root = self.root().to_path_buf();
            self.git.refresh(&root);
            self.last_git_refresh = Instant::now();
        }
        ctx.request_repaint_after(Duration::from_secs(3));
        if self.last_save.elapsed() > Duration::from_secs(30) {
            self.save_spaces();
            self.last_save = Instant::now();
        }
        // Notifications from panes (agents waiting for input, finished
        // tasks): a toast that can jump to the pane, and a dock bounce /
        // taskbar flash when the window isn't focused.
        let mut pinged = false;
        for si in 0..self.spaces.len() {
            let ids = self.spaces[si].ws.pane_ids();
            for id in ids {
                let ws = &mut self.spaces[si].ws;
                let Some(msg) = ws.pane_mut(id).and_then(|p| p.take_notification()) else { continue };
                let tab = ws.tab_of(id).map(|ti| ws.tab_title(ti).title).unwrap_or_default();
                let text = if tab.is_empty() { msg } else { format!("{tab}: {msg}") };
                self.toasts.push(Toast {
                    text,
                    kind: NotifyKind::Info,
                    born: Instant::now(),
                    action: Some(("Show".into(), AppCommand::FocusPane { space: si, pane: id })),
                });
                pinged = true;
            }
        }
        if pinged && !ctx.input(|i| i.viewport().focused.unwrap_or(true)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        }

        // Close panes whose shell exited.
        for sp in &mut self.spaces {
            let exited: Vec<PaneId> = sp
                .ws
                .pane_ids()
                .into_iter()
                .filter(|id| sp.ws.get_as::<TerminalPane>(*id).is_some_and(|t| t.is_exited()))
                .collect();
            for id in exited {
                sp.ws.close_pane(id);
            }
        }
        // Quit confirmation for unsaved editors.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit_confirmed {
            if self.needs_confirm(&Confirm::Quit) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.confirm = Some(Confirm::Quit);
            } else {
                self.quit_confirmed = true;
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.first_frame {
            self.first_frame = false;
            let root = self.root().to_path_buf();
            self.git.refresh(&root);
        }
        self.shortcuts(&ctx);
        self.paint_background(ui);
        let t = self.theme.clone();
        let bar = |fill| egui::Frame::new().fill(fill).inner_margin(egui::Margin::symmetric(8, 0));

        crate::titlebar::hide_traffic_lights(frame);
        egui::Panel::top("tabbar")
            .exact_size(crate::titlebar::BAR_HEIGHT)
            .frame(bar(t.pane_fill(t.panel)))
            .show(ui, |ui| self.tab_bar(ui));
        ui.painter().hline(ui.max_rect().x_range(), ui.min_rect().top() + crate::titlebar::BAR_HEIGHT, Stroke::new(1.0, t.border.0));

        egui::Panel::bottom("statusbar")
            .exact_size(24.0)
            .frame(bar(t.pane_fill(t.panel)).stroke(Stroke::new(1.0, t.border.0)))
            .show(ui, |ui| self.status_bar(ui));

        egui::Panel::left("activity")
            .exact_size(44.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(t.pane_fill(t.panel)).stroke(Stroke::new(1.0, t.border.0)))
            .show(ui, |ui| self.activity_bar(ui));

        let window: Option<&dyn raw_window_handle::HasWindowHandle> = Some(frame);
        if self.sidebar_open {
            egui::Panel::left("sidebar")
                .default_size(260.0)
                .size_range(160.0..=600.0)
                .resizable(true)
                .frame(egui::Frame::new().fill(t.pane_fill(t.panel)).stroke(Stroke::new(1.0, t.border.0)).inner_margin(egui::Margin::symmetric(6, 6)))
                .show(ui, |ui| {
                    let root = self.spaces[self.active_space].root.clone();
                    let mut ctxm = Ctx {
                        theme: &self.theme,
                        settings: &self.settings,
                        root: &root,
                        cmds: &mut self.cmds,
                        lsp: &mut self.lsp,
                        window,
                    };
                    match self.sidebar {
                        SidebarView::Explorer => self.explorer.ui(ui, &mut ctxm),
                        SidebarView::Git => self.git.ui(ui, &mut ctxm),
                    }
                });
        }

        egui::CentralPanel::no_frame().frame(egui::Frame::new().fill(t.pane_fill(t.bg))).show(ui, |ui| {
            if self.space().ws.is_empty() {
                self.empty_state(ui);
            } else {
                let sp = &mut self.spaces[self.active_space];
                let mut ctxm = Ctx {
                    theme: &self.theme,
                    settings: &self.settings,
                    root: &sp.root,
                    cmds: &mut self.cmds,
                    lsp: &mut self.lsp,
                    window,
                };
                sp.ws.ui(ui, &mut ctxm);
            }
        });
        // Panes of inactive spaces are hidden.
        for (i, sp) in self.spaces.iter_mut().enumerate() {
            if i != self.active_space {
                for (_, p) in sp.ws.panes_mut() {
                    p.on_hidden();
                }
            }
        }

        // Overlays.
        let items = self.palette_items();
        if let Some(r) = self.palette.ui(&ctx, &t, &items) {
            match r {
                PaletteResult::Action(a) => self.do_action(a, &ctx),
                PaletteResult::File(p) => self.cmds.push(AppCommand::OpenFile(p)),
            }
        }
        let changed = self.settings_win.ui(&ctx, &mut self.settings, &mut self.themes);
        if changed.theme {
            self.apply_theme(&ctx);
        }
        if changed.fonts {
            crate::fonts::install(&ctx, &self.settings);
            ctx.set_zoom_factor(self.settings.ui_scale);
        }
        if changed.lsp {
            let root = self.root().to_path_buf();
            self.lsp.configure(&self.settings.lsp, &root);
        }
        self.launcher_ui(&ctx);
        self.dialogs(&ctx);
        self.toasts_ui(&ctx);
        self.dispatch(&ctx);
    }

    fn save(&mut self, _storage: &mut dyn eframe::Storage) {}

    fn on_exit(&mut self) {
        self.settings_win.flush(&self.settings, &mut self.themes);
        self.save_spaces();
        for sp in &mut self.spaces {
            close_space_panes(sp, &mut self.lsp);
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.theme.bg.0.to_normalized_gamma_f32()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AGENTS;

    fn job(space: usize, index: usize) -> PendingAgentTab {
        PendingAgentTab {
            space,
            agent: AGENTS[0],
            command: String::new(),
            cwd: PathBuf::new(),
            index,
            count: 3,
        }
    }

    #[test]
    fn closing_a_space_remaps_queued_jobs() {
        let mut q: VecDeque<_> = [job(1, 1), job(1, 2), job(2, 1)].into();
        let mut first = Some((1, 7));
        shift_queued_spaces(&mut q, &mut first, 0);
        assert_eq!(q.iter().map(|j| j.space).collect::<Vec<_>>(), [0, 0, 1]);
        assert_eq!(first.map(|f| f.0), Some(0));
    }

    #[test]
    fn closing_the_target_space_drops_its_jobs() {
        let mut q: VecDeque<_> = [job(1, 1), job(2, 1)].into();
        let mut first = Some((1, 7));
        shift_queued_spaces(&mut q, &mut first, 1);
        assert_eq!(q.iter().map(|j| j.space).collect::<Vec<_>>(), [1]);
        assert!(first.is_none());
    }

    #[test]
    fn decode_bg_image_downscales_and_rejects_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.png");
        image::RgbaImage::new(3000, 10).save(&big).unwrap();
        let ci = decode_bg_image(&big, 2).unwrap();
        assert!(ci.resolution()[0] <= 2560);
        let bad = dir.path().join("bad.png");
        std::fs::write(&bad, b"nope").unwrap();
        assert!(decode_bg_image(&bad, 0).is_none());
    }
}

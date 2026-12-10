//! The settings window: every field of [`Settings`], the theme picker and
//! theme editor, and a keyboard shortcut reference.
//!
//! Changes apply immediately and are reported through [`SettingsChanged`] so
//! the app can react. They are written to disk shortly after the last change
//! (and at once when the window closes).

mod appearance;
mod dialogs;
mod lsp;
mod sections;
mod shortcuts;
mod store;
mod widgets;

pub use dialogs::check_font;
pub use store::{file_stem_for, themes_dir, ThemeStore};

use crate::settings::Settings;
use crate::shell::ShellProfile;
use crate::theme::Theme;
use dialogs::{Outcome, PendingDialog, Purpose};
use egui::{vec2, Align, Key, Layout, RichText, Stroke};
use egui_phosphor::regular as icon;
use std::time::{Duration, Instant};

/// How long after the last change settings and themes are written to disk.
const SAVE_DELAY: Duration = Duration::from_millis(400);
/// How long a non-error status message stays in the footer.
const STATUS_LIFETIME: Duration = Duration::from_secs(5);

/// What changed this frame, so the app can react.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsChanged {
    /// Any setting or the active theme changed.
    pub any: bool,
    /// The active theme (its name or its colors) changed: re-apply it.
    pub theme: bool,
    /// UI scale, UI font size or the custom font changed: reinstall fonts.
    pub fonts: bool,
    /// Language server settings changed: reconfigure the servers.
    pub lsp: bool,
}

impl SettingsChanged {
    /// Compare the settings before and after a frame. `theme_edited` says that
    /// the active theme's contents changed (which the settings do not show).
    fn between(before: &Settings, after: &Settings, theme_edited: bool) -> Self {
        Self {
            any: before != after || theme_edited,
            theme: theme_edited || before.theme != after.theme,
            fonts: before.ui_scale != after.ui_scale
                || before.ui_font_size != after.ui_font_size
                || before.mono_font != after.mono_font,
            lsp: before.lsp != after.lsp,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
enum Section {
    #[default]
    General,
    Terminal,
    Editor,
    Lsp,
    Explorer,
    Appearance,
    Shortcuts,
    About,
}

impl Section {
    const ALL: [Section; 8] = [
        Section::General,
        Section::Terminal,
        Section::Editor,
        Section::Lsp,
        Section::Explorer,
        Section::Appearance,
        Section::Shortcuts,
        Section::About,
    ];

    fn title(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Terminal => "Terminal",
            Section::Editor => "Editor",
            Section::Lsp => "Language Servers",
            Section::Explorer => "Explorer",
            Section::Appearance => "Appearance",
            Section::Shortcuts => "Keyboard Shortcuts",
            Section::About => "About",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Section::General => icon::SLIDERS_HORIZONTAL,
            Section::Terminal => icon::TERMINAL_WINDOW,
            Section::Editor => icon::CODE,
            Section::Lsp => icon::PLUGS,
            Section::Explorer => icon::FILES,
            Section::Appearance => icon::PALETTE,
            Section::Shortcuts => icon::KEYBOARD,
            Section::About => icon::INFO,
        }
    }
}

/// A message in the window's footer.
struct Status {
    text: String,
    is_error: bool,
    since: Instant,
}

/// Shell profiles are detected off the UI thread (detection may run programs).
#[derive(Default)]
enum Profiles {
    #[default]
    Unloaded,
    Loading(crossbeam_channel::Receiver<Vec<ShellProfile>>),
    Ready(Vec<ShellProfile>),
}

impl Profiles {
    /// The detected profiles, or `None` while detection is still running.
    fn get(&mut self, ctx: &egui::Context) -> Option<&[ShellProfile]> {
        if matches!(self, Profiles::Unloaded) {
            let (tx, rx) = crossbeam_channel::bounded(1);
            let ctx = ctx.clone();
            let spawned = std::thread::Builder::new().name("shell-profiles".into()).spawn(move || {
                let _ = tx.send(crate::shell::available_profiles());
                ctx.request_repaint();
            });
            *self = match spawned {
                Ok(_) => Profiles::Loading(rx),
                Err(e) => {
                    log::warn!("settings: cannot detect shells: {e}");
                    Profiles::Ready(Vec::new())
                }
            };
        }
        if let Profiles::Loading(rx) = self {
            match rx.try_recv() {
                Ok(found) => *self = Profiles::Ready(found),
                Err(crossbeam_channel::TryRecvError::Empty) => {}
                Err(crossbeam_channel::TryRecvError::Disconnected) => *self = Profiles::Ready(Vec::new()),
            }
        }
        match self {
            Profiles::Ready(found) => Some(found),
            _ => None,
        }
    }
}

/// Which theme name is being typed in the theme editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NameEdit {
    Rename,
    SaveAs,
}

/// The settings window. Call [`SettingsWindow::ui`] every frame; set
/// [`SettingsWindow::open`] to show it.
#[derive(Default)]
pub struct SettingsWindow {
    pub open: bool,
    was_open: bool,
    section: Section,
    /// The last click landed in this window, so Esc is meant for it.
    has_pointer_focus: bool,
    /// Settings changed at this time and are not on disk yet.
    settings_dirty: Option<Instant>,
    /// This user theme changed at this time and is not on disk yet.
    theme_dirty: Option<(String, Instant)>,
    status: Option<Status>,
    dialog: Option<PendingDialog>,
    profiles: Profiles,
    syntax_themes: Option<Vec<String>>,
    lsp: lsp::LspEditor,
    name_edit: Option<NameEdit>,
    name_buffer: String,
    focus_name: bool,
    confirm_delete: bool,
    /// Where settings are saved. `None` is the default location; tests point
    /// it elsewhere.
    save_path: Option<std::path::PathBuf>,
}

impl SettingsWindow {
    /// Draw the settings window (if open) and persist pending changes.
    /// Returns what changed this frame.
    pub fn ui(&mut self, ctx: &egui::Context, settings: &mut Settings, themes: &mut ThemeStore) -> SettingsChanged {
        let before = settings.clone();
        if self.open && !self.was_open {
            self.on_open();
        }
        // A dialog may finish after the window was closed; honor it anyway.
        let mut theme_edited = self.finish_dialog(settings, themes);
        if self.open {
            theme_edited |= self.window(ctx, settings, themes);
        }
        let closed = !self.open;
        if closed && self.was_open {
            self.lsp.commit(settings);
            self.name_edit = None;
            self.confirm_delete = false;
        }
        self.was_open = self.open;

        let changed = SettingsChanged::between(&before, settings, theme_edited);
        if *settings != before {
            self.settings_dirty = Some(Instant::now());
        }
        self.persist(ctx, settings, themes, closed);
        changed
    }

    fn on_open(&mut self) {
        self.has_pointer_focus = true;
        self.status = None;
        // Shells and syntax themes may have changed since last time.
        self.profiles = Profiles::Unloaded;
        self.syntax_themes = None;
    }

    fn info(&mut self, text: impl Into<String>) {
        self.status = Some(Status { text: text.into(), is_error: false, since: Instant::now() });
    }

    fn fail(&mut self, text: impl Into<String>) {
        let text = text.into();
        log::error!("settings: {text}");
        self.status = Some(Status { text, is_error: true, since: Instant::now() });
    }

    /// Unwrap the result of a save/load operation, showing the error (prefixed
    /// with `what`) in the footer if it failed.
    fn check<T>(&mut self, what: &str, result: anyhow::Result<T>) -> Option<T> {
        match result {
            Ok(v) => Some(v),
            Err(e) => {
                self.fail(format!("{what}: {e:#}"));
                None
            }
        }
    }

    /// Write changes that are still waiting for their save delay right now.
    /// The window does this itself when it closes; the app should call it
    /// when quitting so that a change made just before is not lost.
    pub fn flush(&mut self, settings: &Settings, themes: &mut ThemeStore) {
        if self.settings_dirty.take().is_some() {
            let saved = match &self.save_path {
                Some(path) => settings.save_to(path),
                None => settings.save(),
            };
            self.check("Could not save settings", saved);
        }
        self.flush_theme(themes);
    }

    /// Write debounced changes once their delay has passed (or at once, `now`).
    fn persist(&mut self, ctx: &egui::Context, settings: &Settings, themes: &mut ThemeStore, now: bool) {
        let pending = [self.settings_dirty, self.theme_dirty.as_ref().map(|(_, since)| *since)];
        let Some(oldest) = pending.into_iter().flatten().min() else { return };
        if now || oldest.elapsed() >= SAVE_DELAY {
            self.flush(settings, themes);
        } else {
            ctx.request_repaint_after(SAVE_DELAY.saturating_sub(oldest.elapsed()));
        }
    }

    /// Write the edited user theme to disk now, if there is one pending.
    fn flush_theme(&mut self, themes: &mut ThemeStore) {
        let Some((name, _)) = self.theme_dirty.take() else { return };
        if let Some(theme) = themes.user.iter().find(|t| t.name == name).cloned() {
            let saved = themes.save_user(theme);
            self.check("Could not save the theme", saved);
        }
    }

    /// Open a native file dialog (one at a time).
    fn ask(&mut self, purpose: Purpose, start_dir: Option<std::path::PathBuf>, ctx: &egui::Context) {
        if self.dialog.is_some() {
            return;
        }
        match PendingDialog::open(purpose, start_dir, ctx) {
            Ok(dialog) => self.dialog = Some(dialog),
            Err(e) => self.fail(format!("Could not open the file dialog: {e}")),
        }
    }

    /// Apply the answer of a finished file dialog. Returns `true` if the
    /// active theme's contents changed.
    fn finish_dialog(&mut self, settings: &mut Settings, themes: &mut ThemeStore) -> bool {
        let Some((purpose, outcome)) = self.dialog.as_ref().and_then(PendingDialog::poll) else { return false };
        self.dialog = None;
        self.apply_dialog(purpose, outcome, settings, themes)
    }

    fn apply_dialog(&mut self, purpose: Purpose, outcome: Outcome, settings: &mut Settings, themes: &mut ThemeStore) -> bool {
        let path = match outcome {
            Outcome::Cancelled => return false,
            Outcome::Rejected(why) => {
                self.fail(why);
                return false;
            }
            Outcome::Picked(path) => path,
        };
        match purpose {
            Purpose::MonoFont => {
                settings.mono_font = Some(path);
                false
            }
            Purpose::BackgroundImage => {
                let mut theme = themes.get(&settings.theme);
                theme.background_image = Some(path);
                self.store_edit(theme, settings, themes);
                true
            }
            Purpose::ImportTheme => {
                self.flush_theme(themes);
                let imported = themes.import(&path);
                if let Some(name) = self.check("Import failed", imported) {
                    self.info(format!("Imported “{name}”"));
                    settings.theme = name;
                }
                false
            }
            Purpose::ExportTheme { name } => {
                self.flush_theme(themes);
                let exported = themes.export(&name, &path);
                if self.check("Export failed", exported).is_some() {
                    self.info(format!("Exported “{name}” to {}", path.display()));
                }
                false
            }
        }
    }

    /// Store an edited version of the active theme. Editing a preset (or a
    /// theme that no longer exists) forks it into a new user theme, which
    /// becomes the active one; user themes are updated in place and written
    /// to disk after a short delay.
    fn store_edit(&mut self, edited: Theme, settings: &mut Settings, themes: &mut ThemeStore) {
        let mut edited = edited.sanitized();
        // Never lose the pending write of another theme.
        if self.theme_dirty.as_ref().is_some_and(|(name, _)| *name != edited.name) {
            self.flush_theme(themes);
        }
        if themes.is_user(&edited.name) {
            if let Some(slot) = themes.user.iter_mut().find(|t| t.name == edited.name) {
                *slot = edited.clone();
            }
            self.theme_dirty = Some((edited.name, Instant::now()));
        } else {
            edited.name = themes.fork_name(&edited.name);
            settings.theme.clone_from(&edited.name);
            let saved = themes.save_user(edited);
            self.check("Could not save the theme", saved);
        }
    }

    /// Draw the window. Returns `true` if the active theme's contents changed.
    fn window(&mut self, ctx: &egui::Context, settings: &mut Settings, themes: &mut ThemeStore) -> bool {
        let t = themes.get(&settings.theme);
        let screen = ctx.content_rect();
        let room = (screen.size() - vec2(32.0, 32.0)).max(vec2(240.0, 160.0));
        let default_size = vec2(760.0, 560.0).min(room);
        let min_size = vec2(460.0, 300.0).min(room);
        // Sampled before drawing: a text field or popup that Esc is about to
        // dismiss must not also close the window. A focused widget in a pane
        // (the background layer) is not ours and does not count.
        let (focused, modal) = ctx.memory(|m| (m.focused(), m.top_modal_layer().is_some()));
        let typing = focused
            .is_some_and(|id| ctx.read_response(id).is_none_or(|r| r.layer_id.order != egui::Order::Background));
        let keyboard_busy = typing || modal || egui::Popup::is_any_open(ctx);

        if self.status.as_ref().is_some_and(|s| !s.is_error && s.since.elapsed() >= STATUS_LIFETIME) {
            self.status = None;
        }

        let mut keep_open = true;
        let mut theme_edited = false;
        let frame = egui::Frame::new().fill(t.panel.0).stroke(Stroke::new(1.0, t.border.0)).corner_radius(8);
        let shown = egui::Window::new("Settings")
            .id(egui::Id::unique("psst-settings-window"))
            .title_bar(false)
            .collapsible(false)
            .resizable(true)
            .default_pos(screen.center() - default_size / 2.0)
            .default_size(default_size)
            .min_size(min_size)
            .frame(frame)
            .show(ctx, |ui| {
                let bare = egui::Frame::new();
                egui::Panel::top("settings-header")
                    .exact_size(40.0)
                    .frame(bare.inner_margin(egui::Margin::symmetric(14, 0)))
                    .show(ui, |ui| {
                        ui.horizontal_centered(|ui| {
                            ui.label(RichText::new("Settings").strong().color(t.text.0));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let close = egui::Button::new(RichText::new(icon::X).size(14.0).color(t.text_dim.0))
                                    .frame_when_inactive(false);
                                if ui.add(close).on_hover_text("Close (Esc)").clicked() {
                                    keep_open = false;
                                }
                            });
                        });
                    });
                if self.status.is_some() {
                    egui::Panel::bottom("settings-status")
                        .frame(bare.inner_margin(egui::Margin::symmetric(14, 6)))
                        .show(ui, |ui| self.status_bar(ui, &t));
                }
                egui::Panel::left("settings-nav")
                    .exact_size(184.0)
                    .resizable(false)
                    .frame(bare.inner_margin(egui::Margin::symmetric(8, 10)))
                    .show(ui, |ui| self.nav(ui, &t, settings));
                egui::CentralPanel::no_frame().frame(bare.fill(t.bg.0)).show(ui, |ui| {
                    crate::theme::scroll(ui, egui::ScrollArea::vertical().id_salt(self.section).auto_shrink([false, false]), |ui| {
                        egui::Frame::new().inner_margin(egui::Margin::symmetric(22, 18)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            theme_edited = self.section_ui(ui, &t, settings, themes);
                        });
                    });
                });
            });

        if let Some(shown) = shown {
            let rect = shown.response.rect;
            let pressed_at = ctx.input(|i| i.pointer.any_pressed().then(|| i.pointer.interact_pos()).flatten());
            if let Some(pos) = pressed_at {
                // Popups (combo boxes, color pickers) may extend past the window.
                self.has_pointer_focus = rect.contains(pos) || egui::Popup::is_any_open(ctx);
            }
        }
        if self.has_pointer_focus && !keyboard_busy && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            keep_open = false;
        }
        if !keep_open {
            self.open = false;
        }
        theme_edited
    }

    fn nav(&mut self, ui: &mut egui::Ui, t: &Theme, settings: &mut Settings) {
        ui.spacing_mut().item_spacing.y = 2.0;
        for section in Section::ALL {
            let selected = self.section == section;
            let color = if selected { t.text.0 } else { t.text_dim.0 };
            let label = RichText::new(format!("{}   {}", section.icon(), section.title())).color(color);
            let fill = if selected { t.surface_active.0 } else { egui::Color32::TRANSPARENT };
            let button = egui::Button::new(label)
                .fill(fill)
                .stroke(Stroke::NONE)
                .frame_when_inactive(selected)
                .min_size(vec2(ui.available_width(), 28.0));
            if ui.add(button).clicked() && !selected {
                // Leaving a section finishes whatever was being typed there.
                self.lsp.commit(settings);
                self.name_edit = None;
                self.confirm_delete = false;
                self.section = section;
            }
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui, t: &Theme) {
        let Some(status) = &self.status else { return };
        let color = if status.is_error { t.error.0 } else { t.text_dim.0 };
        let mut dismiss = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let close = egui::Button::new(RichText::new(icon::X).color(t.text_faint.0)).frame_when_inactive(false);
                dismiss = ui.add(close).on_hover_text("Dismiss").clicked();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(&status.text).small().color(color)).wrap());
                });
            });
        });
        if dismiss {
            self.status = None;
        } else if !status.is_error {
            ui.ctx().request_repaint_after(STATUS_LIFETIME.saturating_sub(status.since.elapsed()));
        }
    }

    /// Draw the selected section. Returns `true` if the active theme's
    /// contents changed.
    fn section_ui(&mut self, ui: &mut egui::Ui, t: &Theme, settings: &mut Settings, themes: &mut ThemeStore) -> bool {
        match self.section {
            Section::General => self.general(ui, t, settings),
            Section::Terminal => self.terminal(ui, t, settings),
            Section::Editor => self.editor(ui, t, settings),
            Section::Lsp => self.lsp.ui(ui, t, settings),
            Section::Explorer => sections::explorer(ui, t, settings),
            Section::Appearance => return self.appearance(ui, t, settings, themes),
            Section::Shortcuts => sections::shortcuts(ui, t),
            Section::About => self.about(ui, t),
        }
        false
    }
}

#[cfg(test)]
mod tests;

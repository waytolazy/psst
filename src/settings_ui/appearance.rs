//! The "Appearance" section: theme picker and theme editor.

use super::dialogs::Purpose;
use super::widgets::{self, color_edit, danger_button, deferred_slider, row, segmented};
use super::{NameEdit, SettingsWindow, ThemeStore};
use crate::settings::Settings;
use crate::theme::{contrast_ratio, Hex, Theme, MAX_BACKGROUND_BLUR};
use egui::{vec2, Key, RichText, Sense, Stroke, StrokeKind};
use egui_phosphor::regular as icon;

const ANSI_NAMES: [&str; 16] = [
    "Black",
    "Red",
    "Green",
    "Yellow",
    "Blue",
    "Magenta",
    "Cyan",
    "White",
    "Bright black",
    "Bright red",
    "Bright green",
    "Bright yellow",
    "Bright blue",
    "Bright magenta",
    "Bright cyan",
    "Bright white",
];

/// The interface colors of a theme, with the labels shown in the editor.
fn interface_colors(theme: &mut Theme) -> [(&'static str, &mut Hex); 14] {
    [
        ("Background", &mut theme.bg),
        ("Panels", &mut theme.panel),
        ("Hover", &mut theme.surface),
        ("Selected", &mut theme.surface_active),
        ("Borders", &mut theme.border),
        ("Text", &mut theme.text),
        ("Secondary text", &mut theme.text_dim),
        ("Faint text", &mut theme.text_faint),
        ("Accent", &mut theme.accent),
        ("Text selection", &mut theme.selection),
        ("Error", &mut theme.error),
        ("Warning", &mut theme.warning),
        ("Success", &mut theme.success),
        ("Info", &mut theme.info),
    ]
}

fn terminal_colors(theme: &mut Theme) -> [(&'static str, &mut Hex); 4] {
    [
        ("Background", &mut theme.term_bg),
        ("Text", &mut theme.term_fg),
        ("Cursor", &mut theme.term_cursor),
        ("Selection", &mut theme.term_selection),
    ]
}

/// Why `name` cannot be given to a theme, if it cannot. `current` is the name
/// the theme already has when renaming (keeping it is allowed).
pub(super) fn name_problem(name: &str, current: Option<&str>, themes: &ThemeStore) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() {
        Some("Enter a name")
    } else if current == Some(name) {
        None
    } else if ThemeStore::is_preset(name) {
        Some("That is the name of a built-in theme")
    } else if themes.is_user(name) {
        Some("You already have a theme with that name")
    } else {
        None
    }
}

const CARD_GAP: f32 = 8.0;
const CARD_MIN_WIDTH: f32 = 148.0;

/// How many theme cards fit in a row `available` points wide, and how wide
/// each one is so that the row is filled exactly.
pub(super) fn card_columns(available: f32) -> (usize, f32) {
    if !available.is_finite() || available <= CARD_MIN_WIDTH {
        return (1, CARD_MIN_WIDTH);
    }
    let columns = ((available + CARD_GAP) / (CARD_MIN_WIDTH + CARD_GAP)).floor().max(1.0);
    let width = ((available - CARD_GAP * (columns - 1.0)) / columns).floor();
    (columns as usize, width)
}

/// A clickable card previewing `theme` in its own colors.
fn theme_card(
    ui: &mut egui::Ui,
    current: &Theme,
    theme: &Theme,
    width: f32,
    selected: bool,
    custom: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 62.0), Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), selected, &theme.name));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    // The outline uses the *current* theme so it reads against the window.
    let outline = if selected {
        Stroke::new(1.5, current.accent.0)
    } else if response.hovered() {
        Stroke::new(1.0, current.text_dim.0)
    } else {
        Stroke::new(1.0, current.border.0)
    };
    painter.rect(rect, 6.0, theme.bg.0, outline, StrokeKind::Inside);

    let pad = 10.0;
    // Leave room for the "custom" marker; long names are cut off with an ellipsis.
    let name_width = rect.width() - 2.0 * pad - if custom { 16.0 } else { 0.0 };
    let mut job = egui::text::LayoutJob::simple_singleline(
        theme.name.clone(),
        egui::FontId::proportional(12.5),
        theme.text.0,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(name_width);
    let name = painter.layout_job(job);
    painter.galley(rect.left_top() + vec2(pad, 9.0), name, theme.text.0);
    if custom {
        painter.text(
            rect.right_top() + vec2(-pad, 10.0),
            egui::Align2::RIGHT_TOP,
            icon::PENCIL_SIMPLE,
            egui::FontId::proportional(11.0),
            theme.text_dim.0,
        );
    }
    // Preview strip: surfaces, text and the six ANSI hues.
    let strip = [
        theme.surface_active.0,
        theme.text_dim.0,
        theme.accent.0,
        theme.ansi[1].0,
        theme.ansi[3].0,
        theme.ansi[2].0,
        theme.ansi[6].0,
        theme.ansi[4].0,
        theme.ansi[5].0,
    ];
    let gap = 3.0;
    let width = (rect.width() - 2.0 * pad - gap * (strip.len() - 1) as f32) / strip.len() as f32;
    for (i, color) in strip.into_iter().enumerate() {
        let left = rect.left() + pad + i as f32 * (width + gap);
        let swatch = egui::Rect::from_min_size(egui::pos2(left, rect.bottom() - pad - 10.0), vec2(width, 10.0));
        painter.rect_filled(swatch, 2.0, color);
    }
    response
}

/// A two-column grid of labelled color editors. Returns `true` on change.
fn color_grid(ui: &mut egui::Ui, t: &Theme, salt: &str, colors: &mut [(&'static str, &mut Hex)]) -> bool {
    let mut changed = false;
    ui.push_id(salt, |ui| {
        egui::Grid::new("colors").num_columns(2).spacing([28.0, 8.0]).min_col_width(230.0).show(ui, |ui| {
            for (i, (label, color)) in colors.iter_mut().enumerate() {
                ui.push_id(i, |ui| {
                    ui.horizontal(|ui| {
                        changed |= color_edit(ui, ui.make_persistent_id("hex"), color);
                        ui.label(RichText::new(*label).color(t.text.0));
                    });
                });
                if i % 2 == 1 {
                    ui.end_row();
                }
            }
        });
    });
    changed
}

impl SettingsWindow {
    /// Draw the section. Returns `true` if the active theme's contents changed.
    pub(super) fn appearance(
        &mut self,
        ui: &mut egui::Ui,
        t: &Theme,
        settings: &mut Settings,
        themes: &mut ThemeStore,
    ) -> bool {
        widgets::heading(ui, t, "Appearance", "");
        self.theme_picker(ui, t, settings, themes);
        widgets::divider(ui, t);

        // `t` is the active theme: edit a copy and store it if it changed.
        let mut edited = t.clone();
        self.theme_actions(ui, t, settings, themes);
        // An action may have switched, renamed or deleted the theme; the
        // editor then picks up the new one on the next frame.
        if settings.theme != t.name && themes.contains(&settings.theme) {
            return false;
        }
        // A fixed id scope: the open color picker must keep its identity no
        // matter what is shown above the editor.
        ui.push_id("theme-editor", |ui| self.theme_editor(ui, t, &mut edited));
        if edited == *t {
            return false;
        }
        self.store_edit(edited, settings, themes);
        true
    }

    fn theme_picker(&mut self, ui: &mut egui::Ui, t: &Theme, settings: &mut Settings, themes: &mut ThemeStore) {
        let mut choose = None;
        let (columns, width) = card_columns(ui.available_width());
        let presets = Theme::presets();
        let all: Vec<(&Theme, bool)> =
            presets.iter().map(|p| (p, false)).chain(themes.user.iter().map(|u| (u, true))).collect();
        ui.spacing_mut().item_spacing.y = CARD_GAP;
        for cards in all.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = CARD_GAP;
                for &(theme, custom) in cards {
                    let selected = theme.name == t.name;
                    if theme_card(ui, t, theme, width, selected, custom).clicked() && !selected {
                        choose = Some(theme.name.clone());
                    }
                }
            });
        }
        if let Some(name) = choose {
            self.flush_theme(themes);
            self.name_edit = None;
            self.confirm_delete = false;
            settings.theme = name;
        }
    }

    /// Name, kind and the save-as / rename / delete / import / export buttons.
    fn theme_actions(&mut self, ui: &mut egui::Ui, t: &Theme, settings: &mut Settings, themes: &mut ThemeStore) {
        let is_user = themes.is_user(&t.name);
        widgets::group(ui, t, "Theme editor");
        ui.horizontal(|ui| {
            ui.label(RichText::new(&t.name).strong().color(t.text.0));
            let kind = if is_user { "Your theme" } else { "Built-in" };
            ui.label(RichText::new(kind).small().color(t.text_faint.0));
        });
        // Always one line, so the editor below does not jump when a preset is
        // forked in the middle of dragging a color.
        if is_user {
            widgets::note(ui, t, "Changes apply immediately and are saved automatically.");
        } else {
            let fork = themes.fork_name(&t.name);
            widgets::note(ui, t, &format!("Built-in themes stay as they are: changing anything below creates “{fork}”."));
        }
        ui.add_space(6.0);

        let busy = self.dialog.is_some();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Save As…").on_hover_text("Copy this theme under a new name").clicked() {
                self.begin_name_edit(NameEdit::SaveAs, themes.unique_name(&format!("{} copy", t.name)));
            }
            if ui.add_enabled(is_user, egui::Button::new("Rename…")).clicked() {
                self.begin_name_edit(NameEdit::Rename, t.name.clone());
            }
            if ui.add_enabled_ui(is_user, |ui| danger_button(ui, t, "Delete…")).inner.clicked() {
                self.name_edit = None;
                self.confirm_delete = true;
            }
            ui.add_space(12.0);
            if ui.add_enabled(!busy, egui::Button::new("Import…")).on_hover_text("Add a theme from a .toml file").clicked() {
                self.ask(Purpose::ImportTheme, None, ui.ctx());
            }
            if ui.add_enabled(!busy, egui::Button::new("Export…")).on_hover_text("Save this theme as a .toml file").clicked() {
                self.ask(Purpose::ExportTheme { name: t.name.clone() }, None, ui.ctx());
            }
        });

        if let Some(kind) = self.name_edit {
            self.name_editor(ui, t, kind, settings, themes);
        }
        if self.confirm_delete {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Delete “{}”? This cannot be undone.", t.name)).color(t.text.0));
                if danger_button(ui, t, "Delete").clicked() {
                    self.delete_theme(&t.name, settings, themes);
                }
                // Esc answers the question; it must not close the window too.
                let escape = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape));
                if ui.button("Cancel").clicked() || escape {
                    self.confirm_delete = false;
                }
            });
        }
        ui.add_space(10.0);
    }

    fn begin_name_edit(&mut self, kind: NameEdit, initial: String) {
        self.name_edit = Some(kind);
        self.name_buffer = initial;
        self.focus_name = true;
        self.confirm_delete = false;
    }

    /// The inline name field for "Save As" and "Rename".
    fn name_editor(&mut self, ui: &mut egui::Ui, t: &Theme, kind: NameEdit, settings: &mut Settings, themes: &mut ThemeStore) {
        let current = (kind == NameEdit::Rename).then_some(t.name.as_str());
        let problem = name_problem(&self.name_buffer, current, themes);
        let mut submit = false;
        let mut cancel = false;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(if kind == NameEdit::Rename { "New name" } else { "Name of the copy" }).color(t.text_dim.0));
            let id = ui.make_persistent_id("theme-name");
            let output = egui::TextEdit::singleline(&mut self.name_buffer).id(id).desired_width(220.0).char_limit(80).show(ui);
            let field = output.response.response;
            if std::mem::take(&mut self.focus_name) {
                // Start with the suggestion selected so typing replaces it.
                field.request_focus();
                let mut state = output.state;
                state.cursor.set_char_range(Some(egui::text::CCursorRange::select_all_str(&self.name_buffer)));
                state.store(ui.ctx(), id);
            }
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let escape = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape));
            let ok = ui.add_enabled(problem.is_none(), egui::Button::new(if kind == NameEdit::Rename { "Rename" } else { "Save" }));
            submit = problem.is_none() && (ok.clicked() || enter);
            cancel = ui.button("Cancel").clicked() || escape;
            if let Some(problem) = problem {
                ui.label(RichText::new(problem).small().color(t.warning.0));
            }
        });
        if submit {
            let name = self.name_buffer.trim().to_string();
            self.name_theme(kind, &t.name, &name, settings, themes);
        } else if cancel {
            self.name_edit = None;
        }
    }

    /// Rename the user theme `current` to `name`, or save a copy of the theme
    /// `current` as `name`, and make the result the active theme.
    pub(super) fn name_theme(
        &mut self,
        kind: NameEdit,
        current: &str,
        name: &str,
        settings: &mut Settings,
        themes: &mut ThemeStore,
    ) {
        self.name_edit = None;
        if let Some(problem) = name_problem(name, (kind == NameEdit::Rename).then_some(current), themes) {
            self.fail(problem);
            return;
        }
        let name = name.trim();
        self.flush_theme(themes);
        let done = match kind {
            NameEdit::Rename => themes.rename_user(current, name).map(|_| ()),
            NameEdit::SaveAs => themes.save_user(Theme { name: name.to_string(), ..themes.get(current) }),
        };
        // Writing can fail while the change still holds in memory: follow the store.
        self.check("Could not save the theme", done);
        if themes.is_user(name) {
            settings.theme = name.to_string();
        }
    }

    /// Delete the user theme `name`; the default theme becomes active.
    pub(super) fn delete_theme(&mut self, name: &str, settings: &mut Settings, themes: &mut ThemeStore) {
        self.confirm_delete = false;
        if self.theme_dirty.as_ref().is_some_and(|(dirty, _)| dirty == name) {
            self.theme_dirty = None;
        }
        let deleted = themes.delete_user(name);
        self.check("Could not delete the theme", deleted);
        if !themes.contains(&settings.theme) {
            settings.theme = Theme::default().name;
        }
    }

    /// Color pickers and background image controls for `theme`.
    fn theme_editor(&mut self, ui: &mut egui::Ui, t: &Theme, theme: &mut Theme) {
        row(ui, t, "Base", "Whether controls are drawn for a dark or a light background.", |ui| {
            segmented(ui, t, &mut theme.dark, &[(true, "Dark"), (false, "Light")]);
        });

        widgets::group(ui, t, "Interface");
        color_grid(ui, t, "interface-colors", &mut interface_colors(theme));
        let contrast = contrast_ratio(theme.text.0, theme.bg.0);
        if contrast < 4.5 {
            ui.add_space(6.0);
            let warning = format!("{}  Text on background has a contrast of {contrast:.1}:1; below 4.5:1 it is hard to read.", icon::WARNING);
            ui.add(egui::Label::new(RichText::new(warning).small().color(t.warning.0)).wrap());
        }
        ui.add_space(8.0);

        widgets::group(ui, t, "Terminal");
        color_grid(ui, t, "terminal-colors", &mut terminal_colors(theme));
        ui.add_space(8.0);

        widgets::group(ui, t, "ANSI colors");
        let mut ansi: Vec<(&'static str, &mut Hex)> = ANSI_NAMES.into_iter().zip(theme.ansi.iter_mut()).collect();
        // Normal colors in the left column, their bright variants on the right.
        let mut paired: Vec<(&'static str, &mut Hex)> = Vec::with_capacity(16);
        let (normal, bright) = ansi.split_at_mut(8);
        for (n, b) in normal.iter_mut().zip(bright.iter_mut()) {
            paired.push((n.0, &mut *n.1));
            paired.push((b.0, &mut *b.1));
        }
        color_grid(ui, t, "ansi-colors", &mut paired);
        ui.add_space(8.0);

        widgets::group(ui, t, "Background image");
        row(ui, t, "Image", "Shown behind the whole window.", |ui| {
            let busy = self.dialog.is_some();
            if ui.add_enabled(theme.background_image.is_some(), egui::Button::new("Clear")).clicked() {
                theme.background_image = None;
            }
            if ui.add_enabled(!busy, egui::Button::new("Choose…")).clicked() {
                let start = theme.background_image.as_deref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
                self.ask(Purpose::BackgroundImage, start, ui.ctx());
            }
            let (name, color) = match &theme.background_image {
                Some(path) => (widgets::file_label(path), t.text.0),
                None => ("None".to_string(), t.text_dim.0),
            };
            let label = ui.add(egui::Label::new(RichText::new(name).color(color)).truncate());
            if let Some(path) = &theme.background_image {
                label.on_hover_text(path.display().to_string());
            }
        });
        ui.add_enabled_ui(theme.background_image.is_some(), |ui| {
            row(ui, t, "Opacity", "How strongly the image shows through.", |ui| {
                let slider = egui::Slider::new(&mut theme.background_opacity, 0.0..=1.0).show_value(false).trailing_fill(true);
                crate::theme::slider(ui, slider);
                ui.label(RichText::new(format!("{:.0}%", theme.background_opacity * 100.0)).color(t.text_dim.0));
            });
            row(ui, t, "Blur", "Softens the image. Applied when you let go.", |ui| {
                let id = ui.make_persistent_id("background-blur");
                deferred_slider(ui, t, id, &mut theme.background_blur, 0.0..=MAX_BACKGROUND_BLUR, 1.0, |v| format!("{v:.0} px"));
            });
        });
    }
}

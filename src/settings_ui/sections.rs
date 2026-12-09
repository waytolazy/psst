//! The plain settings sections: General, Terminal, Editor, Explorer, Keyboard
//! Shortcuts and About.

use super::dialogs::Purpose;
use super::widgets::{self, deferred_slider, row, segmented, switch_row};
use super::{shortcuts, SettingsWindow};
use crate::settings::{config_dir, CursorStyle, Settings};
use crate::theme::Theme;
use egui::RichText;
use egui_phosphor::regular as icon;

/// Width of numeric fields and drop-downs in the control column.
const FIELD_WIDTH: f32 = 150.0;

/// A draggable, typeable number.
fn number<N: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    value: &mut N,
    range: std::ops::RangeInclusive<N>,
    speed: f64,
    decimals: usize,
    suffix: &str,
) {
    ui.add(
        egui::DragValue::new(value)
            .range(range)
            .speed(speed)
            .fixed_decimals(decimals)
            .suffix(suffix)
            .min_size(egui::vec2(72.0, 0.0)),
    );
}

impl SettingsWindow {
    pub(super) fn general(&mut self, ui: &mut egui::Ui, t: &Theme, settings: &mut Settings) {
        widgets::heading(ui, t, "General", "");
        row(ui, t, "Interface scale", "Zoom of the whole interface. Applied when you let go.", |ui| {
            let id = ui.make_persistent_id("ui-scale");
            deferred_slider(ui, t, id, &mut settings.ui_scale, 0.75..=2.0, 0.05, |v| format!("{:.0}%", v * 100.0));
        });
        row(ui, t, "Interface font size", "Size of labels, menus and tabs.", |ui| {
            let id = ui.make_persistent_id("ui-font-size");
            deferred_slider(ui, t, id, &mut settings.ui_font_size, 10.0..=20.0, 0.5, |v| format!("{v:.1} px"));
        });
        switch_row(
            ui,
            t,
            "Restore spaces on launch",
            "Reopen the tabs, splits and working directories of your last session.",
            &mut settings.restore_spaces,
        );
        switch_row(
            ui,
            t,
            "Detect dev servers",
            "Offer a web preview when a terminal prints a local server URL.",
            &mut settings.detect_dev_servers,
        );
        row(
            ui,
            t,
            "Monospace font",
            "A TTF or OTF file used by the terminal and the editor instead of the built-in font.",
            |ui| {
                let busy = self.dialog.is_some();
                if ui.add_enabled(settings.mono_font.is_some(), egui::Button::new("Reset")).clicked() {
                    settings.mono_font = None;
                }
                if ui.add_enabled(!busy, egui::Button::new("Choose…")).clicked() {
                    let start = settings.mono_font.as_deref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
                    self.ask(Purpose::MonoFont, start, ui.ctx());
                }
                let (name, color) = match &settings.mono_font {
                    Some(path) => (widgets::file_label(path), t.text.0),
                    None => ("Built-in".to_string(), t.text_dim.0),
                };
                let label = ui.add(egui::Label::new(RichText::new(name).color(color)).truncate());
                if let Some(path) = &settings.mono_font {
                    label.on_hover_text(path.display().to_string());
                }
            },
        );
    }

    pub(super) fn terminal(&mut self, ui: &mut egui::Ui, t: &Theme, settings: &mut Settings) {
        widgets::heading(ui, t, "Terminal", "");
        let term = &mut settings.terminal;
        row(ui, t, "Font size", "", |ui| number(ui, &mut term.font_size, 6.0..=72.0, 0.1, 1, " px"));
        row(ui, t, "Line height", "Multiple of the font's natural line height.", |ui| {
            number(ui, &mut term.line_height, 0.8..=2.5, 0.005, 2, "×");
        });
        row(ui, t, "Default shell", "The shell new terminals start with.", |ui| {
            let profiles = self.profiles.get(ui.ctx());
            let name_of = |id: &str| {
                profiles
                    .and_then(|ps| ps.iter().find(|p| p.id == id))
                    .map_or_else(|| id.to_string(), |p| p.name.clone())
            };
            let selected = term.shell.as_deref().map_or_else(|| "Auto".to_string(), name_of);
            egui::ComboBox::from_id_salt("default-shell").selected_text(selected).width(FIELD_WIDTH).show_ui(ui, |ui| {
                ui.selectable_value(&mut term.shell, None, "Auto").on_hover_text("Use the system's default shell");
                match profiles {
                    Some(profiles) => {
                        for p in profiles {
                            ui.selectable_value(&mut term.shell, Some(p.id.clone()), &p.name)
                                .on_hover_text(p.program.display().to_string());
                        }
                    }
                    None => {
                        ui.label(RichText::new("Looking for shells…").color(t.text_dim.0));
                    }
                }
            });
        });
        switch_row(
            ui,
            t,
            "Shell integration",
            "Track the working directory and mark command boundaries (OSC 7 and OSC 133).",
            &mut term.shell_integration,
        );
        row(ui, t, "Scrollback", "Lines kept above the visible screen.", |ui| {
            number(ui, &mut term.scrollback_lines, 0..=1_000_000, 100.0, 0, " lines");
        });
        row(ui, t, "Cursor style", "", |ui| {
            let options =
                [(CursorStyle::Block, "Block"), (CursorStyle::Bar, "Bar"), (CursorStyle::Underline, "Underline")];
            segmented(ui, t, &mut term.cursor_style, &options);
        });
        switch_row(ui, t, "Blinking cursor", "", &mut term.cursor_blink);
        switch_row(ui, t, "Copy on select", "Copy text to the clipboard as soon as it is selected.", &mut term.copy_on_select);
        switch_row(
            ui,
            t,
            "Input bar",
            "Compose commands in an editor-like field below the terminal.",
            &mut term.input_bar,
        );
        switch_row(
            ui,
            t,
            "Confirm closing a busy terminal",
            "Ask before closing a terminal that is still running a command.",
            &mut term.confirm_close_running,
        );
        if cfg!(target_os = "macos") {
            switch_row(
                ui,
                t,
                "Option as Meta",
                "Send Option as Meta/Alt to the shell instead of typing special characters.",
                &mut term.option_as_meta,
            );
        }
    }

    pub(super) fn editor(&mut self, ui: &mut egui::Ui, t: &Theme, settings: &mut Settings) {
        widgets::heading(ui, t, "Editor", "");
        let editor = &mut settings.editor;
        row(ui, t, "Font size", "", |ui| number(ui, &mut editor.font_size, 6.0..=72.0, 0.1, 1, " px"));
        row(ui, t, "Tab size", "Width of a tab stop, in spaces.", |ui| {
            number(ui, &mut editor.tab_size, 1..=16, 0.05, 0, "");
        });
        switch_row(ui, t, "Insert spaces", "Pressing Tab inserts spaces instead of a tab character.", &mut editor.insert_spaces);
        switch_row(ui, t, "Word wrap", "Wrap long lines at the edge of the pane.", &mut editor.word_wrap);
        switch_row(ui, t, "Line numbers", "", &mut editor.line_numbers);
        switch_row(ui, t, "Vim mode", "Modal editing with Vim key bindings.", &mut editor.vim_mode);
        switch_row(
            ui,
            t,
            "Format on save",
            "Ask the language server to format the file when saving.",
            &mut editor.format_on_save,
        );
        switch_row(ui, t, "Autosave", "Save changes automatically.", &mut editor.autosave);
        row(ui, t, "Syntax theme", "Colors used for syntax highlighting.", |ui| {
            let names = self.syntax_themes.get_or_insert_with(crate::editor::syntax_theme_names);
            egui::ComboBox::from_id_salt("syntax-theme")
                .selected_text(editor.syntax_theme.as_str())
                .width(FIELD_WIDTH)
                .show_ui(ui, |ui| {
                    for name in names.iter() {
                        ui.selectable_value(&mut editor.syntax_theme, name.clone(), name);
                    }
                });
        });
    }

    pub(super) fn about(&mut self, ui: &mut egui::Ui, t: &Theme) {
        widgets::heading(ui, t, "About", "");
        ui.label(RichText::new(crate::APP_NAME).size(22.0).color(t.text.0));
        ui.add_space(2.0);
        ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).color(t.text_dim.0));
        ui.add_space(8.0);
        widgets::note(ui, t, "A terminal-first dev workspace: terminals, editor, git and web preview in one native window.");
        widgets::divider(ui, t);

        let dir = config_dir();
        row(ui, t, "Configuration folder", "Settings, themes and saved spaces live here.", |ui| {
            if ui.button(format!("{}  Open Config Folder", icon::FOLDER_OPEN)).clicked() {
                let opened = std::fs::create_dir_all(&dir).and_then(|()| open::that_detached(&dir));
                if let Err(e) = opened {
                    self.fail(format!("Could not open {}: {e}", dir.display()));
                }
            }
        });
        ui.add(egui::Label::new(RichText::new(dir.display().to_string()).monospace().color(t.text_dim.0)).wrap());
    }
}

pub(super) fn explorer(ui: &mut egui::Ui, t: &Theme, settings: &mut Settings) {
    widgets::heading(ui, t, "Explorer", "");
    switch_row(
        ui,
        t,
        "Show hidden files",
        "List files and folders whose names start with a dot.",
        &mut settings.explorer.show_hidden,
    );
    switch_row(
        ui,
        t,
        "Respect .gitignore",
        "Hide files that git ignores.",
        &mut settings.explorer.respect_gitignore,
    );
}

pub(super) fn shortcuts(ui: &mut egui::Ui, t: &Theme) {
    widgets::heading(ui, t, "Keyboard Shortcuts", "A reference of the built-in shortcuts.");
    for group in shortcuts::reference(cfg!(target_os = "macos")) {
        widgets::group(ui, t, group.title);
        egui::Grid::new(("shortcuts", group.title))
            .num_columns(2)
            .spacing([28.0, 7.0])
            .min_col_width(220.0)
            .show(ui, |ui| {
                for (action, keys) in &group.rows {
                    ui.label(RichText::new(*action).color(t.text.0));
                    ui.label(RichText::new(keys).monospace().color(t.text_dim.0));
                    ui.end_row();
                }
            });
        ui.add_space(10.0);
    }
}

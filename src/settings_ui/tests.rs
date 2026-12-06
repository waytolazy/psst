//! Tests of the settings window as a whole, driven through headless egui.

use super::appearance::{card_columns, name_problem};
use super::dialogs::{Outcome, Purpose};
use super::*;
use crate::theme::Hex;
use egui::{pos2, Rect};
use std::path::{Path, PathBuf};

/// A window that saves into a temp dir, with a theme store next to it.
struct Fixture {
    dir: tempfile::TempDir,
    window: SettingsWindow,
    settings: Settings,
    themes: ThemeStore,
    ctx: egui::Context,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let window = SettingsWindow { save_path: Some(dir.path().join("settings.toml")), ..Default::default() };
        let themes = ThemeStore::load_from(dir.path().join("themes"));
        Self { dir, window, settings: Settings::default(), themes, ctx: egui::Context::default() }
    }

    fn settings_file(&self) -> PathBuf {
        self.dir.path().join("settings.toml")
    }

    fn theme_files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir.path().join("themes"))
            .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        names.sort();
        names
    }

    /// One frame on a screen of `size` with the given input events.
    fn frame_with(&mut self, size: egui::Vec2, events: Vec<egui::Event>) -> SettingsChanged {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), size)),
            events,
            focused: true,
            ..Default::default()
        };
        let mut changed = SettingsChanged::default();
        let (window, settings, themes) = (&mut self.window, &mut self.settings, &mut self.themes);
        let output = self.ctx.run_ui(input, |ui| changed = window.ui(ui.ctx(), settings, themes));
        output.drop_without_applying_deltas();
        changed
    }

    fn frame(&mut self) -> SettingsChanged {
        self.frame_with(egui::vec2(1280.0, 800.0), Vec::new())
    }

    fn error(&self) -> Option<&str> {
        self.window.status.as_ref().filter(|s| s.is_error).map(|s| s.text.as_str())
    }
}

fn key(key: Key) -> egui::Event {
    egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }
}

fn click(pos: egui::Pos2) -> Vec<Vec<egui::Event>> {
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    vec![vec![egui::Event::PointerMoved(pos)], vec![button(true)], vec![button(false)]]
}

#[test]
fn changed_flags_follow_the_settings() {
    let base = Settings::default();
    assert_eq!(SettingsChanged::between(&base, &base, false), SettingsChanged::default());

    let mut s = base.clone();
    s.terminal.font_size = 20.0;
    let c = SettingsChanged::between(&base, &s, false);
    assert_eq!(c, SettingsChanged { any: true, ..Default::default() });

    for edit in [
        (|s: &mut Settings| s.ui_scale = 1.5) as fn(&mut Settings),
        |s| s.ui_font_size = 15.0,
        |s| s.mono_font = Some(PathBuf::from("x.ttf")),
    ] {
        let mut s = base.clone();
        edit(&mut s);
        assert_eq!(SettingsChanged::between(&base, &s, false), SettingsChanged { any: true, fonts: true, ..Default::default() });
    }

    let mut s = base.clone();
    s.lsp.enabled = true;
    assert_eq!(SettingsChanged::between(&base, &s, false), SettingsChanged { any: true, lsp: true, ..Default::default() });
    let mut s = base.clone();
    s.lsp.servers[0].command = "ra".into();
    assert!(SettingsChanged::between(&base, &s, false).lsp);

    let mut s = base.clone();
    s.theme = "Nord".into();
    assert_eq!(SettingsChanged::between(&base, &s, false), SettingsChanged { any: true, theme: true, ..Default::default() });
    // Editing the colors of the active theme does not touch the settings.
    assert_eq!(SettingsChanged::between(&base, &base, true), SettingsChanged { any: true, theme: true, ..Default::default() });
}

#[test]
fn closed_window_does_nothing() {
    let mut f = Fixture::new();
    for _ in 0..3 {
        assert_eq!(f.frame(), SettingsChanged::default());
    }
    assert!(!f.settings_file().exists());
    assert_eq!(f.settings, Settings::default());
}

#[test]
fn every_section_draws_with_every_preset_at_any_size() {
    let mut f = Fixture::new();
    f.window.open = true;
    let sizes = [egui::vec2(1280.0, 800.0), egui::vec2(480.0, 320.0), egui::vec2(200.0, 120.0), egui::vec2(3000.0, 2000.0)];
    for preset in Theme::presets() {
        f.settings.theme.clone_from(&preset.name);
        for section in Section::ALL {
            f.window.section = section;
            for size in sizes {
                f.frame_with(size, Vec::new());
            }
        }
    }
    // An unknown theme name falls back to the default theme instead of failing.
    f.settings.theme = "No Such Theme".into();
    f.window.section = Section::Appearance;
    assert_eq!(f.frame(), SettingsChanged::default());
    assert!(f.window.open);
    assert_eq!(f.error(), None);
    assert!(f.themes.user.is_empty(), "just looking must not fork a preset");
    assert_eq!(f.settings.theme, "No Such Theme");
}

#[test]
fn drawing_never_changes_settings_or_themes() {
    let mut f = Fixture::new();
    f.window.open = true;
    f.themes.save_user(Theme { name: "Mine".into(), accent: Hex::rgb(200, 100, 50), ..Theme::nord() }).unwrap();
    for theme in ["OLED", "Paper", "Solarized Dark", "Mine"] {
        f.settings.theme = theme.into();
        let before = (f.settings.clone(), f.themes.all());
        for section in Section::ALL {
            f.window.section = section;
            for _ in 0..3 {
                assert_eq!(f.frame(), SettingsChanged::default(), "{theme} {section:?}");
            }
        }
        assert_eq!((f.settings.clone(), f.themes.all()), before, "{theme}");
    }
    assert!(f.window.settings_dirty.is_none() && f.window.theme_dirty.is_none());
    assert!(!f.settings_file().exists());
}

#[test]
fn escape_closes_and_reopening_starts_clean() {
    let mut f = Fixture::new();
    f.window.open = true;
    f.frame();
    f.window.fail("old error");
    f.frame_with(egui::vec2(1280.0, 800.0), vec![key(Key::Escape)]);
    assert!(!f.window.open);
    f.frame();
    f.window.open = true;
    f.frame();
    assert!(f.window.open && f.window.status.is_none());
}

#[test]
fn escape_is_left_alone_after_clicking_outside_the_window() {
    let mut f = Fixture::new();
    f.window.open = true;
    f.frame();
    f.frame();
    // The window is centered; the corner of the screen is outside it.
    for events in click(pos2(5.0, 5.0)) {
        f.frame_with(egui::vec2(1280.0, 800.0), events);
    }
    f.frame_with(egui::vec2(1280.0, 800.0), vec![key(Key::Escape)]);
    assert!(f.window.open, "Esc belongs to whatever was clicked (a terminal, say)");
    // Clicking the window gives it the key back.
    for events in click(pos2(640.0, 400.0)) {
        f.frame_with(egui::vec2(1280.0, 800.0), events);
    }
    f.frame_with(egui::vec2(1280.0, 800.0), vec![key(Key::Escape)]);
    assert!(!f.window.open);
}

#[test]
fn a_focused_pane_does_not_keep_escape_from_the_window() {
    // A terminal typically holds egui's keyboard focus the whole time.
    let mut f = Fixture::new();
    f.window.open = true;
    let mut text = String::new();
    let mut run = |f: &mut Fixture, events: Vec<egui::Event>| {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1280.0, 800.0))),
            events,
            focused: true,
            ..Default::default()
        };
        let (window, settings, themes) = (&mut f.window, &mut f.settings, &mut f.themes);
        let output = f.ctx.run_ui(input, |ui| {
            let pane = ui.add(egui::TextEdit::multiline(&mut text).lock_focus(true));
            pane.request_focus();
            window.ui(ui.ctx(), settings, themes);
        });
        output.drop_without_applying_deltas();
    };
    run(&mut f, Vec::new());
    run(&mut f, Vec::new());
    assert!(f.ctx.memory(|m| m.focused().is_some()), "the pane has focus");
    run(&mut f, vec![key(Key::Escape)]);
    assert!(!f.window.open);
}

#[test]
fn flush_writes_pending_changes_at_once() {
    let mut f = Fixture::new();
    f.themes.save_user(Theme { name: "Mine".into(), ..Theme::oled() }).unwrap();
    f.themes.user[0].bg = Hex::rgb(3, 2, 1);
    f.window.theme_dirty = Some(("Mine".into(), Instant::now()));
    f.settings.ui_scale = 1.25;
    f.window.settings_dirty = Some(Instant::now());

    f.window.flush(&f.settings, &mut f.themes);
    assert_eq!(Settings::load_from(&f.settings_file()).ui_scale, 1.25);
    assert_eq!(ThemeStore::load_from(f.themes.dir()).get("Mine").bg, Hex::rgb(3, 2, 1));

    // Nothing pending: nothing is written.
    std::fs::remove_file(f.settings_file()).unwrap();
    f.window.flush(&f.settings, &mut f.themes);
    assert!(!f.settings_file().exists());
}

#[test]
fn clicking_the_nav_switches_sections() {
    let mut f = Fixture::new();
    f.window.open = true;
    f.frame();
    f.frame();
    assert_eq!(f.window.section, Section::General);
    // The 760x560 window is centered on the 1280x800 screen; the nav column
    // starts below the 40pt header, with 30pt per entry.
    let entry = |index: f32| pos2(260.0 + 90.0, 120.0 + 40.0 + 10.0 + 14.0 + index * 30.0);
    for events in click(entry(5.0)) {
        f.frame_with(egui::vec2(1280.0, 800.0), events);
    }
    assert_eq!(f.window.section, Section::Appearance);
    for events in click(entry(1.0)) {
        f.frame_with(egui::vec2(1280.0, 800.0), events);
    }
    assert_eq!(f.window.section, Section::Terminal);
    assert_eq!(f.settings, Settings::default());
}

#[test]
fn settings_are_saved_after_the_delay() {
    let mut f = Fixture::new();
    f.window.open = true;
    f.settings.terminal.font_size = 17.0;
    // Just changed: not written yet.
    f.window.settings_dirty = Some(Instant::now());
    f.frame();
    assert!(!f.settings_file().exists());
    assert!(f.window.settings_dirty.is_some());
    // The delay has passed.
    f.window.settings_dirty = Some(Instant::now() - SAVE_DELAY);
    f.frame();
    assert!(f.window.settings_dirty.is_none());
    assert_eq!(Settings::load_from(&f.settings_file()), f.settings);
    assert_eq!(f.error(), None);
}

#[test]
fn closing_saves_immediately() {
    let mut f = Fixture::new();
    f.window.open = true;
    f.frame();
    f.settings.editor.vim_mode = true;
    f.window.settings_dirty = Some(Instant::now());
    f.themes.save_user(Theme { name: "Mine".into(), ..Theme::oled() }).unwrap();
    f.themes.user[0].accent = Hex::rgb(9, 8, 7);
    f.window.theme_dirty = Some(("Mine".into(), Instant::now()));
    f.window.open = false;
    f.frame();
    assert!(Settings::load_from(&f.settings_file()).editor.vim_mode);
    assert_eq!(ThemeStore::load_from(f.themes.dir()).get("Mine").accent, Hex::rgb(9, 8, 7));
    assert!(f.window.settings_dirty.is_none() && f.window.theme_dirty.is_none());
}

#[test]
fn save_errors_are_shown() {
    let mut f = Fixture::new();
    // The target's parent is a file, so the settings cannot be written.
    let blocker = f.dir.path().join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    f.window.save_path = Some(blocker.join("settings.toml"));
    f.window.open = true;
    f.frame();
    f.window.settings_dirty = Some(Instant::now() - SAVE_DELAY);
    f.frame();
    assert!(f.error().is_some_and(|e| e.starts_with("Could not save settings")), "{:?}", f.error());
    assert!(f.window.settings_dirty.is_none(), "no retry storm");
    // The error stays visible (and drawing it works) until dismissed.
    f.frame();
    assert!(f.error().is_some());
}

#[test]
fn info_messages_expire_but_errors_stay() {
    let mut f = Fixture::new();
    f.window.open = true;
    f.frame();
    f.window.info("Imported");
    f.frame();
    assert!(f.window.status.is_some());
    f.window.status.as_mut().unwrap().since = Instant::now() - STATUS_LIFETIME;
    f.frame();
    assert!(f.window.status.is_none());

    f.window.fail("Broken");
    f.window.status.as_mut().unwrap().since = Instant::now() - STATUS_LIFETIME * 2;
    f.frame();
    assert_eq!(f.error(), Some("Broken"));
}

#[test]
fn editing_a_preset_forks_it() {
    let mut f = Fixture::new();
    f.settings.theme = "Nord".into();
    let mut edited = Theme::nord();
    edited.accent = Hex::rgb(255, 0, 0);
    f.window.store_edit(edited, &mut f.settings, &mut f.themes);

    assert_eq!(f.settings.theme, "Nord (custom)");
    let fork = f.themes.get("Nord (custom)");
    assert_eq!(fork.accent, Hex::rgb(255, 0, 0));
    assert_eq!(fork.bg, Theme::nord().bg);
    assert_eq!(f.themes.get("Nord"), Theme::nord(), "the preset is untouched");
    assert_eq!(f.theme_files(), ["nord-custom.toml"], "a fork is written at once");
    assert_eq!(f.error(), None);

    // Editing the preset again makes another fork rather than overwriting.
    let mut again = Theme::nord();
    again.bg = Hex::rgb(1, 1, 1);
    f.window.store_edit(again, &mut f.settings, &mut f.themes);
    assert_eq!(f.settings.theme, "Nord (custom) 2");
    assert_eq!(f.themes.user.len(), 2);
}

#[test]
fn editing_a_user_theme_updates_it_in_place_and_saves_later() {
    let mut f = Fixture::new();
    f.themes.save_user(Theme { name: "Mine".into(), ..Theme::oled() }).unwrap();
    f.settings.theme = "Mine".into();
    let mut edited = f.themes.get("Mine");
    edited.text = Hex::rgb(10, 20, 30);
    edited.background_opacity = 9.0;
    f.window.store_edit(edited, &mut f.settings, &mut f.themes);

    assert_eq!(f.settings.theme, "Mine");
    assert_eq!(f.themes.user.len(), 1);
    assert_eq!(f.themes.get("Mine").text, Hex::rgb(10, 20, 30));
    assert_eq!(f.themes.get("Mine").background_opacity, 1.0, "values are sanitized");
    assert!(f.window.theme_dirty.is_some());
    assert_eq!(ThemeStore::load_from(f.themes.dir()).get("Mine").text, Theme::oled().text, "not on disk yet");

    f.window.flush_theme(&mut f.themes);
    assert!(f.window.theme_dirty.is_none());
    assert_eq!(ThemeStore::load_from(f.themes.dir()).get("Mine").text, Hex::rgb(10, 20, 30));
}

#[test]
fn switching_to_another_theme_does_not_drop_a_pending_write() {
    let mut f = Fixture::new();
    f.themes.save_user(Theme { name: "A".into(), ..Theme::oled() }).unwrap();
    f.themes.save_user(Theme { name: "B".into(), ..Theme::oled() }).unwrap();
    let mut a = f.themes.get("A");
    a.accent = Hex::rgb(1, 1, 1);
    f.window.store_edit(a, &mut f.settings, &mut f.themes);
    let mut b = f.themes.get("B");
    b.accent = Hex::rgb(2, 2, 2);
    f.window.store_edit(b, &mut f.settings, &mut f.themes);
    f.window.flush_theme(&mut f.themes);

    let on_disk = ThemeStore::load_from(f.themes.dir());
    assert_eq!(on_disk.get("A").accent, Hex::rgb(1, 1, 1));
    assert_eq!(on_disk.get("B").accent, Hex::rgb(2, 2, 2));
}

#[test]
fn rename_save_as_and_delete() {
    let mut f = Fixture::new();
    f.settings.theme = "Dracula".into();

    // Save As on a preset makes an identical user theme and selects it.
    f.window.name_theme(NameEdit::SaveAs, "Dracula", "  Count  ", &mut f.settings, &mut f.themes);
    assert_eq!(f.settings.theme, "Count");
    assert_eq!(f.themes.get("Count"), Theme { name: "Count".into(), ..Theme::dracula() });
    assert_eq!(f.theme_files(), ["count.toml"]);

    // A pending edit is not lost by the rename.
    let mut edited = f.themes.get("Count");
    edited.accent = Hex::rgb(5, 6, 7);
    f.window.store_edit(edited, &mut f.settings, &mut f.themes);
    f.window.name_theme(NameEdit::Rename, "Count", "Vlad", &mut f.settings, &mut f.themes);
    assert_eq!(f.settings.theme, "Vlad");
    assert_eq!(f.theme_files(), ["vlad.toml"]);
    assert_eq!(ThemeStore::load_from(f.themes.dir()).get("Vlad").accent, Hex::rgb(5, 6, 7));
    assert_eq!(f.error(), None);

    // Invalid names are refused with a message and change nothing.
    for bad in ["", "   ", "Nord"] {
        f.window.status = None;
        f.window.name_theme(NameEdit::Rename, "Vlad", bad, &mut f.settings, &mut f.themes);
        assert!(f.error().is_some(), "{bad:?}");
        assert_eq!(f.settings.theme, "Vlad");
    }
    f.window.status = None;
    f.window.name_theme(NameEdit::SaveAs, "Vlad", "Vlad", &mut f.settings, &mut f.themes);
    assert!(f.error().is_some(), "a copy cannot reuse the name");
    assert_eq!(f.themes.user.len(), 1);
    f.window.status = None;

    // Presets cannot be renamed.
    f.window.name_theme(NameEdit::Rename, "Nord", "Norse", &mut f.settings, &mut f.themes);
    assert!(f.error().is_some());
    assert!(!f.themes.contains("Norse"));
    f.window.status = None;

    // Deleting the active theme falls back to the default.
    f.window.confirm_delete = true;
    f.window.theme_dirty = Some(("Vlad".into(), Instant::now()));
    f.window.delete_theme("Vlad", &mut f.settings, &mut f.themes);
    assert_eq!(f.settings.theme, "OLED");
    assert!(f.themes.user.is_empty() && f.theme_files().is_empty());
    assert!(f.window.theme_dirty.is_none() && !f.window.confirm_delete);
    assert_eq!(f.error(), None);
    // Deleting a preset fails and keeps the selection.
    f.settings.theme = "Nord".into();
    f.window.delete_theme("Nord", &mut f.settings, &mut f.themes);
    assert!(f.error().is_some());
    assert_eq!(f.settings.theme, "Nord");
}

#[test]
fn dialog_outcomes() {
    let mut f = Fixture::new();
    let (s, t) = (&mut f.settings, &mut f.themes);

    // Cancelling and rejected files change nothing.
    assert!(!f.window.apply_dialog(Purpose::MonoFont, Outcome::Cancelled, s, t));
    assert_eq!(*s, Settings::default());
    assert!(f.window.status.is_none());
    assert!(!f.window.apply_dialog(Purpose::MonoFont, Outcome::Rejected("x.ttf is not a usable font".into()), s, t));
    assert_eq!(s.mono_font, None);
    assert_eq!(f.window.status.as_ref().map(|s| (s.text.as_str(), s.is_error)), Some(("x.ttf is not a usable font", true)));
    f.window.status = None;

    assert!(!f.window.apply_dialog(Purpose::MonoFont, Outcome::Picked("/fonts/Mono.ttf".into()), s, t));
    assert_eq!(s.mono_font.as_deref(), Some(Path::new("/fonts/Mono.ttf")));

    // A background image is a theme edit: on a preset it forks.
    s.theme = "Graphite".into();
    assert!(f.window.apply_dialog(Purpose::BackgroundImage, Outcome::Picked("/pics/bg.png".into()), s, t));
    assert_eq!(s.theme, "Graphite (custom)");
    assert_eq!(t.get("Graphite (custom)").background_image.as_deref(), Some(Path::new("/pics/bg.png")));

    // Export, then import what was exported.
    let out = f.dir.path().join("exported.toml");
    assert!(!f.window.apply_dialog(Purpose::ExportTheme { name: "Graphite (custom)".into() }, Outcome::Picked(out.clone()), s, t));
    assert!(out.is_file());
    assert!(f.window.status.as_ref().is_some_and(|s| !s.is_error && s.text.starts_with("Exported")));
    assert!(!f.window.apply_dialog(Purpose::ImportTheme, Outcome::Picked(out.clone()), s, t));
    assert_eq!(s.theme, "Graphite (custom) 2", "imported under a free name and selected");
    assert_eq!(t.get("Graphite (custom) 2").background_image.as_deref(), Some(Path::new("/pics/bg.png")));

    // Importing something that is not a theme reports why and keeps the selection.
    std::fs::write(&out, "nope = 1\n").unwrap();
    assert!(!f.window.apply_dialog(Purpose::ImportTheme, Outcome::Picked(out), s, t));
    assert!(f.window.status.as_ref().is_some_and(|s| s.is_error && s.text.starts_with("Import failed")));
    assert_eq!(s.theme, "Graphite (custom) 2");
    assert_eq!(t.user.len(), 2);
}

#[test]
fn a_finished_dialog_is_applied_even_while_the_window_is_closed() {
    let mut f = Fixture::new();
    f.settings.theme = "Nord".into();
    // What `ui` does once the dialog thread answers.
    let changed = {
        let before = f.settings.clone();
        let edited = f.window.apply_dialog(
            Purpose::BackgroundImage,
            Outcome::Picked("/pics/bg.png".into()),
            &mut f.settings,
            &mut f.themes,
        );
        SettingsChanged::between(&before, &f.settings, edited)
    };
    assert_eq!(changed, SettingsChanged { any: true, theme: true, ..Default::default() });
    assert_eq!(f.settings.theme, "Nord (custom)");
}

#[test]
fn theme_name_validation() {
    let dir = tempfile::tempdir().unwrap();
    let mut themes = ThemeStore::load_from(dir.path());
    themes.save_user(Theme { name: "Mine".into(), ..Theme::oled() }).unwrap();
    assert_eq!(name_problem("Fresh", None, &themes), None);
    assert_eq!(name_problem("  Fresh  ", None, &themes), None);
    assert!(name_problem("", None, &themes).is_some());
    assert!(name_problem("   ", None, &themes).is_some());
    assert!(name_problem("OLED", None, &themes).is_some());
    assert!(name_problem(" Tokyo Night ", None, &themes).is_some());
    assert!(name_problem("Mine", None, &themes).is_some());
    // Renaming a theme to its own name is fine; to another's is not.
    assert_eq!(name_problem("Mine", Some("Mine"), &themes), None);
    assert!(name_problem("Mine", Some("Other"), &themes).is_some());
    assert_eq!(name_problem("mine", Some("Mine"), &themes), None, "names are case-sensitive");
}

#[test]
fn theme_cards_fill_the_row() {
    assert_eq!(card_columns(530.0), (3, 171.0));
    assert_eq!(card_columns(148.0), (1, 148.0));
    assert_eq!(card_columns(0.0), (1, 148.0));
    assert_eq!(card_columns(-10.0), (1, 148.0));
    assert_eq!(card_columns(f32::NAN), (1, 148.0));
    assert_eq!(card_columns(f32::INFINITY), (1, 148.0));
    for available in [149.0, 300.0, 304.0, 460.0, 777.0, 2000.0] {
        let (columns, width) = card_columns(available);
        assert!(columns >= 1 && width >= 148.0, "{available}");
        let used = columns as f32 * width + (columns as f32 - 1.0) * 8.0;
        assert!(used <= available && available - used < columns as f32, "{available}: {columns} x {width}");
    }
}

#[test]
fn escape_cancels_a_delete_confirmation_before_it_closes_the_window() {
    let mut f = Fixture::new();
    f.themes.save_user(Theme { name: "Mine".into(), ..Theme::oled() }).unwrap();
    f.settings.theme = "Mine".into();
    f.window.open = true;
    f.window.section = Section::Appearance;
    f.frame();
    f.window.confirm_delete = true;
    f.frame();
    f.frame_with(egui::vec2(1280.0, 800.0), vec![key(Key::Escape)]);
    assert!(!f.window.confirm_delete);
    assert!(f.window.open, "the first Esc only answers the question");
    assert!(f.themes.is_user("Mine"));
    f.frame_with(egui::vec2(1280.0, 800.0), vec![key(Key::Escape)]);
    assert!(!f.window.open);
}

#[test]
fn lsp_drafts_are_committed_when_the_window_closes() {
    let mut f = Fixture::new();
    f.window.open = true;
    f.window.section = Section::Lsp;
    f.frame();
    f.frame();
    assert_eq!(f.settings, Settings::default(), "showing the list changes nothing");
    f.window.open = false;
    let changed = f.frame();
    assert_eq!(changed, SettingsChanged::default());
    assert_eq!(f.settings, Settings::default());
}

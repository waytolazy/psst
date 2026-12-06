//! User themes on disk: `config_dir()/themes/*.toml`, one theme per file.

use crate::settings::{config_dir, write_atomic};
use crate::theme::Theme;
use anyhow::{bail, ensure, Context as _};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Theme files larger than this are not themes; refuse to read them.
const MAX_THEME_FILE_BYTES: u64 = 1024 * 1024;
/// Longest file stem generated from a theme name, in characters.
const MAX_STEM_CHARS: usize = 64;

/// Bundled presets plus the user's own themes.
///
/// Mutating methods update the in-memory list first and then the file, so
/// when writing fails (read-only config dir, full disk) the change still
/// holds for the session and the error can be shown to the user.
pub struct ThemeStore {
    /// User themes, in display order. Names are unique and never shadow a preset.
    pub user: Vec<Theme>,
    dir: PathBuf,
    /// The file backing each user theme, by theme name.
    files: HashMap<String, PathBuf>,
}

impl Default for ThemeStore {
    /// An empty store that saves to the default themes directory.
    fn default() -> Self {
        Self::empty(themes_dir())
    }
}

/// `config_dir()/themes`.
pub fn themes_dir() -> PathBuf {
    config_dir().join("themes")
}

impl ThemeStore {
    fn empty(dir: PathBuf) -> Self {
        Self { user: Vec::new(), dir, files: HashMap::new() }
    }

    /// Load the user's themes from the default directory.
    pub fn load() -> Self {
        Self::load_from(themes_dir())
    }

    /// Load every valid `*.toml` in `dir` (which need not exist). Invalid
    /// files are skipped with a warning and left untouched.
    pub fn load_from(dir: impl Into<PathBuf>) -> Self {
        let mut store = Self::empty(dir.into());
        let Ok(entries) = std::fs::read_dir(&store.dir) else { return store };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml")) && p.is_file())
            .collect();
        paths.sort();
        for path in paths {
            match read_theme(&path) {
                Ok(mut theme) => {
                    // Two files may claim the same name (or a preset's): keep both apart.
                    theme.name = store.unique_name(&theme.name);
                    store.files.insert(theme.name.clone(), path);
                    store.user.push(theme);
                }
                Err(e) => log::warn!("skipping theme {}: {e:#}", path.display()),
            }
        }
        store.user.sort_by_key(|t| t.name.to_lowercase());
        store
    }

    /// Where user themes are stored.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Presets + user themes.
    pub fn all(&self) -> Vec<Theme> {
        let mut v = Theme::presets();
        v.extend(self.user.iter().cloned());
        v
    }

    /// The theme called `name`, or the default theme when there is none.
    pub fn get(&self, name: &str) -> Theme {
        self.find(name).unwrap_or_default()
    }

    fn find(&self, name: &str) -> Option<Theme> {
        self.user
            .iter()
            .find(|t| t.name == name)
            .cloned()
            .or_else(|| Theme::presets().into_iter().find(|t| t.name == name))
    }

    /// Is `name` one of the bundled presets?
    pub fn is_preset(name: &str) -> bool {
        Theme::presets().iter().any(|t| t.name == name)
    }

    /// Is `name` one of the user's themes?
    pub fn is_user(&self, name: &str) -> bool {
        self.user.iter().any(|t| t.name == name)
    }

    /// Is there any theme (preset or user) called `name`?
    pub fn contains(&self, name: &str) -> bool {
        Self::is_preset(name) || self.is_user(name)
    }

    /// `base` if no theme has that name yet, else `base 2`, `base 3`, …
    /// An empty `base` becomes "Untitled".
    pub fn unique_name(&self, base: &str) -> String {
        let base = match base.trim() {
            "" => "Untitled",
            b => b,
        };
        if !self.contains(base) {
            return base.to_string();
        }
        (2u32..)
            .map(|n| format!("{base} {n}"))
            .find(|candidate| !self.contains(candidate))
            .unwrap_or_else(|| base.to_string())
    }

    /// The name a customized copy of `name` gets: `"<name> (custom)"`, made unique.
    pub fn fork_name(&self, name: &str) -> String {
        self.unique_name(&format!("{name} (custom)"))
    }

    /// Add or replace a user theme and write it to disk.
    pub fn save_user(&mut self, theme: Theme) -> anyhow::Result<()> {
        let theme = theme.sanitized();
        ensure!(!theme.name.is_empty(), "a theme needs a name");
        ensure!(!Self::is_preset(&theme.name), "“{}” is a built-in theme; save it under another name", theme.name);
        match self.user.iter_mut().find(|t| t.name == theme.name) {
            Some(slot) => *slot = theme.clone(),
            None => self.user.push(theme.clone()),
        }
        let path = match self.files.get(&theme.name) {
            Some(p) => p.clone(),
            None => {
                let p = self.free_path(&theme.name);
                self.files.insert(theme.name.clone(), p.clone());
                p
            }
        };
        write_theme(&path, &theme)
    }

    /// Remove a user theme and its file.
    pub fn delete_user(&mut self, name: &str) -> anyhow::Result<()> {
        ensure!(!Self::is_preset(name), "“{name}” is a built-in theme and cannot be deleted");
        ensure!(self.is_user(name), "there is no theme called “{name}”");
        self.user.retain(|t| t.name != name);
        if let Some(path) = self.files.remove(name) {
            remove_file_if_present(&path)?;
        }
        Ok(())
    }

    /// Rename a user theme (and its file). Returns the new name.
    pub fn rename_user(&mut self, from: &str, to: &str) -> anyhow::Result<String> {
        let to = to.trim();
        ensure!(!to.is_empty(), "a theme needs a name");
        ensure!(self.is_user(from), "“{from}” is not one of your themes");
        if to == from {
            return Ok(to.to_string());
        }
        ensure!(!self.contains(to), "there already is a theme called “{to}”");
        let old_path = self.files.remove(from);
        let Some(theme) = self.user.iter_mut().find(|t| t.name == from) else {
            bail!("“{from}” is not one of your themes");
        };
        theme.name = to.to_string();
        let theme = theme.clone();
        // A change of spelling only ("Mine" → "MINE") keeps the file.
        let new_path = match &old_path {
            Some(old) if file_stem_for(to) == file_stem_for(from) => old.clone(),
            _ => self.free_path(to),
        };
        self.files.insert(to.to_string(), new_path.clone());
        write_theme(&new_path, &theme)?;
        if let Some(old) = old_path.filter(|old| *old != new_path) {
            remove_file_if_present(&old)?;
        }
        Ok(theme.name)
    }

    /// Import a theme file as a new user theme. A name that is already taken
    /// gets a numeric suffix. Returns the name it was imported under.
    pub fn import(&mut self, path: &Path) -> anyhow::Result<String> {
        let mut theme = read_theme(path)?;
        theme.name = self.unique_name(&theme.name);
        let name = theme.name.clone();
        self.save_user(theme)?;
        Ok(name)
    }

    /// Write the theme called `name` (preset or user) to `path`.
    pub fn export(&self, name: &str, path: &Path) -> anyhow::Result<()> {
        let theme = self.find(name).with_context(|| format!("there is no theme called “{name}”"))?;
        write_theme(path, &theme)
    }

    /// A path in the themes directory that no other theme uses.
    fn free_path(&self, name: &str) -> PathBuf {
        let stem = file_stem_for(name);
        let taken = |p: &Path| self.files.values().any(|f| f == p) || p.exists();
        let first = self.dir.join(format!("{stem}.toml"));
        if !taken(&first) {
            return first;
        }
        (2u32..)
            .map(|n| self.dir.join(format!("{stem}-{n}.toml")))
            .find(|p| !taken(p))
            .unwrap_or(first)
    }
}

/// Read and validate a theme file. A theme without a name is named after its file.
fn read_theme(path: &Path) -> anyhow::Result<Theme> {
    let meta = std::fs::metadata(path).with_context(|| format!("cannot read {}", path.display()))?;
    ensure!(meta.is_file(), "{} is not a file", path.display());
    ensure!(meta.len() <= MAX_THEME_FILE_BYTES, "{} is too large to be a theme", path.display());
    let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut theme = Theme::from_toml(&text).with_context(|| format!("{} is not a valid theme", path.display()))?;
    if theme.name.is_empty() {
        theme.name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").trim().to_string();
    }
    Ok(theme)
}

fn write_theme(path: &Path, theme: &Theme) -> anyhow::Result<()> {
    let text = theme.to_toml()?;
    write_atomic(path, text.as_bytes()).with_context(|| format!("cannot write {}", path.display()))
}

fn remove_file_if_present(path: &Path) -> anyhow::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("cannot delete {}", path.display())),
    }
}

/// A file stem that is safe on every platform, derived from a theme name:
/// lowercase letters and digits, everything else collapsed to single dashes.
/// Never empty, never a reserved Windows device name.
pub fn file_stem_for(name: &str) -> String {
    let mut stem = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            stem.push(c);
        } else if !stem.is_empty() && !stem.ends_with('-') {
            stem.push('-');
        }
    }
    let mut stem: String = stem.trim_end_matches('-').chars().take(MAX_STEM_CHARS).collect();
    while stem.ends_with('-') {
        stem.pop();
    }
    if stem.is_empty() {
        return "theme".to_string();
    }
    const RESERVED: [&str; 4] = ["con", "prn", "aux", "nul"];
    let is_port = |s: &str| {
        (s.starts_with("com") || s.starts_with("lpt")) && s.len() == 4 && s.ends_with(|c: char| c.is_ascii_digit())
    };
    if RESERVED.contains(&stem.as_str()) || is_port(&stem) {
        stem.insert_str(0, "theme-");
    }
    stem
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Hex;

    fn custom(name: &str) -> Theme {
        Theme { name: name.into(), accent: Hex::rgb(1, 2, 3), ..Theme::oled() }
    }

    fn toml_files(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }

    #[test]
    fn file_stems_are_portable() {
        assert_eq!(file_stem_for("OLED (custom)"), "oled-custom");
        assert_eq!(file_stem_for("  My   Theme!! "), "my-theme");
        assert_eq!(file_stem_for("Rosé Pine"), "rosé-pine");
        assert_eq!(file_stem_for("夜 Night"), "夜-night");
        assert_eq!(file_stem_for("a/b\\c:d*e?f\"g<h>i|j"), "a-b-c-d-e-f-g-h-i-j");
        assert_eq!(file_stem_for("../../etc/passwd"), "etc-passwd");
        assert_eq!(file_stem_for(".hidden."), "hidden");
        assert_eq!(file_stem_for(""), "theme");
        assert_eq!(file_stem_for("///"), "theme");
        assert_eq!(file_stem_for("CON"), "theme-con");
        assert_eq!(file_stem_for("nul"), "theme-nul");
        assert_eq!(file_stem_for("COM1"), "theme-com1");
        assert_eq!(file_stem_for("lpt9"), "theme-lpt9");
        assert_eq!(file_stem_for("command"), "command");
        assert_eq!(file_stem_for("com10"), "com10");
        let long = file_stem_for(&"é".repeat(500));
        assert_eq!(long.chars().count(), MAX_STEM_CHARS);
        let dashed = file_stem_for(&format!("{}-x", "a".repeat(MAX_STEM_CHARS - 1)));
        assert!(!dashed.ends_with('-'));
        for name in ["OLED (custom)", "a/b", "../x", "CON", "tab\there", "new\nline"] {
            let stem = file_stem_for(name);
            assert!(!stem.contains(['/', '\\', ':', '.', ' ', '\t', '\n']), "{stem:?}");
        }
    }

    #[test]
    fn missing_directory_is_an_empty_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = ThemeStore::load_from(dir.path().join("nope"));
        assert!(store.user.is_empty());
        assert_eq!(store.all().len(), Theme::presets().len());
        assert_eq!(store.get("OLED"), Theme::oled());
        assert_eq!(store.get("does not exist"), Theme::default());
        assert_eq!(store.dir(), dir.path().join("nope"));
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let themes = dir.path().join("themes");
        let mut store = ThemeStore::load_from(&themes);
        let mine = Theme {
            background_image: Some(PathBuf::from("/tmp/bg image.png")),
            background_opacity: 0.4,
            background_blur: 6.0,
            dark: false,
            ..custom("Mine")
        };
        store.save_user(mine.clone()).unwrap();
        store.save_user(custom("Zeta")).unwrap();
        store.save_user(custom("alpha")).unwrap();
        assert_eq!(toml_files(&themes), ["alpha.toml", "mine.toml", "zeta.toml"]);
        assert_eq!(store.get("Mine"), mine);
        assert!(store.is_user("Mine") && store.contains("Mine") && !ThemeStore::is_preset("Mine"));

        let back = ThemeStore::load_from(&themes);
        let names: Vec<&str> = back.user.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Mine", "Zeta"], "sorted case-insensitively");
        assert_eq!(back.get("Mine"), mine);
        assert_eq!(back.all().len(), Theme::presets().len() + 3);
        assert_eq!(back.all()[0].name, "OLED", "presets come first");
    }

    #[test]
    fn saving_again_overwrites_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ThemeStore::load_from(dir.path());
        store.save_user(custom("Mine")).unwrap();
        let mut edited = custom("Mine");
        edited.bg = Hex::rgb(9, 9, 9);
        store.save_user(edited.clone()).unwrap();
        assert_eq!(store.user.len(), 1);
        assert_eq!(toml_files(dir.path()), ["mine.toml"]);
        assert_eq!(ThemeStore::load_from(dir.path()).get("Mine"), edited);
    }

    #[test]
    fn names_that_collide_on_disk_get_separate_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ThemeStore::load_from(dir.path());
        store.save_user(custom("My Theme")).unwrap();
        store.save_user(custom("my-theme")).unwrap();
        store.save_user(custom("MY THEME!")).unwrap();
        assert_eq!(toml_files(dir.path()), ["my-theme-2.toml", "my-theme-3.toml", "my-theme.toml"]);
        let back = ThemeStore::load_from(dir.path());
        assert_eq!(back.user.len(), 3);
        for name in ["My Theme", "my-theme", "MY THEME!"] {
            assert!(back.is_user(name), "{name}");
        }
    }

    #[test]
    fn presets_cannot_be_overwritten_or_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ThemeStore::load_from(dir.path());
        assert!(store.save_user(custom("OLED")).is_err());
        assert!(store.save_user(custom("Nord")).is_err());
        assert!(store.save_user(custom("   ")).is_err());
        assert!(store.user.is_empty());
        assert!(toml_files(dir.path()).is_empty());
        assert!(store.delete_user("OLED").is_err());
        assert!(store.delete_user("no such theme").is_err());
        assert!(store.rename_user("OLED", "Mine").is_err());
        assert_eq!(store.get("OLED"), Theme::oled());
    }

    #[test]
    fn delete_removes_theme_and_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ThemeStore::load_from(dir.path());
        store.save_user(custom("A")).unwrap();
        store.save_user(custom("B")).unwrap();
        store.delete_user("A").unwrap();
        assert!(!store.is_user("A") && store.is_user("B"));
        assert_eq!(toml_files(dir.path()), ["b.toml"]);
        assert!(store.delete_user("A").is_err(), "already gone");
        // The file disappearing behind our back is not an error.
        std::fs::remove_file(dir.path().join("b.toml")).unwrap();
        store.delete_user("B").unwrap();
        assert!(store.user.is_empty());
    }

    #[test]
    fn rename_moves_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ThemeStore::load_from(dir.path());
        store.save_user(custom("Old Name")).unwrap();
        store.save_user(custom("Other")).unwrap();
        assert_eq!(store.rename_user("Old Name", "  New Name ").unwrap(), "New Name");
        assert_eq!(toml_files(dir.path()), ["new-name.toml", "other.toml"]);
        assert!(store.is_user("New Name") && !store.is_user("Old Name"));
        assert_eq!(store.get("New Name").accent, Hex::rgb(1, 2, 3));

        assert!(store.rename_user("New Name", "Other").is_err(), "taken by a user theme");
        assert!(store.rename_user("New Name", "Dracula").is_err(), "taken by a preset");
        assert!(store.rename_user("New Name", "  ").is_err());
        assert!(store.rename_user("Missing", "X").is_err());
        assert_eq!(store.rename_user("New Name", "New Name").unwrap(), "New Name");
        // Only the spelling changes: same file.
        assert_eq!(store.rename_user("New Name", "NEW NAME").unwrap(), "NEW NAME");
        assert_eq!(toml_files(dir.path()), ["new-name.toml", "other.toml"]);

        let back = ThemeStore::load_from(dir.path());
        assert!(back.is_user("NEW NAME") && back.is_user("Other"));
        assert_eq!(back.user.len(), 2);
    }

    #[test]
    fn unique_and_fork_names() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ThemeStore::load_from(dir.path());
        assert_eq!(store.unique_name("Fresh"), "Fresh");
        assert_eq!(store.unique_name("  Fresh  "), "Fresh");
        assert_eq!(store.unique_name(""), "Untitled");
        assert_eq!(store.unique_name("Nord"), "Nord 2");
        assert_eq!(store.fork_name("OLED"), "OLED (custom)");
        store.save_user(custom("OLED (custom)")).unwrap();
        assert_eq!(store.fork_name("OLED"), "OLED (custom) 2");
        store.save_user(custom("OLED (custom) 2")).unwrap();
        assert_eq!(store.fork_name("OLED"), "OLED (custom) 3");
        store.save_user(custom("Nord 2")).unwrap();
        assert_eq!(store.unique_name("Nord"), "Nord 3");
    }

    #[test]
    fn import_validates_and_renames_clashes() {
        let dir = tempfile::tempdir().unwrap();
        let themes = dir.path().join("themes");
        let mut store = ThemeStore::load_from(&themes);

        let file = dir.path().join("downloaded.toml");
        std::fs::write(&file, custom("Dracula").to_toml().unwrap()).unwrap();
        assert_eq!(store.import(&file).unwrap(), "Dracula 2", "clashes with a preset");
        assert_eq!(store.import(&file).unwrap(), "Dracula 3", "clashes with the first import");
        assert_eq!(store.get("Dracula 2").accent, Hex::rgb(1, 2, 3));
        assert_eq!(store.get("Dracula"), Theme::dracula(), "the preset is untouched");
        assert_eq!(toml_files(&themes), ["dracula-2.toml", "dracula-3.toml"]);

        // A theme without a name is named after its file. CRLF is fine.
        let nameless = dir.path().join("Sunset Glow.toml");
        std::fs::write(&nameless, "bg = \"#201010\"\r\ntext = \"#ffeedd\"\r\n").unwrap();
        assert_eq!(store.import(&nameless).unwrap(), "Sunset Glow");
        assert_eq!(store.get("Sunset Glow").bg, Hex::rgb(0x20, 0x10, 0x10));

        // Not themes.
        let settings = dir.path().join("settings.toml");
        std::fs::write(&settings, "theme = \"OLED\"\nui_scale = 1.0\n").unwrap();
        assert!(store.import(&settings).is_err());
        let garbage = dir.path().join("garbage.toml");
        std::fs::write(&garbage, [0xff, 0xfe, 0x00, 0x41]).unwrap();
        assert!(store.import(&garbage).is_err(), "not UTF-8");
        let bad_color = dir.path().join("bad.toml");
        std::fs::write(&bad_color, "bg = \"#12\"\ntext = \"#ffffff\"\n").unwrap();
        assert!(store.import(&bad_color).is_err());
        assert!(store.import(&dir.path().join("missing.toml")).is_err());
        assert!(store.import(dir.path()).is_err(), "a directory");
        let huge = dir.path().join("huge.toml");
        std::fs::write(&huge, vec![b'#'; (MAX_THEME_FILE_BYTES + 1) as usize]).unwrap();
        assert!(store.import(&huge).is_err());

        assert_eq!(store.user.len(), 3, "failed imports add nothing");
    }

    #[test]
    fn export_then_import_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ThemeStore::load_from(dir.path().join("themes"));
        store.save_user(custom("Mine")).unwrap();

        let out = dir.path().join("exports").join("mine.toml");
        store.export("Mine", &out).unwrap();
        assert_eq!(Theme::from_toml(&std::fs::read_to_string(&out).unwrap()).unwrap(), custom("Mine"));

        // Presets can be exported too (as a starting point for a new theme).
        let preset = dir.path().join("tokyo.toml");
        store.export("Tokyo Night", &preset).unwrap();
        assert!(store.export("No Such Theme", &preset).is_err());

        let mut other = ThemeStore::load_from(dir.path().join("other"));
        assert_eq!(other.import(&out).unwrap(), "Mine");
        assert_eq!(other.get("Mine"), custom("Mine"));
        assert_eq!(other.import(&preset).unwrap(), "Tokyo Night 2");
        let mut expected = Theme::tokyo_night();
        expected.name = "Tokyo Night 2".into();
        assert_eq!(other.get("Tokyo Night 2"), expected);
    }

    #[test]
    fn load_skips_invalid_files_and_keeps_names_unique() {
        let dir = tempfile::tempdir().unwrap();
        let write = |file: &str, text: &str| std::fs::write(dir.path().join(file), text).unwrap();
        write("good.toml", &custom("Good").to_toml().unwrap());
        write("broken.toml", "this is = = not toml");
        write("not-a-theme.toml", "font_size = 12\n");
        write("notes.txt", "bg = \"#000000\"\ntext = \"#ffffff\"\n");
        write("UPPER.TOML", &custom("Upper").to_toml().unwrap());
        write("dup-a.toml", &custom("Twin").to_toml().unwrap());
        write("dup-b.toml", &custom("Twin").to_toml().unwrap());
        write("shadow.toml", &custom("OLED").to_toml().unwrap());
        write("nameless.toml", "bg = \"#000000\"\ntext = \"#ffffff\"\n");
        std::fs::create_dir(dir.path().join("folder.toml")).unwrap();

        let store = ThemeStore::load_from(dir.path());
        let mut names: Vec<&str> = store.user.iter().map(|t| t.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["Good", "OLED 2", "Twin", "Twin 2", "Upper", "nameless"]);
        assert_eq!(store.get("OLED"), Theme::oled(), "a file cannot shadow a preset");
        // Skipped files are left alone.
        assert!(dir.path().join("broken.toml").exists());

        // Saving a theme that was renamed on load keeps writing to its own file.
        let mut store = store;
        let mut twin2 = store.get("Twin 2");
        twin2.bg = Hex::rgb(7, 7, 7);
        store.save_user(twin2).unwrap();
        let text = std::fs::read_to_string(dir.path().join("dup-b.toml")).unwrap();
        assert!(text.contains("#070707"), "{text}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 10);
    }

    #[cfg(unix)]
    #[test]
    fn write_failure_is_reported_but_kept_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        // The themes "directory" is a file, so nothing can be created in it.
        let blocker = dir.path().join("themes");
        std::fs::write(&blocker, "x").unwrap();
        let mut store = ThemeStore::load_from(&blocker);
        assert!(store.save_user(custom("Mine")).is_err());
        assert!(store.is_user("Mine"), "still usable for this session");
        assert_eq!(store.get("Mine"), custom("Mine"));
    }
}

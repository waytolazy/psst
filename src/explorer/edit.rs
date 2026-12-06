//! State of the inline name editor used for renaming an entry and for
//! creating a new file or folder.

use super::fs_ops::{self, NameError};
use super::jobs::Job;
use super::tree::file_name;
use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// What the inline editor is editing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditKind {
    Rename { path: PathBuf, original: String, is_dir: bool },
    Create { parent: PathBuf, is_dir: bool },
}

/// What should happen when the user is done with the editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Commit {
    /// Close the editor without doing anything.
    Cancel,
    /// The name is not acceptable; keep editing and show why.
    Invalid(NameError),
    /// Close the editor and run this.
    Run(Job),
}

/// The inline name editor shown in a tree row.
#[derive(Clone, Debug)]
pub struct InlineEdit {
    pub kind: EditKind,
    pub text: String,
    /// Validation message for the current text.
    pub error: Option<String>,
    /// Frames the editor has been shown for.
    pub frames: u32,
}

/// Number of leading characters of `name` to pre-select when renaming:
/// everything before the extension for files, the whole name for folders and
/// dotfiles.
pub fn stem_chars(name: &str, is_dir: bool) -> usize {
    let stem = match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => &name[..i],
        _ => name,
    };
    stem.chars().count()
}

impl InlineEdit {
    /// An editor for renaming `path`, starting with its current name.
    pub fn rename(path: &Path, is_dir: bool) -> Self {
        let original = file_name(path).into_owned();
        InlineEdit {
            kind: EditKind::Rename { path: path.to_path_buf(), original: original.clone(), is_dir },
            text: original,
            error: None,
            frames: 0,
        }
    }

    /// An empty editor for a new file or folder in `parent`.
    pub fn create(parent: &Path, is_dir: bool) -> Self {
        InlineEdit {
            kind: EditKind::Create { parent: parent.to_path_buf(), is_dir },
            text: String::new(),
            error: None,
            frames: 0,
        }
    }

    /// The folder the edited entry lives in.
    pub fn dir(&self) -> &Path {
        match &self.kind {
            EditKind::Rename { path, .. } => path.parent().unwrap_or(path),
            EditKind::Create { parent, .. } => parent,
        }
    }

    /// Whether the edited entry is (or will be) a folder.
    pub fn is_dir(&self) -> bool {
        match &self.kind {
            EditKind::Rename { is_dir, .. } | EditKind::Create { is_dir, .. } => *is_dir,
        }
    }

    /// How many leading characters to select when the editor opens.
    pub fn initial_selection(&self) -> usize {
        stem_chars(&self.text, self.is_dir())
    }

    /// The name as it would be used: surrounding whitespace is dropped.
    pub fn name(&self) -> &str {
        self.text.trim()
    }

    /// Check the current text against the naming rules and the other entries
    /// of the folder (`siblings`, which may include the entry itself).
    pub fn validate<'a>(&self, siblings: impl IntoIterator<Item = Cow<'a, str>>, windows: bool, case_insensitive: bool) -> Result<(), NameError> {
        let name = self.name();
        fs_ops::validate_name(name, windows)?;
        let own = match &self.kind {
            EditKind::Rename { original, .. } => Some(original.as_str()),
            EditKind::Create { .. } => None,
        };
        let siblings: Vec<Cow<'a, str>> = siblings.into_iter().collect();
        match fs_ops::find_clash(name, siblings.iter().map(|s| s.as_ref()), own, case_insensitive) {
            Some(clash) => Err(NameError::Exists(clash.to_string())),
            None => Ok(()),
        }
    }

    /// Re-run validation and store the message to display. An empty field is
    /// not flagged while typing; it simply cannot be committed.
    pub fn revalidate<'a>(&mut self, siblings: impl IntoIterator<Item = Cow<'a, str>>) {
        self.error = match self.validate(siblings, fs_ops::windows_rules(), fs_ops::case_insensitive_fs()) {
            Ok(()) | Err(NameError::Empty) => None,
            Err(e) => Some(e.to_string()),
        };
    }

    /// Decide what committing the current text means.
    pub fn commit<'a>(&self, siblings: impl IntoIterator<Item = Cow<'a, str>>, windows: bool, case_insensitive: bool) -> Commit {
        let name = self.name();
        if name.is_empty() {
            return Commit::Cancel;
        }
        if let EditKind::Rename { original, .. } = &self.kind {
            if name == original {
                return Commit::Cancel;
            }
        }
        if let Err(e) = self.validate(siblings, windows, case_insensitive) {
            return Commit::Invalid(e);
        }
        let name = name.to_string();
        Commit::Run(match &self.kind {
            EditKind::Rename { path, .. } => Job::Rename { from: path.clone(), name },
            EditKind::Create { parent, is_dir: true } => Job::CreateDir { parent: parent.clone(), name },
            EditKind::Create { parent, is_dir: false } => Job::CreateFile { parent: parent.clone(), name },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn siblings() -> Vec<Cow<'static, str>> {
        ["main.rs", "README.md", "src"].into_iter().map(Cow::Borrowed).collect()
    }

    fn with_text(mut edit: InlineEdit, text: &str) -> InlineEdit {
        edit.text = text.to_string();
        edit
    }

    #[test]
    fn stem_selection() {
        assert_eq!(stem_chars("main.rs", false), 4);
        assert_eq!(stem_chars("archive.tar.gz", false), 11);
        assert_eq!(stem_chars("Makefile", false), 8);
        assert_eq!(stem_chars(".gitignore", false), 10, "a dotfile has no extension");
        assert_eq!(stem_chars("my.folder", true), 9, "folders are selected whole");
        assert_eq!(stem_chars("日本語.txt", false), 3, "characters, not bytes");
        assert_eq!(stem_chars("", false), 0);

        let edit = InlineEdit::rename(Path::new("/r/notes.txt"), false);
        assert_eq!((edit.text.as_str(), edit.initial_selection()), ("notes.txt", 5));
        assert_eq!(edit.dir(), Path::new("/r"));
        let edit = InlineEdit::create(Path::new("/r/src"), true);
        assert_eq!((edit.text.as_str(), edit.initial_selection()), ("", 0));
        assert_eq!(edit.dir(), Path::new("/r/src"));
    }

    #[test]
    fn create_commits() {
        let file = InlineEdit::create(Path::new("/r"), false);
        assert_eq!(file.commit(siblings(), false, false), Commit::Cancel, "empty name cancels");
        assert_eq!(with_text(file.clone(), "   ").commit(siblings(), false, false), Commit::Cancel);
        assert_eq!(
            with_text(file.clone(), "  new.rs ").commit(siblings(), false, false),
            Commit::Run(Job::CreateFile { parent: "/r".into(), name: "new.rs".into() }),
            "whitespace around the name is dropped"
        );
        assert_eq!(
            with_text(file.clone(), "main.rs").commit(siblings(), false, false),
            Commit::Invalid(NameError::Exists("main.rs".into()))
        );
        assert_eq!(with_text(file.clone(), "a/b").commit(siblings(), false, false), Commit::Invalid(NameError::Separator));
        assert_eq!(
            with_text(file.clone(), "readme.md").commit(siblings(), false, true),
            Commit::Invalid(NameError::Exists("README.md".into())),
            "case-insensitive file systems clash on case"
        );
        assert!(matches!(with_text(file.clone(), "readme.md").commit(siblings(), false, false), Commit::Run(_)));
        assert_eq!(
            with_text(file, "aux.txt").commit(siblings(), true, true),
            Commit::Invalid(NameError::Reserved("aux.txt".into()))
        );

        let dir = with_text(InlineEdit::create(Path::new("/r"), true), "lib");
        assert_eq!(dir.commit(siblings(), false, false), Commit::Run(Job::CreateDir { parent: "/r".into(), name: "lib".into() }));
    }

    #[test]
    fn rename_commits() {
        let edit = InlineEdit::rename(Path::new("/r/main.rs"), false);
        assert_eq!(edit.commit(siblings(), false, false), Commit::Cancel, "unchanged name is a no-op");
        assert_eq!(with_text(edit.clone(), "").commit(siblings(), false, false), Commit::Cancel);
        assert_eq!(
            with_text(edit.clone(), "lib.rs").commit(siblings(), false, false),
            Commit::Run(Job::Rename { from: "/r/main.rs".into(), name: "lib.rs".into() })
        );
        assert_eq!(
            with_text(edit.clone(), "src").commit(siblings(), false, false),
            Commit::Invalid(NameError::Exists("src".into()))
        );
        // Changing only the case of its own name is allowed everywhere.
        assert_eq!(
            with_text(edit, "Main.rs").commit(siblings(), true, true),
            Commit::Run(Job::Rename { from: "/r/main.rs".into(), name: "Main.rs".into() })
        );
    }

    #[test]
    fn live_validation_messages() {
        let mut edit = InlineEdit::create(Path::new("/r"), false);
        edit.revalidate(siblings());
        assert_eq!(edit.error, None, "an empty field is not an error yet");
        edit.text = "src".into();
        edit.revalidate(siblings());
        assert_eq!(edit.error.as_deref(), Some("src already exists in this folder."));
        edit.text = "a\\b".into();
        edit.revalidate(siblings());
        assert!(edit.error.is_some());
        edit.text = "fine.txt".into();
        edit.revalidate(siblings());
        assert_eq!(edit.error, None);
    }
}

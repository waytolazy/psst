//! Confirmation dialogs for destructive file operations.

use super::jobs::Job;
use super::tree::file_name;
use super::{Action, Explorer};
use crate::theme::Theme;
use egui::{Key, Modifiers, RichText, Stroke};
use std::path::{Path, PathBuf};

/// A question that has to be answered before a file operation goes ahead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Dialog {
    /// Move these paths to the trash?
    Trash { paths: Vec<PathBuf> },
    /// The trash did not take these paths (`reason`). Delete them for good?
    DeleteForever { paths: Vec<PathBuf>, reason: String },
    /// `dest` already contains entries named like `sources`. Replace them?
    Replace { sources: Vec<PathBuf>, dest: PathBuf },
}

/// What the OS calls its trash.
fn trash_name() -> &'static str {
    if cfg!(windows) {
        "Recycle Bin"
    } else {
        "Trash"
    }
}

/// `"name"` for one path, `N items` for several.
fn subject(paths: &[PathBuf]) -> String {
    match paths {
        [one] => format!("\u{201c}{}\u{201d}", file_name(one)),
        many => format!("{} items", many.len()),
    }
}

/// The names to list under the question: nothing for a single path (it is
/// named in the question), otherwise the first few and a count of the rest.
fn listing(paths: &[PathBuf]) -> Vec<String> {
    const SHOWN: usize = 6;
    if paths.len() < 2 {
        return Vec::new();
    }
    let mut lines: Vec<String> = paths.iter().take(SHOWN).map(|p| file_name(p).into_owned()).collect();
    if paths.len() > SHOWN {
        lines.push(format!("and {} more", paths.len() - SHOWN));
    }
    lines
}

/// Texts of a dialog.
#[derive(Debug, PartialEq, Eq)]
struct Wording {
    title: String,
    detail: String,
    names: Vec<String>,
    confirm: String,
    /// The action cannot be undone: style the button as dangerous and do
    /// not let Enter trigger it.
    irreversible: bool,
}

impl Dialog {
    fn wording(&self) -> Wording {
        match self {
            Dialog::Trash { paths } => Wording {
                title: format!("Move {} to the {}?", subject(paths), trash_name()),
                detail: format!("You can restore from the {}.", trash_name()),
                names: listing(paths),
                confirm: format!("Move to {}", trash_name()),
                irreversible: false,
            },
            Dialog::DeleteForever { paths, reason } => Wording {
                title: format!("Could not move {} to the {}", subject(paths), trash_name()),
                detail: format!("{reason}\n\nDelete permanently instead? This cannot be undone."),
                names: listing(paths),
                confirm: "Delete Permanently".into(),
                irreversible: true,
            },
            Dialog::Replace { sources, dest } => Wording {
                title: format!(
                    "{} already {} in \u{201c}{}\u{201d}",
                    subject(sources),
                    if sources.len() == 1 { "exists" } else { "exist" },
                    file_name(dest)
                ),
                detail: format!("Replace? What is there now is moved to the {}.", trash_name()),
                names: listing(sources),
                confirm: "Replace".into(),
                irreversible: false,
            },
        }
    }

    /// The operation to run when the user confirms.
    fn confirmed(self) -> Job {
        match self {
            Dialog::Trash { paths } => Job::Trash { paths },
            Dialog::DeleteForever { paths, .. } => Job::Delete { paths },
            Dialog::Replace { sources, dest } => Job::Move { sources, dest, overwrite: true },
        }
    }

    /// Whether the dialog concerns anything at or below `path`.
    fn concerns(&self, path: &Path) -> bool {
        let paths = match self {
            Dialog::Trash { paths } | Dialog::DeleteForever { paths, .. } => paths,
            Dialog::Replace { sources, .. } => sources,
        };
        paths.iter().any(|p| p.starts_with(path))
    }
}

impl Explorer {
    /// Show the pending confirmation, if any, as a modal.
    pub(super) fn dialog_ui(&mut self, ctx: &egui::Context, theme: &Theme, actions: &mut Vec<Action>) {
        let Some(dialog) = &self.dialog else { return };
        // A dialog about another workspace makes no sense any more.
        if !dialog.concerns(&self.root) {
            self.dialog = None;
            return;
        }
        let wording = dialog.wording();
        let frame = egui::Frame::new()
            .fill(theme.panel.0)
            .stroke(Stroke::new(1.0, theme.border.0))
            .corner_radius(8)
            .inner_margin(16);
        let mut answer: Option<bool> = None;
        let modal = egui::Modal::new(egui::Id::unique("benchlab-explorer-dialog")).frame(frame).show(ctx, |ui| {
            ui.set_max_width(380.0);
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.add(egui::Label::new(RichText::new(&wording.title).color(theme.text.0).strong()).wrap());
            for name in &wording.names {
                ui.add(egui::Label::new(RichText::new(name).color(theme.text_dim.0)).truncate());
            }
            ui.add(egui::Label::new(RichText::new(&wording.detail).color(theme.text_dim.0)).wrap());
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
                let color = if wording.irreversible { theme.error.0 } else { theme.text.0 };
                if ui.button(RichText::new(&wording.confirm).color(color)).clicked() {
                    answer = Some(true);
                }
            });
            // Consume the keys so they do not reach whatever is behind.
            let (enter, escape) = ui.input_mut(|i| {
                (i.consume_key(Modifiers::NONE, Key::Enter), i.consume_key(Modifiers::NONE, Key::Escape))
            });
            if escape {
                answer = Some(false);
            } else if enter && !wording.irreversible {
                answer = Some(true);
            }
        });
        if modal.should_close() && answer.is_none() {
            answer = Some(false);
        }
        if let Some(confirmed) = answer {
            if let Some(dialog) = self.dialog.take() {
                if confirmed {
                    actions.push(Action::Run(dialog.confirmed()));
                }
            }
            self.focus_tree = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(|n| Path::new("/r").join(n)).collect()
    }

    #[test]
    fn trash_wording() {
        let one = Dialog::Trash { paths: paths(&["notes.txt"]) }.wording();
        assert!(one.title.starts_with("Move \u{201c}notes.txt\u{201d} to the "));
        assert!(one.names.is_empty(), "a single item is named in the title");
        assert!(!one.irreversible);
        assert!(one.confirm.starts_with("Move to "));

        let many = Dialog::Trash { paths: paths(&["a", "b", "c"]) }.wording();
        assert!(many.title.starts_with("Move 3 items to the "));
        assert_eq!(many.names, ["a", "b", "c"]);

        let names: Vec<String> = (0..10).map(|i| format!("f{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let lots = Dialog::Trash { paths: paths(&refs) }.wording();
        assert_eq!(lots.names.len(), 7);
        assert_eq!(lots.names[6], "and 4 more");
    }

    #[test]
    fn permanent_delete_is_marked_irreversible() {
        let w = Dialog::DeleteForever { paths: paths(&["x"]), reason: "No trash on this volume".into() }.wording();
        assert!(w.irreversible);
        assert!(w.detail.contains("No trash on this volume"));
        assert!(w.detail.contains("cannot be undone"));
        assert_eq!(w.confirm, "Delete Permanently");
    }

    #[test]
    fn replace_wording() {
        let one = Dialog::Replace { sources: paths(&["a.txt"]), dest: "/r/dest".into() }.wording();
        assert_eq!(one.title, "\u{201c}a.txt\u{201d} already exists in \u{201c}dest\u{201d}");
        let two = Dialog::Replace { sources: paths(&["a.txt", "b.txt"]), dest: "/r/dest".into() }.wording();
        assert_eq!(two.title, "2 items already exist in \u{201c}dest\u{201d}");
        assert_eq!(two.names, ["a.txt", "b.txt"]);
    }

    #[test]
    fn confirming_runs_the_matching_job() {
        let p = paths(&["a"]);
        assert_eq!(Dialog::Trash { paths: p.clone() }.confirmed(), Job::Trash { paths: p.clone() });
        assert_eq!(
            Dialog::DeleteForever { paths: p.clone(), reason: String::new() }.confirmed(),
            Job::Delete { paths: p.clone() }
        );
        assert_eq!(
            Dialog::Replace { sources: p.clone(), dest: "/r/d".into() }.confirmed(),
            Job::Move { sources: p, dest: "/r/d".into(), overwrite: true }
        );
    }

    #[test]
    fn dialogs_belong_to_a_root() {
        let d = Dialog::Trash { paths: paths(&["a"]) };
        assert!(d.concerns(Path::new("/r")));
        assert!(!d.concerns(Path::new("/other")));
    }
}

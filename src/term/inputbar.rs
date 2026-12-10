//! Editor-like command input bar shown under the terminal grid: Enter runs the
//! text in the shell, Shift+Enter inserts a newline, Up/Down on the first/last
//! line browse a per-pane history, Esc returns focus to the grid.

use super::input::{consume_exact, paste_bytes};
use crate::theme::Theme;
use egui::text::{CCursor, CCursorRange};
use egui::text_edit::TextEditState;
use egui::{Id, Key, KeyboardShortcut, Modifiers, Stroke};

/// Most history entries kept per pane.
const MAX_HISTORY: usize = 500;
/// Most text rows shown before the bar scrolls.
const MAX_ROWS: usize = 8;

/// Bytes to send for a submitted command. Multi-line text is sent as a
/// bracketed paste when the shell supports it (so it isn't executed line by
/// line), followed by Enter.
pub fn submit_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let mut v = if text.contains('\n') {
        paste_bytes(text, bracketed)
    } else {
        text.as_bytes().to_vec()
    };
    v.push(b'\r');
    v
}

/// Is char index `idx` on the first line of `text`?
pub fn on_first_line(text: &str, idx: usize) -> bool {
    !text.chars().take(idx).any(|c| c == '\n')
}

/// Is char index `idx` on the last line of `text`?
pub fn on_last_line(text: &str, idx: usize) -> bool {
    !text.chars().skip(idx).any(|c| c == '\n')
}

/// Number of text rows the bar needs.
pub fn rows_for(text: &str) -> usize {
    (text.split('\n').count()).clamp(1, MAX_ROWS)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputBarAction {
    None,
    /// Run this command.
    Submit(String),
    /// Give keyboard focus back to the grid.
    FocusGrid,
}

/// Command history with a browsing cursor that preserves the unsent draft.
#[derive(Debug, Default)]
pub struct History {
    entries: Vec<String>,
    /// Index into `entries` while browsing.
    pos: Option<usize>,
    draft: String,
}

impl History {
    pub fn push(&mut self, cmd: &str) {
        self.pos = None;
        self.draft.clear();
        if cmd.trim().is_empty() || self.entries.last().is_some_and(|l| l == cmd) {
            return;
        }
        self.entries.push(cmd.to_string());
        if self.entries.len() > MAX_HISTORY {
            self.entries.remove(0);
        }
    }

    /// Older entry; `current` is the text being edited. `None` = nothing older.
    pub fn prev(&mut self, current: &str) -> Option<String> {
        let next = match self.pos {
            None if self.entries.is_empty() => return None,
            None => {
                self.draft = current.to_string();
                self.entries.len() - 1
            }
            Some(0) => return None,
            Some(p) => p - 1,
        };
        self.pos = Some(next);
        self.entries.get(next).cloned()
    }

    /// Newer entry (or the saved draft past the newest). `None` = not browsing.
    pub fn next(&mut self) -> Option<String> {
        let p = self.pos?;
        if p + 1 < self.entries.len() {
            self.pos = Some(p + 1);
            self.entries.get(p + 1).cloned()
        } else {
            self.pos = None;
            Some(std::mem::take(&mut self.draft))
        }
    }
}

#[derive(Debug, Default)]
pub struct InputBar {
    pub text: String,
    pub history: History,
    /// Focus the field on the next frame.
    pub focus_request: bool,
}

impl InputBar {
    /// Height of the bar for its current content.
    pub fn height(&self, row_height: f32) -> f32 {
        rows_for(&self.text) as f32 * row_height + 12.0
    }

    fn set_text_cursor_end(&mut self, ctx: &egui::Context, id: Id, text: String) {
        self.text = text;
        let mut state = TextEditState::load(ctx, id).unwrap_or_default();
        let end = CCursor::new(self.text.chars().count());
        state.cursor.set_char_range(Some(CCursorRange::one(end)));
        state.store(ctx, id);
    }

    /// Draw the bar into `ui` (sized by the caller). `id` is the text field id.
    pub fn ui(&mut self, ui: &mut egui::Ui, id: Id, theme: &Theme, font: egui::FontId) -> InputBarAction {
        let mut action = InputBarAction::None;
        let rect = ui.max_rect();
        ui.painter().hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, theme.border.0));

        if ui.memory(|m| m.has_focus(id)) {
            let cursor = TextEditState::load(ui.ctx(), id)
                .and_then(|s| s.cursor.char_range())
                .map(|r| r.primary.index.0)
                .unwrap_or(self.text.chars().count());
            let (submit, escape, up, down) = ui.input_mut(|i| {
                (
                    consume_exact(i, Modifiers::NONE, Key::Enter),
                    consume_exact(i, Modifiers::NONE, Key::Escape),
                    on_first_line(&self.text, cursor) && consume_exact(i, Modifiers::NONE, Key::ArrowUp),
                    on_last_line(&self.text, cursor) && consume_exact(i, Modifiers::NONE, Key::ArrowDown),
                )
            });
            if submit {
                let cmd = std::mem::take(&mut self.text);
                self.history.push(&cmd);
                action = InputBarAction::Submit(cmd);
            } else if escape {
                action = InputBarAction::FocusGrid;
            } else if up {
                if let Some(t) = self.history.prev(&self.text) {
                    self.set_text_cursor_end(ui.ctx(), id, t);
                }
            } else if down {
                if let Some(t) = self.history.next() {
                    self.set_text_cursor_end(ui.ctx(), id, t);
                }
            }
        }

        let inner = rect.shrink2(egui::vec2(8.0, 6.0));
        let prompt_w = font.size * 1.4;
        ui.painter().text(
            egui::pos2(inner.left(), inner.top()),
            egui::Align2::LEFT_TOP,
            "❯",
            font.clone(),
            theme.text_faint.0,
        );
        let field_rect = egui::Rect::from_min_max(egui::pos2(inner.left() + prompt_w, inner.top()), inner.max);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field_rect));
        let area = egui::ScrollArea::vertical()
            .id_salt(id.with("scroll"))
            .max_height(field_rect.height())
            .stick_to_bottom(true);
        crate::theme::scroll(&mut child, area, |ui| {
                let edit = egui::TextEdit::multiline(&mut self.text)
                    .id(id)
                    .font(font.clone())
                    .text_color(theme.text.0)
                    .frame(egui::Frame::NONE)
                    .margin(egui::Margin::ZERO)
                    .desired_width(field_rect.width())
                    .desired_rows(1)
                    .lock_focus(true)
                    .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
                    .hint_text(egui::RichText::new("Type a command…").color(theme.text_faint.0));
                let r = ui.add(edit);
                if self.focus_request {
                    r.request_focus();
                    self.focus_request = false;
                }
            });
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submit() {
        assert_eq!(submit_bytes("ls -la", true), b"ls -la\r");
        assert_eq!(submit_bytes("echo a\necho b", true), b"\x1b[200~echo a\recho b\x1b[201~\r");
        assert_eq!(submit_bytes("echo a\necho b", false), b"echo a\recho b\r");
        assert_eq!(submit_bytes("", false), b"\r");
    }

    #[test]
    fn line_positions() {
        let t = "ab\ncd\nef";
        assert!(on_first_line(t, 0));
        assert!(on_first_line(t, 2));
        assert!(!on_first_line(t, 3));
        assert!(on_last_line(t, 6));
        assert!(!on_last_line(t, 5));
        assert!(on_first_line("", 0) && on_last_line("", 0));
        assert!(on_first_line("é\nx", 1));
        assert_eq!(rows_for(""), 1);
        assert_eq!(rows_for("a\nb\n"), 3);
        assert_eq!(rows_for(&"\n".repeat(50)), MAX_ROWS);
    }

    #[test]
    fn history_browsing() {
        let mut h = History::default();
        assert_eq!(h.prev("draft"), None);
        h.push("one");
        h.push("two");
        h.push("two"); // dedupe consecutive
        h.push("   "); // ignore blank
        assert_eq!(h.prev("draft").as_deref(), Some("two"));
        assert_eq!(h.prev("two").as_deref(), Some("one"));
        assert_eq!(h.prev("one"), None);
        assert_eq!(h.next().as_deref(), Some("two"));
        assert_eq!(h.next().as_deref(), Some("draft"));
        assert_eq!(h.next(), None);
        for i in 0..(MAX_HISTORY + 10) {
            h.push(&i.to_string());
        }
        assert_eq!(h.entries.len(), MAX_HISTORY);
        assert_eq!(h.prev("").as_deref(), Some((MAX_HISTORY + 9).to_string().as_str()));
    }
}

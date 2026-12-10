//! Drawing and input handling: header, search box, the virtualized tree,
//! search results, context menu and drag and drop.

use super::edit::{Commit, EditKind};
use super::tree::{file_name, Note, Row, RowKind};
use super::{fs_ops, icons, search, Action, Explorer, MenuTarget, TYPE_AHEAD_RESET};
use crate::app::shortcut_label;
use crate::bus::DragPaths;
use crate::theme::Theme;
use egui::text::{CCursor, CCursorRange, CharIndex, LayoutJob, TextFormat, TextWrapping};
use egui::{
    vec2, Align, Align2, Color32, CursorIcon, DragAndDrop, Event, EventFilter, FontId, Frame, Id, Key, Label, LayerId,
    Layout, Margin, Modifiers, Order, PointerButton, Popup, Pos2, Rect, Response, RichText, ScrollArea, Sense, SetOpenCommand,
    Stroke, StrokeKind, TextEdit, Ui, UiBuilder,
};
use egui_phosphor::regular as icon;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A folder has to be loading for this long before its spinner shows, so
/// fast reads do not flicker.
pub(super) const SPINNER_DELAY: Duration = Duration::from_millis(150);
/// Hovering a collapsed folder this long while dragging expands it.
const DRAG_EXPAND_DELAY: Duration = Duration::from_millis(650);

const ROW_H: f32 = 22.0;
const HEADER_H: f32 = 22.0;
/// Left padding of top-level rows.
const PAD: f32 = 4.0;
/// Horizontal step per nesting level.
const INDENT: f32 = 12.0;
/// Width reserved for the expand caret.
const CARET_W: f32 = 14.0;
/// Width reserved for the file icon.
const ICON_W: f32 = 20.0;
const FONT: f32 = 13.0;
const ICON_SIZE: f32 = 15.0;

fn tree_id() -> Id {
    Id::unique("psst-explorer-tree")
}

fn results_id() -> Id {
    Id::unique("psst-explorer-results")
}

fn search_id() -> Id {
    Id::unique("psst-explorer-search")
}

fn edit_id() -> Id {
    Id::unique("psst-explorer-inline-edit")
}

fn menu_id() -> Id {
    Id::unique("psst-explorer-menu")
}

/// Lock the arrow and Escape keys to a focused widget so egui does not use
/// them to move or drop keyboard focus.
const LOCK_KEYS: EventFilter = EventFilter { tab: false, horizontal_arrows: true, vertical_arrows: true, escape: true };

/// A borderless square button showing one icon glyph.
fn icon_button(ui: &mut Ui, theme: &Theme, glyph: &str, tip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(HEADER_H, HEADER_H), Sense::click());
    if ui.is_rect_visible(rect) && ui.is_visible() {
        if resp.hovered() {
            ui.painter().rect_filled(rect.shrink(1.0), 4.0, theme.surface_active.0);
        }
        let color = if resp.hovered() { theme.text.0 } else { theme.text_dim.0 };
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(14.0), color);
    }
    resp.on_hover_text(tip)
}

/// One line of text cut off with an ellipsis at `max_width`.
fn elided(ui: &Ui, text: &str, size: f32, color: Color32, max_width: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), FontId::proportional(size), color);
    job.wrap = single_row(max_width);
    ui.painter().layout_job(job)
}

fn single_row(max_width: f32) -> TextWrapping {
    TextWrapping { max_width: max_width.max(0.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') }
}

/// Paint a galley vertically centred in `rect`, starting at `x`.
fn paint_text(ui: &Ui, rect: Rect, x: f32, galley: Arc<egui::Galley>) {
    let pos = Pos2::new(x, (rect.center().y - galley.size().y / 2.0).round());
    ui.painter().galley(pos, galley, Color32::PLACEHOLDER);
}

/// Thin vertical guides, one per ancestor level.
fn paint_guides(ui: &Ui, theme: &Theme, rect: Rect, depth: u16) {
    for level in 0..depth {
        let x = (rect.left() + PAD + f32::from(level) * INDENT + CARET_W / 2.0).round() + 0.5;
        ui.painter().vline(x, rect.y_range(), Stroke::new(1.0, theme.text_faint.0.gamma_multiply(0.55)));
    }
}

/// Left edge of a row's content at `depth`.
fn row_x(rect: Rect, depth: u16) -> f32 {
    rect.left() + PAD + f32::from(depth) * INDENT
}

/// Shared per-frame facts for drawing tree rows.
struct RowEnv {
    focused: bool,
    /// A drag-and-drop of paths is in progress.
    dragging: bool,
    /// Folder a drop would currently go to.
    drop_dir: Option<PathBuf>,
    now: Instant,
}

impl Explorer {
    /// Draw the whole explorer and collect what the user asked for.
    pub(super) fn draw(&mut self, ui: &mut Ui, theme: &Theme, actions: &mut Vec<Action>) {
        let panel = ui.max_rect().expand(8.0);
        let hovered = ui.rect_contains_pointer(panel);
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        self.header(ui, theme, hovered, actions);
        self.search_box(ui, theme, actions);
        let drop_dir = if self.search.active() {
            self.tree.set_creating(None);
            self.edit = None;
            self.results_view(ui, theme, actions);
            None
        } else {
            self.tree_view(ui, theme, actions)
        };
        self.drag_feedback(ui, theme, panel, drop_dir, actions);
        // Typed text reaches the search thread on the next frame.
        if self.search.query != self.search.sent {
            ui.ctx().request_repaint();
        }
    }

    /// Where "New File" from the header or a shortcut should go: into the
    /// folder under the cursor, next to the file under the cursor, or into
    /// the root.
    fn create_target(&self) -> PathBuf {
        let target = self.tree.cursor().and_then(|c| self.tree.entry(c)).and_then(|e| {
            if e.is_dir {
                Some(e.path.to_path_buf())
            } else {
                e.path.parent().map(Path::to_path_buf)
            }
        });
        target.unwrap_or_else(|| self.root.clone())
    }

    fn header(&mut self, ui: &mut Ui, theme: &Theme, hovered: bool, actions: &mut Vec<Action>) {
        let name = file_name(&self.root).to_uppercase();
        let size = vec2(ui.available_width(), HEADER_H);
        ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.scope(|ui| {
                // The buttons keep their space so the title does not jump.
                if !hovered {
                    ui.set_invisible();
                }
                if icon_button(ui, theme, icon::FOLDER_OPEN, "Open Folder…").clicked() {
                    actions.push(Action::OpenFolder);
                }
                if icon_button(ui, theme, icon::ARROWS_IN_LINE_VERTICAL, "Collapse All").clicked() {
                    actions.push(Action::CollapseAll);
                }
                if icon_button(ui, theme, icon::ARROW_CLOCKWISE, "Refresh").clicked() {
                    actions.push(Action::Refresh);
                }
                if icon_button(ui, theme, icon::FOLDER_PLUS, "New Folder").clicked() {
                    actions.push(Action::NewFolder(self.create_target()));
                }
                if icon_button(ui, theme, icon::FILE_PLUS, "New File").clicked() {
                    actions.push(Action::NewFile(self.create_target()));
                }
            });
            if self.jobs_running > 0 {
                crate::theme::busy_marker(ui, 11.0, theme.text_dim.0);
                ui.add_space(4.0);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add_space(PAD);
                let title = RichText::new(name).size(11.0).color(theme.text_dim.0);
                ui.add(Label::new(title).truncate().selectable(false)).on_hover_text(self.root.display().to_string());
            });
        });
    }

    fn search_box(&mut self, ui: &mut Ui, theme: &Theme, actions: &mut Vec<Action>) {
        let id = search_id();
        let focused = ui.memory(|m| m.has_focus(id));
        if focused {
            let (up, down, enter, escape) = ui.input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(Modifiers::NONE, Key::Enter),
                    i.consume_key(Modifiers::NONE, Key::Escape),
                )
            });
            let hits = self.search.results.hits.len();
            if down && hits > 0 {
                self.search.selected = (self.search.selected + 1).min(hits - 1);
                self.search.scroll_to_selected = true;
            }
            if up {
                self.search.selected = self.search.selected.saturating_sub(1);
                self.search.scroll_to_selected = true;
            }
            if enter {
                if let Some(hit) = self.search.results.hits.get(self.search.selected) {
                    actions.push(Action::Open(hit.path(&self.root)));
                }
            }
            if escape {
                if self.search.query.is_empty() {
                    ui.memory_mut(|m| m.surrender_focus(id));
                    self.focus_tree = true;
                } else {
                    self.search.query.clear();
                }
            }
        }

        let border = if focused { theme.text_faint.0 } else { theme.border.0 };
        Frame::new()
            .fill(theme.bg.0)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(4)
            .inner_margin(Margin::symmetric(6, 3))
            .show(ui, |ui| {
                // Laid out from the right so the text field takes exactly
                // what is left: content wider than the panel would make the
                // sidebar grow.
                let size = vec2(ui.available_width(), 18.0);
                ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    let mut clear = false;
                    if !self.search.query.is_empty() {
                        let (rect, resp) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::click());
                        let color = if resp.hovered() { theme.text.0 } else { theme.text_faint.0 };
                        ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon::X, FontId::proportional(11.0), color);
                        clear = resp.on_hover_text("Clear").clicked();
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.label(RichText::new(icon::MAGNIFYING_GLASS).size(13.0).color(theme.text_faint.0));
                        let resp = ui.add(
                            TextEdit::singleline(&mut self.search.query)
                                .id(id)
                                .hint_text(RichText::new("Search files").color(theme.text_faint.0))
                                .frame(Frame::NONE)
                                .margin(Margin::ZERO)
                                .text_color(theme.text.0)
                                .desired_width(ui.available_width())
                                .event_filter(LOCK_KEYS),
                        );
                        if std::mem::take(&mut self.focus_search) || clear {
                            resp.request_focus();
                        }
                    });
                    if clear {
                        self.search.query.clear();
                    }
                });
            });
    }

    // ------------------------------------------------------------ tree

    /// Draw the tree. Returns the folder a drag in progress would drop into.
    fn tree_view(&mut self, ui: &mut Ui, theme: &Theme, actions: &mut Vec<Action>) -> Option<PathBuf> {
        let id = tree_id();
        let ctx = ui.ctx().clone();
        let area = ui.available_rect_before_wrap();
        let focused = ui.memory(|m| m.has_focus(id));
        let modal_open = ui.memory(|m| m.top_modal_layer().is_some());
        let menu_open = Popup::is_id_open(&ctx, menu_id());
        if focused && self.edit.is_none() && self.dialog.is_none() && !modal_open && !menu_open {
            let page = ((area.height() / ROW_H) as isize - 1).max(1);
            self.tree_keys(ui, page, actions);
        }
        self.tree.refresh();

        let payload = DragAndDrop::payload::<DragPaths>(&ctx);
        let pointer = ui.input(|i| i.pointer.latest_pos()).filter(|p| area.contains(*p));
        let mut open_menu = false;
        let mut drop_dir: Option<PathBuf> = None;

        let mut scroll = ScrollArea::vertical().id_salt("explorer-tree").auto_shrink([false, false]);
        if std::mem::take(&mut self.reset_scroll) {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        let output = crate::theme::scroll_viewport(ui, scroll, |ui, viewport| {
            let rows = self.tree.rows().len();
            let width = ui.available_width();
            let height = (rows as f32 * ROW_H).max(viewport.height());
            let (content, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            let background = ui.interact(content, id, Sense::click());
            let row_rect = |index: usize| {
                Rect::from_min_size(content.min + vec2(0.0, index as f32 * ROW_H), vec2(width, ROW_H))
            };

            if let (Some(payload), Some(pos)) = (&payload, pointer) {
                drop_dir = self.drop_target(((pos.y - content.top()) / ROW_H).floor(), &payload.0);
                // Keep scrolling while the pointer sits near an edge.
                let edge = ROW_H;
                if pos.y < area.top() + edge {
                    ui.scroll_with_delta(vec2(0.0, 6.0));
                } else if pos.y > area.bottom() - edge {
                    ui.scroll_with_delta(vec2(0.0, -6.0));
                }
            }
            let env = RowEnv { focused, dragging: payload.is_some(), drop_dir: drop_dir.clone(), now: Instant::now() };

            let first = (viewport.min.y / ROW_H).floor().max(0.0) as usize;
            let last = ((viewport.max.y / ROW_H).ceil().max(0.0) as usize).min(rows);
            let mut editor_drawn = false;
            for index in first..last {
                // Input handled by an earlier row may have rebuilt the list.
                let Some(row) = self.tree.rows().get(index).cloned() else { break };
                let (menu, editor) = self.draw_row(ui, theme, &row, row_rect(index), &env, actions);
                open_menu |= menu;
                editor_drawn |= editor;
            }

            // Bring a freshly opened inline editor on screen. One whose row
            // was scrolled away or vanished cannot keep the keyboard focus,
            // so it is closed without applying anything.
            if let Some(edit) = &self.edit {
                let index = match &edit.kind {
                    EditKind::Rename { path, .. } => self.tree.index_of(path),
                    EditKind::Create { .. } => self.tree.create_row_index(),
                };
                match index {
                    Some(index) if edit.frames < 2 => ui.scroll_to_rect(row_rect(index), None),
                    Some(_) if editor_drawn => {}
                    _ => self.close_edit(true),
                }
            }
            if std::mem::take(&mut self.scroll_to_cursor) {
                if let Some(index) = self.tree.cursor().and_then(|c| self.tree.index_of(c)) {
                    ui.scroll_to_rect(row_rect(index), None);
                }
            }
            background
        });
        let background = output.inner;

        if background.clicked() {
            self.tree.clear_selection();
        }
        if background.secondary_clicked() {
            self.menu = MenuTarget::Root;
            open_menu = true;
        }
        if open_menu || background.clicked() {
            self.focus_tree = true;
        }
        self.context_menu(&background, open_menu, theme, actions);

        // Keyboard focus: taken on click, given up on a press elsewhere.
        if std::mem::take(&mut self.focus_tree) && self.edit.is_none() {
            ui.memory_mut(|m| m.request_focus(id));
        } else if focused {
            let pressed_outside = ui.input(|i| {
                i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !area.contains(p))
            });
            if pressed_outside && !menu_open {
                ui.memory_mut(|m| m.surrender_focus(id));
            }
        }
        if focused {
            ui.memory_mut(|m| m.set_focus_lock_filter(id, LOCK_KEYS));
        }

        // A drop on empty space or a top-level file goes into the root.
        if drop_dir.as_deref() == Some(self.root.as_path()) {
            ui.painter().rect_stroke(area.shrink(0.5), 3.0, Stroke::new(1.0, theme.text_dim.0), StrokeKind::Inside);
        }
        self.drag_hover_expand(&ctx, drop_dir.as_deref());
        drop_dir
    }

    /// The folder a drop at row `index` (may be past the last row) would go
    /// into, if any of `sources` can be moved there.
    pub(super) fn drop_target(&self, index: f32, sources: &[PathBuf]) -> Option<PathBuf> {
        let row = if index >= 0.0 { self.tree.rows().get(index as usize) } else { None };
        let dir: PathBuf = match row.map(|r| &r.kind) {
            Some(RowKind::Entry(e)) if e.is_dir => e.path.to_path_buf(),
            Some(RowKind::Entry(e)) => e.path.parent()?.to_path_buf(),
            Some(RowKind::Note { dir, .. }) => dir.to_path_buf(),
            Some(RowKind::Create { parent, .. }) => parent.to_path_buf(),
            None => self.root.clone(),
        };
        // Moving something to where it already is, or a folder into itself,
        // is not a drop target. (The move itself re-checks on disk.)
        let movable = |src: &PathBuf| src.parent() != Some(dir.as_path()) && !dir.starts_with(src);
        sources.iter().any(movable).then_some(dir)
    }

    /// Expand a collapsed folder that a drag has been hovering for a while.
    fn drag_hover_expand(&mut self, ctx: &egui::Context, drop_dir: Option<&Path>) {
        let candidate = drop_dir.filter(|d| *d != self.root && !self.tree.is_expanded(d));
        match (candidate, &self.drag_hover) {
            (Some(dir), Some((hovered, since))) if hovered == dir => {
                if since.elapsed() >= DRAG_EXPAND_DELAY {
                    self.tree.expand(dir);
                    self.drag_hover = None;
                }
                ctx.request_repaint();
            }
            (Some(dir), _) => {
                self.drag_hover = Some((dir.to_path_buf(), Instant::now()));
                ctx.request_repaint_after(DRAG_EXPAND_DELAY);
            }
            (None, _) => self.drag_hover = None,
        }
    }

    /// Draw one row. Returns whether a context menu was requested on it and
    /// whether the inline editor was drawn in it.
    fn draw_row(
        &mut self,
        ui: &mut Ui,
        theme: &Theme,
        row: &Row,
        rect: Rect,
        env: &RowEnv,
        actions: &mut Vec<Action>,
    ) -> (bool, bool) {
        let x = row_x(rect, row.depth);
        let text_x = x + CARET_W + ICON_W;
        let icon_pos = Pos2::new(x + CARET_W + ICON_W / 2.0 - 2.0, rect.center().y);
        let icon_font = FontId::proportional(ICON_SIZE);
        match &row.kind {
            RowKind::Note { note, .. } => {
                paint_guides(ui, theme, rect, row.depth);
                let text = match note {
                    Note::Loading => "Loading…",
                    Note::Empty => "Empty folder",
                    Note::Error(msg) => msg,
                };
                let mut x = x + CARET_W;
                if matches!(note, Note::Error(_)) {
                    let pos = Pos2::new(x + 7.0, rect.center().y);
                    ui.painter().text(pos, Align2::CENTER_CENTER, icon::WARNING, FontId::proportional(13.0), theme.text_faint.0);
                    x += 19.0;
                }
                let galley = elided(ui, text, FONT - 1.0, theme.text_faint.0, rect.right() - x - PAD);
                paint_text(ui, rect, x, galley);
                (false, false)
            }
            RowKind::Create { is_dir, .. } => {
                paint_guides(ui, theme, rect, row.depth);
                let typed = self.edit.as_ref().map(|e| e.text.as_str()).unwrap_or_default();
                let glyph = if *is_dir { icons::folder_icon(false) } else { icons::file_icon(typed.trim()) };
                ui.painter().text(icon_pos, Align2::CENTER_CENTER, glyph, icon_font, theme.text_dim.0);
                let field = Rect::from_min_max(Pos2::new(text_x - 5.0, rect.top()), Pos2::new(rect.right() - PAD, rect.bottom()));
                self.edit_field(ui, theme, field, actions);
                (false, true)
            }
            RowKind::Entry(entry) => {
                let path: &Path = &entry.path;
                let renaming = matches!(&self.edit, Some(e) if matches!(&e.kind, EditKind::Rename { path: p, .. } if p == path));
                let expanded = entry.is_dir && self.tree.is_expanded(path);
                let selected = self.tree.is_selected(path);
                let is_cursor = self.tree.cursor() == Some(path);
                let drop_here = env.drop_dir.as_deref() == Some(path);

                let resp = ui.interact(rect, tree_id().with(("row", path)), Sense::CLICK | Sense::DRAG);
                let mut open_menu = false;
                if !renaming {
                    open_menu = self.row_input(ui, &resp, entry.is_dir, path, actions);
                }

                // Background.
                let hovered = resp.hovered() && !env.dragging;
                let fill = if selected && env.focused {
                    Some(theme.selection.0)
                } else if selected || drop_here {
                    Some(theme.surface_active.0)
                } else if hovered {
                    Some(theme.surface.0)
                } else {
                    None
                };
                if let Some(fill) = fill {
                    ui.painter().rect_filled(rect, 3.0, fill);
                }
                if drop_here {
                    ui.painter().rect_stroke(rect.shrink(0.5), 3.0, Stroke::new(1.0, theme.text_dim.0), StrokeKind::Inside);
                } else if is_cursor && env.focused && !selected {
                    ui.painter().rect_stroke(rect.shrink(0.5), 3.0, Stroke::new(1.0, theme.text_faint.0), StrokeKind::Inside);
                }
                paint_guides(ui, theme, rect, row.depth);

                // Caret, or a spinner while the folder is being read.
                let dim = if entry.ignored { theme.text_faint.0 } else { theme.text_dim.0 };
                if entry.is_dir {
                    let caret_center = Pos2::new(x + CARET_W / 2.0, rect.center().y);
                    let loading = expanded
                        && self.in_flight.get(path).is_some_and(|since| env.now.duration_since(*since) >= SPINNER_DELAY);
                    if loading {
                        let spinner = Rect::from_center_size(caret_center, vec2(10.0, 10.0));
                        egui::Spinner::new().color(theme.text_dim.0).paint_at(ui, spinner);
                    } else {
                        let glyph = if expanded { icon::CARET_DOWN } else { icon::CARET_RIGHT };
                        ui.painter().text(caret_center, Align2::CENTER_CENTER, glyph, FontId::proportional(10.0), theme.text_faint.0);
                    }
                }
                let name = entry.name();
                let glyph = if entry.is_dir { icons::folder_icon(expanded) } else { icons::file_icon(&name) };
                ui.painter().text(icon_pos, Align2::CENTER_CENTER, glyph, icon_font, dim);

                if renaming {
                    let field = Rect::from_min_max(Pos2::new(text_x - 5.0, rect.top()), Pos2::new(rect.right() - PAD, rect.bottom()));
                    self.edit_field(ui, theme, field, actions);
                    return (false, true);
                }

                let link_w = if entry.is_symlink { 16.0 } else { 0.0 };
                let color = if entry.ignored { theme.text_faint.0 } else { theme.text.0 };
                let galley = elided(ui, &name, FONT, color, rect.right() - text_x - PAD - link_w);
                let name_end = text_x + galley.size().x;
                let cut_off = galley.elided;
                paint_text(ui, rect, text_x, galley);
                if entry.is_symlink {
                    let pos = Pos2::new(name_end + 9.0, rect.center().y);
                    ui.painter().text(pos, Align2::CENTER_CENTER, icon::ARROW_BEND_UP_RIGHT, FontId::proportional(11.0), theme.text_faint.0);
                }
                if cut_off && !env.dragging {
                    resp.on_hover_text(name);
                }
                (open_menu, false)
            }
        }
    }

    /// Clicks and drag start on an entry row. Returns whether the context
    /// menu was requested.
    fn row_input(&mut self, ui: &Ui, resp: &Response, is_dir: bool, path: &Path, actions: &mut Vec<Action>) -> bool {
        let mods = ui.input(|i| i.modifiers);
        // Ctrl+click is the secondary click of one-button mice on macOS.
        let ctrl_click = cfg!(target_os = "macos") && resp.clicked() && mods.ctrl;
        if resp.clicked() && !ctrl_click {
            self.focus_tree = true;
            if mods.shift {
                self.tree.select_range_to(path);
            } else if mods.command {
                self.tree.toggle_selected(path);
            } else {
                self.tree.select_only(path);
                if is_dir {
                    actions.push(Action::ToggleDir(path.to_path_buf()));
                } else if resp.double_clicked() {
                    actions.push(Action::Open(path.to_path_buf()));
                }
            }
        }
        if resp.drag_started_by(PointerButton::Primary) {
            // Dragging a selected row drags the whole selection.
            let paths = if self.tree.is_selected(path) {
                fs_ops::top_level(self.tree.selected_paths())
            } else {
                vec![path.to_path_buf()]
            };
            DragAndDrop::set_payload(ui.ctx(), DragPaths(paths));
        }
        if resp.secondary_clicked() || ctrl_click {
            if !self.tree.is_selected(path) {
                self.tree.select_only(path);
            }
            if let Some(entry) = self.tree.entry(path) {
                self.menu = MenuTarget::Entry(entry.clone());
                return true;
            }
        }
        false
    }

    /// Keyboard handling while the tree has focus. Keys that are acted on
    /// are consumed so they do not also reach a terminal or editor pane.
    fn tree_keys(&mut self, ui: &Ui, page: isize, actions: &mut Vec<Action>) {
        #[derive(Default)]
        struct Keys {
            /// (rows to move, extend the selection)
            step: Option<(isize, bool)>,
            /// (to the first row?, extend the selection)
            edge: Option<(bool, bool)>,
            left: bool,
            right: bool,
            enter: bool,
            rename: bool,
            delete: bool,
            escape: bool,
            select_all: bool,
            copy: bool,
            typed: String,
        }
        let keys = ui.input_mut(|i| {
            let mut k = Keys::default();
            // `consume_key` ignores extra Shift, so test the Shift variants
            // first.
            let none = Modifiers::NONE;
            let shift = Modifiers::SHIFT;
            for (key, delta) in [(Key::ArrowDown, 1), (Key::ArrowUp, -1), (Key::PageDown, page), (Key::PageUp, -page)] {
                if i.consume_key(shift, key) {
                    k.step = Some((delta, true));
                } else if i.consume_key(none, key) {
                    k.step = Some((delta, false));
                }
            }
            for (key, first) in [(Key::Home, true), (Key::End, false)] {
                if i.consume_key(shift, key) {
                    k.edge = Some((first, true));
                } else if i.consume_key(none, key) {
                    k.edge = Some((first, false));
                }
            }
            k.left = i.consume_key(none, Key::ArrowLeft);
            k.right = i.consume_key(none, Key::ArrowRight);
            k.enter = i.consume_key(none, Key::Enter);
            k.rename = i.consume_key(none, Key::F2);
            k.delete = i.consume_key(none, Key::Delete)
                || (cfg!(target_os = "macos") && i.consume_key(Modifiers::COMMAND, Key::Backspace));
            k.escape = i.consume_key(none, Key::Escape);
            k.select_all = i.consume_key(Modifiers::COMMAND, Key::A);
            // The platform layer turns Cmd/Ctrl+C into a copy event.
            let typing_allowed = !(i.modifiers.command || i.modifiers.ctrl || i.modifiers.alt);
            i.events.retain(|event| match event {
                Event::Copy => {
                    k.copy = true;
                    false
                }
                Event::Text(text) => {
                    if typing_allowed {
                        k.typed.push_str(text);
                    }
                    false
                }
                _ => true,
            });
            k
        });

        let mut moved = false;
        if let Some((delta, extend)) = keys.step {
            moved |= self.tree.move_cursor(delta, extend);
        }
        if let Some((first, extend)) = keys.edge {
            moved |= self.tree.move_to_edge(first, extend);
        }
        if keys.left {
            moved |= self.tree.key_left();
        }
        if keys.right {
            moved |= self.tree.key_right();
        }
        let cursor = self.tree.cursor().and_then(|c| self.tree.entry(c)).cloned();
        if keys.enter {
            if let Some(entry) = &cursor {
                actions.push(if entry.is_dir {
                    Action::ToggleDir(entry.path.to_path_buf())
                } else {
                    Action::Open(entry.path.to_path_buf())
                });
            }
        }
        if keys.rename {
            if let Some(entry) = &cursor {
                actions.push(Action::Rename(entry.path.to_path_buf()));
            }
        }
        if keys.delete {
            actions.push(Action::Delete(self.tree.selected_paths()));
        }
        if keys.copy {
            let paths = self.tree.selected_paths();
            if !paths.is_empty() {
                actions.push(Action::CopyPath(paths));
            }
        }
        if keys.select_all {
            self.tree.select_all();
        }
        if keys.escape {
            self.tree.clear_selection();
            self.type_ahead.clear();
        }
        if !keys.typed.is_empty() {
            moved |= self.type_ahead(&keys.typed);
        }
        self.scroll_to_cursor |= moved;
    }

    /// Jump to the next entry starting with what was typed. Letters typed in
    /// quick succession build a prefix; repeating one letter cycles through
    /// the entries that start with it.
    fn type_ahead(&mut self, typed: &str) -> bool {
        let now = Instant::now();
        if self.type_ahead_at.is_none_or(|at| now.duration_since(at) > TYPE_AHEAD_RESET) {
            self.type_ahead.clear();
        }
        self.type_ahead_at = Some(now);
        let fresh = self.type_ahead.is_empty();
        if fresh && typed.trim().is_empty() {
            return false;
        }
        self.type_ahead.push_str(typed);
        let mut chars = self.type_ahead.chars();
        let first = chars.next();
        let same_letter = first.is_some_and(|f| chars.all(|c| c.to_lowercase().eq(f.to_lowercase())));
        match first {
            Some(first) if same_letter => self.tree.type_ahead(&first.to_string(), false),
            _ => self.tree.type_ahead(&self.type_ahead.clone(), !fresh),
        }
    }

    // ------------------------------------------------------------ inline edit

    /// Draw the inline name editor in `field` and react to Enter, Escape
    /// and loss of focus.
    fn edit_field(&mut self, ui: &mut Ui, theme: &Theme, field: Rect, actions: &mut Vec<Action>) {
        let Some(edit) = self.edit.as_mut() else { return };
        let id = edit_id();
        let field = field.shrink2(vec2(0.0, 2.0));
        let border = if edit.error.is_some() { theme.error.0 } else { theme.text_dim.0 };
        ui.painter().rect(field, 3.0, theme.bg.0, Stroke::new(1.0, border), StrokeKind::Inside);
        let inner = field.shrink2(vec2(5.0, 0.0));
        let mut child = ui.new_child(UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)));
        let output = TextEdit::singleline(&mut edit.text)
            .id(id)
            .frame(Frame::NONE)
            .margin(Margin::ZERO)
            .font(FontId::proportional(FONT))
            .text_color(theme.text.0)
            .desired_width(inner.width())
            .show(&mut child);
        let resp: &Response = &output.response;

        if edit.frames == 0 {
            // Pre-select the name without its extension, like other editors.
            let mut state = output.state.clone();
            let end = CCursor::new(CharIndex(edit.initial_selection()));
            state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(CharIndex(0)), end)));
            state.store(ui.ctx(), id);
            resp.request_focus();
            ui.ctx().request_repaint();
        }
        if resp.changed() {
            edit.revalidate(self.tree.child_names(edit.dir()));
        }
        let lost_focus = edit.frames > 0 && resp.lost_focus();
        edit.frames += 1;

        if let Some(message) = &edit.error {
            // Float the message below the field, above the following rows.
            let painter = ui.ctx().layer_painter(LayerId::new(Order::Tooltip, id.with("error")));
            let wrap = (field.width() - 12.0).max(120.0);
            let galley = painter.layout(message.clone(), FontId::proportional(FONT - 1.0), theme.text.0, wrap);
            let bubble = Rect::from_min_size(field.left_bottom() + vec2(0.0, 2.0), galley.size() + vec2(12.0, 8.0));
            painter.rect(bubble, 3.0, theme.panel.0, Stroke::new(1.0, theme.error.0), StrokeKind::Inside);
            painter.galley(bubble.min + vec2(6.0, 4.0), galley, theme.text.0);
        }

        if lost_focus {
            let (enter, escape) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
            self.finish_edit(enter, escape, actions);
        }
    }

    /// The editor is done: by Enter, by Escape, or by losing focus (neither
    /// flag). Commits a valid name, keeps the editor open on Enter with an
    /// invalid one, and cancels otherwise.
    fn finish_edit(&mut self, enter: bool, escape: bool, actions: &mut Vec<Action>) {
        let Some(edit) = self.edit.as_mut() else { return };
        // After Enter or Escape the keyboard goes back to the tree. After a
        // click elsewhere it belongs to whatever was clicked.
        let refocus = enter || escape;
        if escape {
            self.close_edit(refocus);
            return;
        }
        let siblings = self.tree.child_names(edit.dir());
        match edit.commit(siblings, fs_ops::windows_rules(), fs_ops::case_insensitive_fs()) {
            Commit::Run(job) => {
                actions.push(Action::Run(job));
                self.close_edit(refocus);
            }
            Commit::Invalid(error) if enter => {
                edit.error = Some(error.to_string());
                // Start over as a freshly opened editor so it regains focus.
                edit.frames = 0;
            }
            Commit::Invalid(_) | Commit::Cancel => self.close_edit(refocus),
        }
    }

    // ------------------------------------------------------------ search results

    fn results_view(&mut self, ui: &mut Ui, theme: &Theme, actions: &mut Vec<Action>) {
        let id = results_id();
        let total = self.search.results.total;
        let shown = self.search.results.hits.len();
        // Results lag the typed query by a frame or two.
        let up_to_date = self.search.results.query == self.search.query;
        // One extra row carries the status line.
        let status: Option<String> = if shown == 0 {
            Some(if self.search.results.indexing {
                "Indexing…".into()
            } else if up_to_date {
                "No matching files".into()
            } else {
                "Searching…".into()
            })
        } else if total > shown {
            Some(format!("{} more matches. Keep typing to narrow down.", total - shown))
        } else if self.search.results.truncated {
            Some(format!("Only the first {} files are indexed.", search::MAX_FILES))
        } else {
            None
        };
        let rows = shown + usize::from(status.is_some());
        let dragging = DragAndDrop::has_payload_of_type::<DragPaths>(ui.ctx());
        let mut open_menu = false;

        let output = crate::theme::scroll_viewport(
            ui,
            ScrollArea::vertical().id_salt("explorer-results").auto_shrink([false, false]),
            |ui, viewport| {
                let width = ui.available_width();
                let height = (rows as f32 * ROW_H).max(viewport.height());
                let (content, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
                let background = ui.interact(content, id, Sense::CLICK);
                let row_rect = |index: usize| {
                    Rect::from_min_size(content.min + vec2(0.0, index as f32 * ROW_H), vec2(width, ROW_H))
                };
                let first = (viewport.min.y / ROW_H).floor().max(0.0) as usize;
                let last = ((viewport.max.y / ROW_H).ceil().max(0.0) as usize).min(rows);
                for index in first..last {
                    let rect = row_rect(index);
                    let Some(hit) = self.search.results.hits.get(index) else {
                        if let Some(text) = &status {
                            let galley = elided(ui, text, FONT - 1.0, theme.text_faint.0, width - 2.0 * PAD - 4.0);
                            paint_text(ui, rect, rect.left() + PAD + 4.0, galley);
                        }
                        continue;
                    };
                    let path = hit.path(&self.root);
                    let resp = ui.interact(rect, id.with(("hit", index)), Sense::CLICK | Sense::DRAG);
                    let selected = index == self.search.selected;
                    if selected {
                        ui.painter().rect_filled(rect, 3.0, theme.surface_active.0);
                    } else if resp.hovered() && !dragging {
                        ui.painter().rect_filled(rect, 3.0, theme.surface.0);
                    }
                    let x = rect.left() + PAD;
                    let icon_pos = Pos2::new(x + ICON_W / 2.0, rect.center().y);
                    let glyph = icons::file_icon(hit.name());
                    ui.painter().text(icon_pos, Align2::CENTER_CENTER, glyph, FontId::proportional(ICON_SIZE), theme.text_dim.0);
                    let text_x = x + ICON_W + 2.0;
                    let galley = ui.painter().layout_job(hit_job(hit, theme, rect.right() - text_x - PAD));
                    let cut_off = galley.elided;
                    paint_text(ui, rect, text_x, galley);

                    if resp.clicked() {
                        self.search.selected = index;
                        actions.push(Action::Open(path.clone()));
                    }
                    if resp.secondary_clicked() {
                        self.search.selected = index;
                        self.menu = MenuTarget::Hit(path.clone());
                        open_menu = true;
                    }
                    if resp.drag_started_by(PointerButton::Primary) {
                        DragAndDrop::set_payload(ui.ctx(), DragPaths(vec![path]));
                    }
                    if cut_off && !dragging {
                        resp.on_hover_text(hit.rel.replace('/', std::path::MAIN_SEPARATOR_STR));
                    }
                }
                if std::mem::take(&mut self.search.scroll_to_selected) && self.search.selected < shown {
                    ui.scroll_to_rect(row_rect(self.search.selected), None);
                }
                background
            },
        );
        self.context_menu(&output.inner, open_menu, theme, actions);
    }

    // ------------------------------------------------------------ context menu

    /// One context menu serves all rows: it is anchored to the list
    /// background, so it stays open while rows scroll in and out of view.
    fn context_menu(&mut self, anchor: &Response, open: bool, theme: &Theme, actions: &mut Vec<Action>) {
        let target = self.menu.clone();
        Popup::menu(anchor)
            .id(menu_id())
            .open_memory(open.then_some(SetOpenCommand::Bool(true)))
            .at_pointer_fixed()
            .show(|ui| {
                ui.set_min_width(210.0);
                self.menu_items(ui, theme, &target, actions);
            });
    }

    fn menu_items(&self, ui: &mut Ui, theme: &Theme, target: &MenuTarget, actions: &mut Vec<Action>) {
        let item = |ui: &mut Ui, label: &str, shortcut: &str| -> bool {
            let hint = RichText::new(shortcut).color(theme.text_faint.0);
            ui.add(egui::Button::new(label).shortcut_text(hint)).clicked()
        };
        let copy_key = shortcut_label(Modifiers::COMMAND, "C");
        let delete_key = if cfg!(target_os = "macos") { "⌘⌫" } else { "Del" };
        match target {
            MenuTarget::Root => {
                let root = self.root.clone();
                if item(ui, "New File", "") {
                    actions.push(Action::NewFile(root.clone()));
                }
                if item(ui, "New Folder", "") {
                    actions.push(Action::NewFolder(root.clone()));
                }
                ui.separator();
                if item(ui, "Open in Terminal", "") {
                    actions.push(Action::OpenInTerminal(root.clone()));
                }
                if item(ui, "Insert Path in Terminal", "") {
                    actions.push(Action::InsertPathInTerminal(vec![root.clone()]));
                }
                if item(ui, fs_ops::file_manager_label(), "") {
                    actions.push(Action::RevealInFileManager(root.clone()));
                }
                ui.separator();
                if item(ui, "Copy Path", "") {
                    actions.push(Action::CopyPath(vec![root]));
                }
                ui.separator();
                if item(ui, "Refresh", "") {
                    actions.push(Action::Refresh);
                }
                if item(ui, "Collapse All", "") {
                    actions.push(Action::CollapseAll);
                }
            }
            MenuTarget::Entry(entry) => {
                let path = entry.path.to_path_buf();
                // Actions that make sense for several entries apply to the
                // whole selection when the clicked row is part of it.
                let selection = if self.tree.is_selected(&path) && self.tree.selection_len() > 1 {
                    self.tree.selected_paths()
                } else {
                    vec![path.clone()]
                };
                let single = selection.len() == 1;
                let folder = if entry.is_dir { path.clone() } else { path.parent().unwrap_or(&self.root).to_path_buf() };
                if item(ui, "New File", "") {
                    actions.push(Action::NewFile(folder.clone()));
                }
                if item(ui, "New Folder", "") {
                    actions.push(Action::NewFolder(folder.clone()));
                }
                ui.separator();
                if !entry.is_dir && single && item(ui, "Open", "Enter") {
                    actions.push(Action::Open(path.clone()));
                }
                if single && item(ui, "Open Externally", "") {
                    actions.push(Action::OpenExternally(path.clone()));
                }
                if item(ui, "Open in Terminal", "") {
                    actions.push(Action::OpenInTerminal(folder));
                }
                if item(ui, "Insert Path in Terminal", "") {
                    actions.push(Action::InsertPathInTerminal(selection.clone()));
                }
                if single && item(ui, fs_ops::file_manager_label(), "") {
                    actions.push(Action::RevealInFileManager(path.clone()));
                }
                ui.separator();
                if item(ui, "Copy Path", &copy_key) {
                    actions.push(Action::CopyPath(selection.clone()));
                }
                if item(ui, "Copy Relative Path", "") {
                    actions.push(Action::CopyRelativePath(selection.clone()));
                }
                ui.separator();
                if single && item(ui, "Rename", "F2") {
                    actions.push(Action::Rename(path.clone()));
                }
                if item(ui, "Duplicate", "") {
                    actions.push(Action::Duplicate(selection.clone()));
                }
                if item(ui, "Delete", delete_key) {
                    actions.push(Action::Delete(selection));
                }
                if entry.is_dir && single {
                    ui.separator();
                    if item(ui, "Set as Workspace Root", "") {
                        actions.push(Action::SetWorkspaceRoot(path));
                    }
                }
            }
            MenuTarget::Hit(path) => {
                let folder = path.parent().unwrap_or(&self.root).to_path_buf();
                if item(ui, "Open", "Enter") {
                    actions.push(Action::Open(path.clone()));
                }
                if item(ui, "Show in Tree", "") {
                    actions.push(Action::RevealInTree(path.clone()));
                }
                if item(ui, "Open Externally", "") {
                    actions.push(Action::OpenExternally(path.clone()));
                }
                ui.separator();
                if item(ui, "Open in Terminal", "") {
                    actions.push(Action::OpenInTerminal(folder));
                }
                if item(ui, "Insert Path in Terminal", "") {
                    actions.push(Action::InsertPathInTerminal(vec![path.clone()]));
                }
                if item(ui, fs_ops::file_manager_label(), "") {
                    actions.push(Action::RevealInFileManager(path.clone()));
                }
                ui.separator();
                if item(ui, "Copy Path", "") {
                    actions.push(Action::CopyPath(vec![path.clone()]));
                }
                if item(ui, "Copy Relative Path", "") {
                    actions.push(Action::CopyRelativePath(vec![path.clone()]));
                }
            }
        }
    }

    // ------------------------------------------------------------ drag and drop

    /// While paths are being dragged: show what is dragged next to the
    /// pointer, and on release over the explorer either move the paths into
    /// the hovered folder or swallow the drop.
    fn drag_feedback(&mut self, ui: &Ui, theme: &Theme, panel: Rect, drop_dir: Option<PathBuf>, actions: &mut Vec<Action>) {
        let ctx = ui.ctx();
        let Some(payload) = DragAndDrop::payload::<DragPaths>(ctx) else {
            self.drag_hover = None;
            return;
        };
        let (pos, released) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.any_released()));
        let Some(pos) = pos else { return };
        let inside = panel.contains(pos);

        let label = match payload.0.as_slice() {
            [one] => file_name(one).into_owned(),
            many => format!("{} items", many.len()),
        };
        let painter = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::unique("psst-explorer-drag")));
        let galley = painter.layout_no_wrap(label, FontId::proportional(FONT - 1.0), theme.text.0);
        let ghost = Rect::from_min_size(pos + vec2(12.0, 14.0), galley.size() + vec2(14.0, 8.0));
        painter.rect(ghost, 4.0, theme.surface_active.0, Stroke::new(1.0, theme.border.0), StrokeKind::Inside);
        painter.galley(ghost.min + vec2(7.0, 4.0), galley, theme.text.0);

        if inside {
            ctx.set_cursor_icon(if drop_dir.is_some() { CursorIcon::Grabbing } else { CursorIcon::NoDrop });
        }
        if released && inside {
            // Take the payload even when there is nothing to do with it:
            // left alone, the workspace would treat the release as a drop on
            // the active pane and paste the paths into a terminal.
            DragAndDrop::clear_payload(ctx);
            if let Some(dest) = drop_dir {
                actions.push(Action::Move { sources: payload.0.clone(), dest });
            }
        }
    }
}

/// Name and (dimmed) folder of a search hit on one line, with the matched
/// characters highlighted.
fn hit_job(hit: &search::Hit, theme: &Theme, max_width: f32) -> LayoutJob {
    let mut job = LayoutJob { wrap: single_row(max_width), ..Default::default() };
    let format = |size: f32, color: Color32, matched: bool| TextFormat {
        font_id: FontId::proportional(size),
        color,
        background: if matched { theme.selection.0 } else { Color32::TRANSPARENT },
        ..Default::default()
    };
    let name = hit.name();
    let name_offset = hit.rel[..hit.name_start].chars().count();
    for (range, matched) in search::highlight_runs(name, name_offset, &hit.indices) {
        let color = if matched { theme.accent.0 } else { theme.text.0 };
        job.append(&name[range], 0.0, format(FONT, color, matched));
    }
    let dir = hit.dir();
    if !dir.is_empty() {
        let shown = dir.replace('/', std::path::MAIN_SEPARATOR_STR);
        // Separators are one character either way, so indices still line up.
        let mut gap = 8.0;
        for (range, matched) in search::highlight_runs(&shown, 0, &hit.indices) {
            let color = if matched { theme.text_dim.0 } else { theme.text_faint.0 };
            job.append(&shown[range], gap, format(FONT - 1.5, color, matched));
            gap = 0.0;
        }
    }
    job
}

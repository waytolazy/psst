//! Tabs, each holding a binary tree of split panes.

use crate::bus::{AppCommand, Ctx, DragPaths, PaneState, PaneView, SplitDir};
use egui::{CursorIcon, Pos2, Rect, Sense, Stroke, UiBuilder};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

pub type PaneId = u64;

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Leaf(PaneId),
    Split { dir: SplitDir, ratio: f32, a: Box<Node>, b: Box<Node> },
}

impl Node {
    pub fn leaves(&self, out: &mut Vec<PaneId>) {
        match self {
            Node::Leaf(id) => out.push(*id),
            Node::Split { a, b, .. } => {
                a.leaves(out);
                b.leaves(out);
            }
        }
    }

    fn contains(&self, id: PaneId) -> bool {
        match self {
            Node::Leaf(x) => *x == id,
            Node::Split { a, b, .. } => a.contains(id) || b.contains(id),
        }
    }

    /// Replace leaf `target` with a split of (target, new).
    fn split_leaf(&mut self, target: PaneId, dir: SplitDir, new: PaneId) -> bool {
        match self {
            Node::Leaf(id) if *id == target => {
                *self = Node::Split {
                    dir,
                    ratio: 0.5,
                    a: Box::new(Node::Leaf(target)),
                    b: Box::new(Node::Leaf(new)),
                };
                true
            }
            Node::Leaf(_) => false,
            Node::Split { a, b, .. } => {
                a.split_leaf(target, dir, new) || b.split_leaf(target, dir, new)
            }
        }
    }

    /// Remove leaf `target`; its sibling takes the parent's place.
    /// Returns `None` if the whole tree was that leaf.
    fn remove_leaf(self, target: PaneId) -> Option<Node> {
        match self {
            Node::Leaf(id) if id == target => None,
            leaf @ Node::Leaf(_) => Some(leaf),
            Node::Split { dir, ratio, a, b } => {
                match (a.remove_leaf(target), b.remove_leaf(target)) {
                    (Some(a), Some(b)) => Some(Node::Split { dir, ratio, a: Box::new(a), b: Box::new(b) }),
                    (Some(n), None) | (None, Some(n)) => Some(n),
                    (None, None) => None,
                }
            }
        }
    }
}

pub struct Tab {
    pub root: Node,
    pub active: PaneId,
    /// Pane maximized within the tab (others hidden).
    pub zoomed: Option<PaneId>,
    /// Fixed title (e.g. "Claude × 2" for an agent group); otherwise the
    /// active pane's title is used. Not persisted: restored panes are plain
    /// shells, so the label would be misleading.
    pub title: Option<String>,
}

/// What the tab bar shows for a tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabLabel {
    pub title: String,
    pub icon: &'static str,
    /// Some pane has unsaved changes.
    pub dirty: bool,
    /// Some pane wants attention (bell / agent notification).
    pub attention: bool,
}

impl Tab {
    pub fn panes(&self) -> Vec<PaneId> {
        let mut v = Vec::new();
        self.root.leaves(&mut v);
        v
    }
}

/// Persisted layout tree.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "node", rename_all = "snake_case")]
pub enum NodeState {
    Leaf { pane: PaneState },
    Split { dir: SplitDir, ratio: f32, a: Box<NodeState>, b: Box<NodeState> },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TabState {
    pub root: NodeState,
    /// Index (in leaf order) of the active pane.
    #[serde(default)]
    pub active_leaf: usize,
}

#[derive(Default)]
pub struct Workspace {
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    panes: HashMap<PaneId, Box<dyn PaneView>>,
    next_id: PaneId,
    /// Most recently focused terminal pane (target of `SendToTerminal`).
    pub last_terminal: Option<PaneId>,
    /// Screen rects of panes drawn last frame.
    pub rects: HashMap<PaneId, Rect>,
}

const MIN_RATIO: f32 = 0.08;

impl Workspace {
    pub fn new() -> Self {
        Self::default()
    }

    fn alloc(&mut self, pane: Box<dyn PaneView>) -> PaneId {
        self.next_id += 1;
        let id = self.next_id;
        self.panes.insert(id, pane);
        id
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn add_tab(&mut self, pane: Box<dyn PaneView>) -> PaneId {
        let id = self.alloc(pane);
        let at = if self.tabs.is_empty() { 0 } else { self.active_tab + 1 };
        self.tabs.insert(at, Tab { root: Node::Leaf(id), active: id, zoomed: None, title: None });
        self.active_tab = at;
        self.note_focus(id);
        id
    }

    /// Split the active pane; the new pane goes right/below. Opens a tab if
    /// there is none.
    pub fn split_active(&mut self, dir: SplitDir, pane: Box<dyn PaneView>) -> PaneId {
        if self.tabs.is_empty() {
            return self.add_tab(pane);
        }
        let id = self.alloc(pane);
        let tab = &mut self.tabs[self.active_tab];
        let target = tab.active;
        if !tab.root.split_leaf(target, dir, id) {
            // Shouldn't happen; fall back to splitting the root.
            let old = std::mem::replace(&mut tab.root, Node::Leaf(0));
            tab.root = Node::Split { dir, ratio: 0.5, a: Box::new(old), b: Box::new(Node::Leaf(id)) };
        }
        tab.active = id;
        tab.zoomed = None;
        self.note_focus(id);
        id
    }

    pub fn active_pane_id(&self) -> Option<PaneId> {
        self.tabs.get(self.active_tab).map(|t| t.active)
    }

    pub fn pane(&self, id: PaneId) -> Option<&dyn PaneView> {
        self.panes.get(&id).map(|b| &**b)
    }

    pub fn pane_mut(&mut self, id: PaneId) -> Option<&mut Box<dyn PaneView>> {
        self.panes.get_mut(&id)
    }

    pub fn pane_ids(&self) -> Vec<PaneId> {
        self.tabs.iter().flat_map(|t| t.panes()).collect()
    }

    pub fn panes_mut(&mut self) -> impl Iterator<Item = (PaneId, &mut Box<dyn PaneView>)> {
        self.panes.iter_mut().map(|(k, v)| (*k, v))
    }

    /// Downcast helper.
    pub fn get_as<T: 'static>(&mut self, id: PaneId) -> Option<&mut T> {
        self.panes.get_mut(&id)?.as_any_mut().downcast_mut::<T>()
    }

    /// First pane for which `pred` holds.
    pub fn find(&mut self, mut pred: impl FnMut(&mut dyn PaneView) -> bool) -> Option<PaneId> {
        for id in self.pane_ids() {
            if let Some(p) = self.panes.get_mut(&id) {
                if pred(&mut **p) {
                    return Some(id);
                }
            }
        }
        None
    }

    fn note_focus(&mut self, id: PaneId) {
        if let Some(p) = self.panes.get_mut(&id) {
            if p.as_any_mut().is::<crate::term::TerminalPane>() {
                self.last_terminal = Some(id);
            }
        }
    }

    /// Make `id` the active pane (switching tab).
    pub fn focus(&mut self, id: PaneId) {
        if let Some(ti) = self.tabs.iter().position(|t| t.root.contains(id)) {
            self.active_tab = ti;
            let tab = &mut self.tabs[ti];
            tab.active = id;
            if tab.zoomed.is_some_and(|z| z != id) {
                tab.zoomed = None;
            }
            self.note_focus(id);
        }
    }

    pub fn select_tab(&mut self, i: usize) {
        if i < self.tabs.len() {
            self.active_tab = i;
            let id = self.tabs[i].active;
            self.note_focus(id);
        }
    }

    pub fn cycle_tab(&mut self, delta: isize) {
        let n = self.tabs.len() as isize;
        if n > 0 {
            let i = (self.active_tab as isize + delta).rem_euclid(n) as usize;
            self.select_tab(i);
        }
    }

    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from < self.tabs.len() && to < self.tabs.len() && from != to {
            let t = self.tabs.remove(from);
            self.tabs.insert(to, t);
            self.active_tab = to;
        }
    }

    pub fn toggle_zoom(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.zoomed = if tab.zoomed.is_some() { None } else { Some(tab.active) };
        }
    }

    /// Move focus to the neighbouring pane in a direction, using last frame's rects.
    pub fn focus_direction(&mut self, dx: f32, dy: f32) {
        let Some(tab) = self.tabs.get(self.active_tab) else { return };
        let Some(cur) = self.rects.get(&tab.active).copied() else { return };
        let c = cur.center();
        let mut best: Option<(f32, PaneId)> = None;
        for id in tab.panes() {
            if id == tab.active {
                continue;
            }
            let Some(r) = self.rects.get(&id) else { continue };
            let v = r.center() - c;
            let along = v.x * dx + v.y * dy;
            if along <= 1.0 {
                continue;
            }
            let across = (v.x * dy).abs() + (v.y * dx).abs();
            let score = along + across * 2.0;
            if best.is_none_or(|(s, _)| score < s) {
                best = Some((score, id));
            }
        }
        if let Some((_, id)) = best {
            self.focus(id);
        }
    }

    /// Remove a pane (no confirmation; the caller checks dirty/busy first).
    pub fn close_pane(&mut self, id: PaneId) {
        let Some(ti) = self.tabs.iter().position(|t| t.root.contains(id)) else { return };
        if let Some(mut p) = self.panes.remove(&id) {
            p.on_close();
        }
        self.rects.remove(&id);
        if self.last_terminal == Some(id) {
            self.last_terminal = None;
        }
        let tab = &mut self.tabs[ti];
        let root = std::mem::replace(&mut tab.root, Node::Leaf(0));
        match root.remove_leaf(id) {
            Some(root) => {
                tab.root = root;
                if tab.zoomed == Some(id) {
                    tab.zoomed = None;
                }
                if tab.active == id {
                    let mut v = Vec::new();
                    tab.root.leaves(&mut v);
                    tab.active = v[0];
                }
            }
            None => {
                self.tabs.remove(ti);
                if self.active_tab >= self.tabs.len() {
                    self.active_tab = self.tabs.len().saturating_sub(1);
                } else if ti < self.active_tab {
                    self.active_tab -= 1;
                }
            }
        }
        if let Some(a) = self.active_pane_id() {
            self.note_focus(a);
        }
    }

    pub fn close_tab(&mut self, ti: usize) {
        if let Some(t) = self.tabs.get(ti) {
            for id in t.panes() {
                self.close_pane(id);
            }
        }
    }

    pub fn close_all(&mut self) {
        while !self.tabs.is_empty() {
            self.close_tab(0);
        }
    }

    pub fn tab_title(&self, ti: usize) -> TabLabel {
        let empty = TabLabel { title: String::new(), icon: "", dirty: false, attention: false };
        let Some(tab) = self.tabs.get(ti) else { return empty };
        let Some(p) = self.panes.get(&tab.active) else { return empty };
        let ids = tab.panes();
        let any = |f: &dyn Fn(&dyn PaneView) -> bool| ids.iter().any(|id| self.panes.get(id).is_some_and(|p| f(&**p)));
        let title = match &tab.title {
            Some(t) => t.clone(),
            None if ids.len() > 1 => format!("{} +{}", p.title(), ids.len() - 1),
            None => p.title(),
        };
        TabLabel {
            title,
            icon: p.icon(),
            dirty: any(&|p| p.is_dirty()),
            attention: any(&|p| p.needs_attention()),
        }
    }

    /// Open a new tab holding `panes` in a balanced grid of columns (see
    /// [`crate::agents::column_counts`]); every pane gets an equal share.
    /// Panes are placed column by column. Returns the pane ids.
    pub fn add_grid_tab(&mut self, panes: Vec<Box<dyn PaneView>>, title: Option<String>) -> Vec<PaneId> {
        let ids: Vec<PaneId> = panes.into_iter().map(|p| self.alloc(p)).collect();
        if ids.is_empty() {
            return ids;
        }
        let mut next = ids.iter().copied();
        let columns: Vec<Node> = crate::agents::column_counts(ids.len())
            .into_iter()
            .map(|rows| {
                let cells: Vec<Node> = next.by_ref().take(rows).map(Node::Leaf).collect();
                even_chain(SplitDir::Vertical, cells)
            })
            .collect();
        let root = even_chain(SplitDir::Horizontal, columns);
        let at = if self.tabs.is_empty() { 0 } else { self.active_tab + 1 };
        self.tabs.insert(at, Tab { root, active: ids[0], zoomed: None, title });
        self.active_tab = at;
        self.note_focus(ids[0]);
        ids
    }

    /// Which tab holds pane `id`.
    pub fn tab_of(&self, id: PaneId) -> Option<usize> {
        self.tabs.iter().position(|t| t.root.contains(id))
    }

    // ---------------------------------------------------------------- layout state

    /// The saveable tabs (a tab with no saveable pane is skipped), and the
    /// index of the active tab within that list.
    pub fn tab_states(&self) -> (Vec<TabState>, usize) {
        let mut kept = Vec::new();
        let mut flags = Vec::with_capacity(self.tabs.len());
        for t in &self.tabs {
            let state = self.tab_state(t);
            flags.push(state.is_some());
            kept.extend(state);
        }
        (kept, remap_index(self.active_tab, &flags))
    }

    fn tab_state(&self, t: &Tab) -> Option<TabState> {
        let root = self.node_state(&t.root)?;
        let mut leaves = Vec::new();
        t.root.leaves(&mut leaves);
        let saved: Vec<PaneId> = leaves
            .into_iter()
            .filter(|id| self.panes.get(id).and_then(|p| p.state()).is_some())
            .collect();
        let active_leaf = saved.iter().position(|id| *id == t.active).unwrap_or(0);
        Some(TabState { root, active_leaf })
    }

    fn node_state(&self, n: &Node) -> Option<NodeState> {
        match n {
            Node::Leaf(id) => Some(NodeState::Leaf { pane: self.panes.get(id)?.state()? }),
            Node::Split { dir, ratio, a, b } => match (self.node_state(a), self.node_state(b)) {
                (Some(a), Some(b)) => Some(NodeState::Split { dir: *dir, ratio: *ratio, a: Box::new(a), b: Box::new(b) }),
                (Some(x), None) | (None, Some(x)) => Some(x),
                (None, None) => None,
            },
        }
    }

    /// Rebuild a tab from saved state. `make` creates a pane from its state
    /// (returning `None` drops that leaf, e.g. a file that no longer exists).
    /// Returns whether the tab was added (it is dropped when no pane survives).
    pub fn restore_tab(
        &mut self,
        st: &TabState,
        make: &mut dyn FnMut(&PaneState) -> Option<Box<dyn PaneView>>,
    ) -> bool {
        let mut counter = 0usize;
        let mut active = None;
        let Some(root) = self.build_node(&st.root, make, st.active_leaf, &mut counter, &mut active) else {
            return false;
        };
        let mut leaves = Vec::new();
        root.leaves(&mut leaves);
        let active = active.unwrap_or(leaves[0]);
        self.tabs.push(Tab { root, active, zoomed: None, title: None });
        self.note_focus(active);
        true
    }

    fn build_node(
        &mut self,
        st: &NodeState,
        make: &mut dyn FnMut(&PaneState) -> Option<Box<dyn PaneView>>,
        want: usize,
        counter: &mut usize,
        found: &mut Option<PaneId>,
    ) -> Option<Node> {
        match st {
            NodeState::Leaf { pane } => {
                let idx = *counter;
                *counter += 1;
                let id = self.alloc(make(pane)?);
                if idx == want {
                    *found = Some(id);
                }
                Some(Node::Leaf(id))
            }
            NodeState::Split { dir, ratio, a, b } => {
                let a = self.build_node(a, make, want, counter, found);
                let b = self.build_node(b, make, want, counter, found);
                match (a, b) {
                    (Some(a), Some(b)) => Some(Node::Split {
                        dir: *dir,
                        ratio: ratio.clamp(MIN_RATIO, 1.0 - MIN_RATIO),
                        a: Box::new(a),
                        b: Box::new(b),
                    }),
                    (Some(x), None) | (None, Some(x)) => Some(x),
                    (None, None) => None,
                }
            }
        }
    }

    // ---------------------------------------------------------------- drawing

    /// Draw the active tab into `ui`'s remaining space.
    pub fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut Ctx) {
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        let mut drawn: Vec<(PaneId, Rect)> = Vec::new();
        let mut new_active = None;

        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            let multi = matches!(tab.root, Node::Split { .. }) && tab.zoomed.is_none();
            if let Some(z) = tab.zoomed {
                layout_leaf(z, full, &mut drawn);
            } else {
                layout(ui, &mut tab.root, full, &mut drawn, ctx.theme);
            }
            let active = tab.active;
            for &(id, rect) in &drawn {
                let Some(pane) = self.panes.get_mut(&id) else { continue };
                let is_active = id == active;
                let mut child = ui.new_child(
                    UiBuilder::new()
                        .max_rect(rect)
                        .id_salt(("pane", id))
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                child.set_clip_rect(rect.intersect(ui.clip_rect()));
                let interacted = pane.ui(&mut child, ctx, is_active);
                let pressed_here = ui.input(|i| {
                    i.pointer.any_pressed()
                        && i.pointer.interact_pos().is_some_and(|p| rect.contains(p))
                });
                if (interacted || pressed_here) && !is_active {
                    new_active = Some(id);
                }
                if multi && is_active {
                    ui.painter().rect_stroke(
                        rect.shrink(0.5),
                        0.0,
                        Stroke::new(1.0, ctx.theme.text_faint.0),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        }

        self.handle_drops(ui, ctx, &drawn);

        let drawn_ids: Vec<PaneId> = drawn.iter().map(|d| d.0).collect();
        for (id, p) in self.panes.iter_mut() {
            if !drawn_ids.contains(id) {
                p.on_hidden();
            }
        }
        self.rects = drawn.into_iter().collect();
        if let Some(id) = new_active {
            self.focus(id);
        }
    }

    /// Drops of explorer paths (egui DnD) or OS files onto panes: terminals
    /// receive shell-quoted paths, everything else opens the files.
    fn handle_drops(&mut self, ui: &egui::Ui, ctx: &mut Ctx, drawn: &[(PaneId, Rect)]) {
        let hover = ui.input(|i| i.pointer.hover_pos());
        let target = |pos: Option<Pos2>| {
            pos.and_then(|p| drawn.iter().find(|(_, r)| r.contains(p)).map(|(id, _)| *id))
        };

        let mut paths: Vec<PathBuf> = Vec::new();
        let mut id = None;
        // In-app drag (explorer): only a release over a pane counts.
        if ui.input(|i| i.pointer.any_released()) {
            let pos = ui.input(|i| i.pointer.interact_pos()).or(hover);
            if let Some(over) = target(pos) {
                if let Some(p) = egui::DragAndDrop::take_payload::<DragPaths>(ui.ctx()) {
                    paths.extend(p.0.iter().cloned());
                    id = Some(over);
                }
            }
        } else if egui::DragAndDrop::has_payload_of_type::<DragPaths>(ui.ctx()) {
            if let Some(id) = target(hover) {
                if let Some(r) = drawn.iter().find(|d| d.0 == id).map(|d| d.1) {
                    ui.ctx().set_cursor_icon(CursorIcon::Copy);
                    ui.painter().rect_stroke(r.shrink(1.0), 0.0, Stroke::new(2.0, ctx.theme.accent.0), egui::StrokeKind::Inside);
                }
            }
        }
        // OS file drop.
        let dropped: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if !dropped.is_empty() {
            paths.extend(dropped);
            // OS drops may not report a pointer position: fall back to the active pane.
            id = id.or_else(|| target(hover)).or_else(|| self.active_pane_id());
        }
        if paths.is_empty() {
            return;
        }
        if let Some(id) = id {
            if let Some(term) = self.get_as::<crate::term::TerminalPane>(id) {
                let kind = term.profile().kind;
                let text = paths
                    .iter()
                    .map(|p| crate::shell::quote_path(p, kind))
                    .collect::<Vec<_>>()
                    .join(" ");
                term.send_text(&format!("{text} "));
                self.focus(id);
                return;
            }
        }
        for p in paths {
            if p.is_dir() {
                ctx.send(AppCommand::SetWorkspaceRoot(p));
            } else {
                ctx.send(AppCommand::OpenFile(p));
            }
        }
    }
}

/// Chain `nodes` with splits in `dir` so each gets an equal share: the first
/// takes 1/k of the space and the rest is split the same way.
fn even_chain(dir: SplitDir, mut nodes: Vec<Node>) -> Node {
    let k = nodes.len();
    if k <= 1 {
        return nodes.pop().unwrap_or(Node::Leaf(0));
    }
    let first = nodes.remove(0);
    Node::Split {
        dir,
        ratio: 1.0 / k as f32,
        a: Box::new(first),
        b: Box::new(even_chain(dir, nodes)),
    }
}

fn layout_leaf(id: PaneId, rect: Rect, out: &mut Vec<(PaneId, Rect)>) {
    out.push((id, rect));
}

/// Lay out `node` in `rect`, drawing + handling split dividers.
fn layout(ui: &mut egui::Ui, node: &mut Node, rect: Rect, out: &mut Vec<(PaneId, Rect)>, theme: &crate::theme::Theme) {
    match node {
        Node::Leaf(id) => layout_leaf(*id, rect, out),
        Node::Split { dir, ratio, a, b } => {
            const GAP: f32 = 1.0;
            let (ra, rb, divider) = match dir {
                SplitDir::Horizontal => {
                    let x = (rect.left() + rect.width() * *ratio).round();
                    (
                        Rect::from_min_max(rect.min, Pos2::new(x - GAP / 2.0, rect.bottom())),
                        Rect::from_min_max(Pos2::new(x + GAP / 2.0, rect.top()), rect.max),
                        Rect::from_center_size(Pos2::new(x, rect.center().y), egui::vec2(6.0, rect.height())),
                    )
                }
                SplitDir::Vertical => {
                    let y = (rect.top() + rect.height() * *ratio).round();
                    (
                        Rect::from_min_max(rect.min, Pos2::new(rect.right(), y - GAP / 2.0)),
                        Rect::from_min_max(Pos2::new(rect.left(), y + GAP / 2.0), rect.max),
                        Rect::from_center_size(Pos2::new(rect.center().x, y), egui::vec2(rect.width(), 6.0)),
                    )
                }
            };
            let id = ui.scope_id().with(("divider", rect.min.x as i32, rect.min.y as i32, *dir == SplitDir::Horizontal));
            let resp = ui.interact(divider, id, Sense::drag());
            let hot = resp.hovered() || resp.dragged();
            if hot {
                ui.ctx().set_cursor_icon(match dir {
                    SplitDir::Horizontal => CursorIcon::ResizeHorizontal,
                    SplitDir::Vertical => CursorIcon::ResizeVertical,
                });
            }
            if resp.dragged() {
                if let Some(p) = resp.interact_pointer_pos() {
                    *ratio = match dir {
                        SplitDir::Horizontal => (p.x - rect.left()) / rect.width().max(1.0),
                        SplitDir::Vertical => (p.y - rect.top()) / rect.height().max(1.0),
                    }
                    .clamp(MIN_RATIO, 1.0 - MIN_RATIO);
                }
            }
            if resp.double_clicked() {
                *ratio = 0.5;
            }
            let color = if hot { theme.text_dim.0 } else { theme.border.0 };
            let line = match dir {
                SplitDir::Horizontal => [Pos2::new(divider.center().x, rect.top()), Pos2::new(divider.center().x, rect.bottom())],
                SplitDir::Vertical => [Pos2::new(rect.left(), divider.center().y), Pos2::new(rect.right(), divider.center().y)],
            };
            ui.painter().line_segment(line, Stroke::new(1.0, color));
            layout(ui, a, ra, out, theme);
            layout(ui, b, rb, out, theme);
        }
    }
}

/// Where the active item lands after some entries are dropped.
///
/// `old` indexes the list before dropping; `kept[i]` says whether entry `i`
/// survived. Returns the index of `old` in the filtered list, or, when that
/// entry was dropped, of the next survivor (else the previous one). Returns 0
/// when nothing survived.
pub fn remap_index(old: usize, kept: &[bool]) -> usize {
    let old = old.min(kept.len().saturating_sub(1));
    let target = (old..kept.len()).find(|&i| kept[i]).or_else(|| (0..old).rev().find(|&i| kept[i]));
    target.map_or(0, |i| kept[..i].iter().filter(|k| **k).count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::PaneState;

    struct Dummy(u32, bool);
    impl PaneView for Dummy {
        fn title(&self) -> String {
            format!("d{}", self.0)
        }
        fn ui(&mut self, _: &mut egui::Ui, _: &mut Ctx, _: bool) -> bool {
            false
        }
        fn is_dirty(&self) -> bool {
            self.1
        }
        fn state(&self) -> Option<PaneState> {
            Some(PaneState::Preview { url: format!("d{}", self.0) })
        }
        fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
            self
        }
    }

    #[test]
    fn split_and_close() {
        let mut w = Workspace::new();
        let a = w.add_tab(Box::new(Dummy(1, false)));
        let b = w.split_active(SplitDir::Horizontal, Box::new(Dummy(2, false)));
        let c = w.split_active(SplitDir::Vertical, Box::new(Dummy(3, true)));
        assert_eq!(w.tabs.len(), 1);
        assert_eq!(w.tabs[0].panes(), vec![a, b, c]);
        assert_eq!(w.active_pane_id(), Some(c));
        assert_eq!(
            w.tab_title(0),
            TabLabel { title: "d3 +2".into(), icon: "", dirty: true, attention: false }
        );
        w.close_pane(b);
        assert_eq!(w.tabs[0].panes(), vec![a, c]);
        w.close_pane(c);
        assert_eq!(w.active_pane_id(), Some(a));
        assert!(matches!(w.tabs[0].root, Node::Leaf(x) if x == a));
        w.close_pane(a);
        assert!(w.is_empty());
        assert_eq!(w.active_pane_id(), None);
    }

    fn dummies(n: u32) -> Vec<Box<dyn PaneView>> {
        (1..=n).map(|i| Box::new(Dummy(i, false)) as Box<dyn PaneView>).collect()
    }

    /// Leaf ids grouped the way the grid shows them.
    fn shape(n: &Node) -> String {
        match n {
            Node::Leaf(_) => "x".into(),
            Node::Split { dir: SplitDir::Horizontal, a, b, .. } => format!("row({},{})", shape(a), shape(b)),
            Node::Split { dir: SplitDir::Vertical, a, b, .. } => format!("col({},{})", shape(a), shape(b)),
        }
    }

    #[test]
    fn grid_tabs() {
        let mut w = Workspace::new();
        let expected = [
            "x",
            "row(x,x)",
            "row(col(x,x),x)",
            "row(col(x,x),col(x,x))",
            "row(col(x,x),row(col(x,x),x))",
        ];
        for (i, want) in expected.iter().enumerate() {
            let n = i as u32 + 1;
            let ids = w.add_grid_tab(dummies(n), Some(format!("G{n}")));
            assert_eq!(ids.len(), n as usize);
            let tab = &w.tabs[w.active_tab];
            assert_eq!(shape(&tab.root), *want, "{n} panes");
            assert_eq!(tab.panes(), ids, "reading order is preserved");
            assert_eq!(w.active_pane_id(), Some(ids[0]));
            assert_eq!(w.tab_title(w.active_tab).title, format!("G{n}"));
        }
        assert!(w.add_grid_tab(Vec::new(), None).is_empty());
        assert_eq!(w.tabs.len(), 5);
    }

    /// Area share of every leaf, in reading order.
    fn shares(n: &Node, f: f32, out: &mut Vec<f32>) {
        match n {
            Node::Leaf(_) => out.push(f),
            Node::Split { ratio, a, b, .. } => {
                shares(a, f * ratio, out);
                shares(b, f * (1.0 - ratio), out);
            }
        }
    }

    #[test]
    fn grid_panes_get_equal_space() {
        for n in [4u32, 9, 16] {
            let mut w = Workspace::new();
            w.add_grid_tab(dummies(n), None);
            let mut s = Vec::new();
            shares(&w.tabs[0].root, 1.0, &mut s);
            assert_eq!(s.len(), n as usize);
            for v in s {
                assert!((v - 1.0 / n as f32).abs() < 1e-5, "{n} panes: {v}");
            }
        }
        // Uneven grids: equal columns, equal rows within a column.
        let mut w = Workspace::new();
        w.add_grid_tab(dummies(10), None); // columns of 3, 3, 2, 2
        let mut s = Vec::new();
        shares(&w.tabs[0].root, 1.0, &mut s);
        let want = [1.0 / 12.0; 6].into_iter().chain([1.0 / 8.0; 4]);
        for (got, want) in s.into_iter().zip(want) {
            assert!((got - want).abs() < 1e-5, "{got} vs {want}");
        }
    }

    #[test]
    fn tabs_order_and_close_adjusts_active() {
        let mut w = Workspace::new();
        let a = w.add_tab(Box::new(Dummy(1, false)));
        let _b = w.add_tab(Box::new(Dummy(2, false)));
        let c = w.add_tab(Box::new(Dummy(3, false)));
        assert_eq!(w.active_tab, 2);
        w.close_pane(a);
        assert_eq!(w.active_tab, 1);
        assert_eq!(w.active_pane_id(), Some(c));
        w.cycle_tab(1);
        assert_eq!(w.active_tab, 0);
        w.cycle_tab(-1);
        assert_eq!(w.active_tab, 1);
        w.close_all();
        assert!(w.is_empty());
    }

    #[test]
    fn layout_state_roundtrip() {
        let mut w = Workspace::new();
        w.add_tab(Box::new(Dummy(1, false)));
        w.split_active(SplitDir::Horizontal, Box::new(Dummy(2, false)));
        w.split_active(SplitDir::Vertical, Box::new(Dummy(3, false)));
        let (st, _) = w.tab_states();
        let json = serde_json::to_string(&st).unwrap();
        let back: Vec<TabState> = serde_json::from_str(&json).unwrap();
        assert_eq!(st, back);

        let mut w2 = Workspace::new();
        for t in &back {
            w2.restore_tab(t, &mut |s| match s {
                PaneState::Preview { url } if url != "d2" => {
                    Some(Box::new(Dummy(url[1..].parse().unwrap(), false)))
                }
                _ => None,
            });
        }
        // d2 was dropped; the split collapses around it.
        let titles: Vec<String> = w2.tabs[0].panes().iter().map(|id| w2.pane(*id).unwrap().title()).collect();
        assert_eq!(titles, vec!["d1", "d3"]);
        assert_eq!(w2.pane(w2.active_pane_id().unwrap()).unwrap().title(), "d3");
    }

    #[test]
    fn remap_index_follows_the_entry_not_the_number() {
        // Entry 1 of [A, B, C] is B; with A dropped it is still B, at 0.
        assert_eq!(remap_index(1, &[false, true, true]), 0);
        assert_eq!(remap_index(2, &[false, true, true]), 1);
        // Dropped active entry: the next survivor, else the previous one.
        assert_eq!(remap_index(1, &[true, false, true]), 1);
        assert_eq!(remap_index(2, &[true, true, false]), 1);
        // Out of range clamps to the last entry; nothing kept gives 0.
        assert_eq!(remap_index(9, &[true, true]), 1);
        assert_eq!(remap_index(3, &[]), 0);
        assert_eq!(remap_index(0, &[false, false]), 0);
    }

    /// A pane with nothing to save (like a private terminal).
    struct Private;
    impl PaneView for Private {
        fn title(&self) -> String {
            "private".into()
        }
        fn ui(&mut self, _: &mut egui::Ui, _: &mut Ctx, _: bool) -> bool {
            false
        }
        fn state(&self) -> Option<PaneState> {
            None
        }
        fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
            self
        }
    }

    #[test]
    fn saved_active_tab_skips_tabs_that_are_not_saved() {
        let mut w = Workspace::new();
        w.add_tab(Box::new(Private));
        w.add_tab(Box::new(Dummy(2, false)));
        w.add_tab(Box::new(Dummy(3, false)));
        w.active_tab = 1; // d2, the second tab
        let (tabs, active) = w.tab_states();
        assert_eq!(tabs.len(), 2);
        assert_eq!(active, 0, "d2 is first among the saved tabs, not the third");
    }

    #[test]
    fn restore_reports_dropped_tabs() {
        let mut w = Workspace::new();
        let gone = TabState { root: NodeState::Leaf { pane: PaneState::GitHistory }, active_leaf: 0 };
        let kept = TabState { root: NodeState::Leaf { pane: PaneState::GitHistory }, active_leaf: 0 };
        let mut make = |s: &PaneState| match s {
            PaneState::GitHistory => None,
            _ => Some(Box::new(Dummy(1, false)) as Box<dyn PaneView>),
        };
        assert!(!w.restore_tab(&gone, &mut make));
        assert!(w.is_empty());
        let mut make2 = |_: &PaneState| Some(Box::new(Dummy(1, false)) as Box<dyn PaneView>);
        assert!(w.restore_tab(&kept, &mut make2));
        assert_eq!(w.tabs.len(), 1);
    }
}

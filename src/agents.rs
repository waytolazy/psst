//! Agent launcher: run 1–50 coding-agent CLIs at once, either as a split grid
//! in one tab (up to 16 panes) or as consecutive tabs (one per agent).

use crate::settings::Settings;
use crate::theme::Theme;
use egui::{Align, Color32, Key, Layout, Rect, RichText, Sense, Stroke, Vec2};
use egui_phosphor::regular as icon;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

/// A supported agent CLI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Agent {
    /// Stable id, used as the settings key for its start command.
    pub id: &'static str,
    pub label: &'static str,
    pub default_command: &'static str,
    pub icon: &'static str,
}

pub const AGENTS: [Agent; 6] = [
    Agent { id: "claude", label: "Claude", default_command: "claude", icon: icon::ASTERISK },
    Agent { id: "codex", label: "Codex", default_command: "codex", icon: icon::OPEN_AI_LOGO },
    Agent { id: "gemini", label: "Gemini", default_command: "gemini", icon: icon::SPARKLE },
    Agent { id: "pi", label: "Pi", default_command: "pi", icon: icon::PI },
    Agent { id: "opencode", label: "OpenCode", default_command: "opencode", icon: icon::BRACKETS_ANGLE },
    Agent { id: "grok", label: "Grok", default_command: "grok", icon: icon::X_LOGO },
];

/// Most agents one launch can start.
pub const MAX_INSTANCES: usize = 50;
/// Most panes a grid holds; more than this always opens as tabs.
pub const MAX_GRID: usize = 16;
/// From this many processes on, the launcher warns about resource use.
const WARN_AT: usize = 10;
const MAX_COMMAND_CHARS: usize = 256;
const QUICK_COUNTS: [usize; 7] = [1, 2, 4, 8, 16, 32, 50];
const LIST_WIDTH: f32 = 200.0;

pub fn find(id: &str) -> Agent {
    AGENTS.iter().copied().find(|a| a.id == id).unwrap_or(AGENTS[0])
}

/// The start command for `agent` (user override from settings, else default).
pub fn command_for(settings: &Settings, agent: &Agent) -> String {
    settings
        .agent_commands
        .get(agent.id)
        .and_then(|c| validate_command(c).ok())
        .unwrap_or_else(|| agent.default_command.to_string())
}

/// A start command must be one non-empty line of reasonable length.
pub fn validate_command(value: &str) -> Result<String, &'static str> {
    let command = value.trim();
    if command.is_empty() {
        return Err("Enter a start command.");
    }
    if command.chars().count() > MAX_COMMAND_CHARS {
        return Err("Keep the command under 256 characters.");
    }
    if command.chars().any(char::is_control) {
        return Err("Use a single-line command.");
    }
    Ok(command.to_string())
}

/// The program a command line starts: its first word, without quotes.
pub fn program_of(command: &str) -> &str {
    let first = command.split_whitespace().next().unwrap_or("");
    first.trim_matches(|c| c == '"' || c == '\'')
}

/// How launched agents are arranged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrangement {
    /// One tab, split into a grid.
    Grid,
    /// One tab per agent, next to each other.
    Tabs,
}

impl Arrangement {
    /// Grids are capped at [`MAX_GRID`] panes.
    pub fn effective(self, count: usize) -> Arrangement {
        if count > MAX_GRID {
            Arrangement::Tabs
        } else {
            self
        }
    }
}

/// Panes per column for a grid of `n`: as square as possible, fuller
/// columns first. E.g. 3 → [2, 1], 5 → [2, 2, 1], 10 → [3, 3, 2, 2].
pub fn column_counts(n: usize) -> Vec<usize> {
    if n == 0 {
        return Vec::new();
    }
    let cols = (n as f64).sqrt().ceil() as usize;
    let (base, extra) = (n / cols, n % cols);
    (0..cols).map(|c| base + usize::from(c < extra)).filter(|&k| k > 0).collect()
}

/// Title of the grid tab: "Claude" or "Claude × 8".
pub fn group_title(agent: &Agent, count: usize) -> String {
    if count == 1 {
        agent.label.to_string()
    } else {
        format!("{} \u{00d7} {count}", agent.label)
    }
}

/// Title of the `index`-th (1-based) tab when launching as tabs.
pub fn tab_title(agent: &Agent, index: usize, count: usize) -> String {
    if count == 1 {
        agent.label.to_string()
    } else {
        format!("{} {index}", agent.label)
    }
}

/// What the user asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchRequest {
    pub agent: Agent,
    pub command: String,
    pub count: usize,
    pub arrangement: Arrangement,
}

/// Background lookup of which agent programs are installed.
#[derive(Default, Clone)]
struct InstallProbe {
    /// program name → found executable (`None` = not found). Missing key =
    /// still checking.
    found: Arc<Mutex<HashMap<String, Option<PathBuf>>>>,
    /// Programs with a probe thread running. Kept separate from `found` so a
    /// slow lookup is not started again on every frame.
    pending: Arc<Mutex<HashSet<String>>>,
}

/// The programs from `programs` that still need a lookup: non-empty, unique,
/// and not `known` (already answered or in flight).
fn unchecked(programs: Vec<String>, known: impl Fn(&str) -> bool) -> Vec<String> {
    let mut todo: Vec<String> = Vec::new();
    for p in programs {
        if !p.is_empty() && !known(&p) && !todo.contains(&p) {
            todo.push(p);
        }
    }
    todo
}

impl InstallProbe {
    fn check(&self, programs: Vec<String>, ctx: &egui::Context) {
        let todo = {
            let found = self.found.lock();
            let mut pending = self.pending.lock();
            let todo = unchecked(programs, |p| found.contains_key(p) || pending.contains(p));
            pending.extend(todo.iter().cloned());
            todo
        };
        if todo.is_empty() {
            return;
        }
        let found = self.found.clone();
        let pending = self.pending.clone();
        let ctx = ctx.clone();
        let names = todo.clone();
        let spawned = std::thread::Builder::new().name("agent-probe".into()).spawn(move || {
            for program in todo {
                let path = crate::lsp::find_executable(&program);
                found.lock().insert(program.clone(), path);
                pending.lock().remove(&program);
                ctx.request_repaint();
            }
        });
        if let Err(e) = spawned {
            log::warn!("agent probe thread: {e}");
            self.pending.lock().retain(|p| !names.contains(p));
        }
    }

    /// `None` = still checking, `Some(None)` = not found.
    fn status(&self, program: &str) -> Option<Option<PathBuf>> {
        self.found.lock().get(program).cloned()
    }

    fn forget(&self) {
        self.found.lock().clear();
    }
}

/// The launcher dialog.
pub struct Launcher {
    pub open: bool,
    agent: usize,
    count: usize,
    arrangement: Arrangement,
    /// Commands being edited, per agent id.
    drafts: HashMap<&'static str, String>,
    probe: InstallProbe,
    focus_list: bool,
}

impl Default for Launcher {
    fn default() -> Self {
        Self {
            open: false,
            agent: 0,
            count: 2,
            arrangement: Arrangement::Grid,
            drafts: HashMap::new(),
            probe: InstallProbe::default(),
            focus_list: false,
        }
    }
}

impl Launcher {
    pub fn show(&mut self, settings: &Settings, ctx: &egui::Context) {
        self.open = true;
        self.focus_list = true;
        self.drafts = AGENTS.iter().map(|a| (a.id, command_for(settings, a))).collect();
        // Re-check every time: the user may have installed something meanwhile.
        self.probe.forget();
        self.probe.check(self.drafts.values().map(|c| program_of(c).to_string()).collect(), ctx);
    }

    fn agent(&self) -> Agent {
        AGENTS[self.agent.min(AGENTS.len() - 1)]
    }

    fn draft(&self) -> String {
        let a = self.agent();
        self.drafts.get(a.id).cloned().unwrap_or_else(|| a.default_command.to_string())
    }

    /// Store valid drafts that differ from the defaults into settings.
    /// Returns whether settings changed.
    fn commit_drafts(&self, settings: &mut Settings) -> bool {
        let mut changed = false;
        for a in AGENTS {
            let Some(Ok(cmd)) = self.drafts.get(a.id).map(|d| validate_command(d)) else { continue };
            let new = (cmd != a.default_command).then_some(cmd);
            if settings.agent_commands.get(a.id) != new.as_ref() {
                changed = true;
                match new {
                    Some(c) => settings.agent_commands.insert(a.id.to_string(), c),
                    None => settings.agent_commands.remove(a.id),
                };
            }
        }
        changed
    }

    fn set_count(&mut self, n: usize) {
        self.count = n.clamp(1, MAX_INSTANCES);
    }

    /// Draw the dialog if open. Returns a request when the user launches;
    /// `settings_changed` is set when edited commands were saved.
    pub fn ui(
        &mut self,
        ctx: &egui::Context,
        theme: &Theme,
        settings: &mut Settings,
        settings_changed: &mut bool,
    ) -> Option<LaunchRequest> {
        if !self.open {
            return None;
        }
        let mut launch = false;
        let mut close = false;
        let frame = egui::Frame::new()
            .fill(theme.panel.0)
            .stroke(Stroke::new(1.0, theme.border.0))
            .corner_radius(crate::theme::radius::XLARGE)
            .inner_margin(0);
        let modal = egui::Modal::new(egui::Id::unique("agent-launcher"))
            .frame(frame)
            .backdrop_color(Color32::from_black_alpha(170))
            .show(ctx, |ui| {
                ui.set_width(620.0);
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                self.header(ui, theme, &mut close);
                ui.add(egui::Separator::default().spacing(0.0));
                let row = ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    self.agent_list(ui, theme);
                    egui::Frame::new().inner_margin(egui::Margin::same(16)).show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                            self.options(ui, theme);
                        });
                    });
                });
                // Divider between the agent list and the options.
                let r = row.response.rect;
                ui.painter().vline(r.left() + LIST_WIDTH, r.y_range(), Stroke::new(1.0, theme.border.0));
                ui.add(egui::Separator::default().spacing(0.0));
                self.footer(ui, theme, &mut launch, &mut close);
            });
        if modal.should_close() {
            close = true;
        }

        // Keyboard: Up/Down pick the agent (when no text field has focus),
        // Enter launches, Esc closes.
        let typing = ctx.memory(|m| m.focused().is_some());
        ctx.input_mut(|i| {
            if !typing && i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) {
                self.agent = (self.agent + AGENTS.len() - 1) % AGENTS.len();
            }
            if !typing && i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) {
                self.agent = (self.agent + 1) % AGENTS.len();
            }
            if i.consume_key(egui::Modifiers::NONE, Key::Enter) {
                launch = true;
            }
        });

        let mut result = None;
        if launch {
            if let Ok(command) = validate_command(&self.draft()) {
                result = Some(LaunchRequest {
                    agent: self.agent(),
                    command,
                    count: self.count,
                    arrangement: self.arrangement.effective(self.count),
                });
                close = true;
            }
        }
        if close {
            *settings_changed |= self.close(result.is_some(), settings);
        }
        result
    }

    /// Close the dialog. Edited commands are saved only when the user
    /// launched; cancelling discards them. Returns whether settings changed.
    fn close(&mut self, launched: bool, settings: &mut Settings) -> bool {
        self.open = false;
        if launched {
            self.commit_drafts(settings)
        } else {
            self.drafts.clear();
            false
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, t: &Theme, close: &mut bool) {
        egui::Frame::new().inner_margin(egui::Margin { left: 16, right: 10, top: 12, bottom: 10 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(icon::ROCKET_LAUNCH).size(18.0).color(t.text.0));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(RichText::new("Launch agents").size(15.0).strong().color(t.text.0));
                    ui.label(RichText::new("Run up to 50 coding agents side by side.").small().color(t.text_faint.0));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let x = ui.add(egui::Button::new(RichText::new(icon::X).color(t.text_dim.0)).frame(false));
                    if x.on_hover_text("Close (Esc)").clicked() {
                        *close = true;
                    }
                });
            });
        });
    }

    fn agent_list(&mut self, ui: &mut egui::Ui, t: &Theme) {
        let width = LIST_WIDTH;
        ui.vertical(|ui| {
            ui.set_width(width);
            ui.add_space(8.0);
            for (i, a) in AGENTS.iter().enumerate() {
                let selected = i == self.agent;
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 44.0), Sense::click());
                let p = ui.painter();
                if selected {
                    p.rect_filled(rect.shrink2(Vec2::new(6.0, 2.0)), 6.0, t.surface_active.0);
                    p.rect_filled(
                        Rect::from_min_size(rect.min + Vec2::new(6.0, 10.0), Vec2::new(2.0, rect.height() - 20.0)),
                        1.0,
                        t.accent.0,
                    );
                } else if resp.hovered() {
                    p.rect_filled(rect.shrink2(Vec2::new(6.0, 2.0)), 6.0, t.surface.0);
                }
                let fg = if selected { t.text.0 } else { t.text_dim.0 };
                p.text(rect.left_center() + Vec2::new(20.0, 0.0), egui::Align2::LEFT_CENTER, a.icon, egui::FontId::proportional(17.0), fg);
                p.text(rect.left_center() + Vec2::new(46.0, -7.0), egui::Align2::LEFT_CENTER, a.label, egui::FontId::proportional(13.5), fg);
                let cmd = self.drafts.get(a.id).cloned().unwrap_or_else(|| a.default_command.to_string());
                let program = program_of(&cmd).to_string();
                let cmd_galley = p.layout_no_wrap(
                    crate::util::ellipsize_middle(&cmd, 20),
                    egui::FontId::monospace(10.5),
                    t.text_faint.0,
                );
                p.galley(rect.left_center() + Vec2::new(46.0, 1.0), cmd_galley, t.text_faint.0);
                // Installed status marker.
                let dot = rect.right_center() - Vec2::new(18.0, 0.0);
                let tip = match self.probe.status(&program) {
                    None => {
                        crate::theme::marker_outline(p, dot, 8.0, Color32::TRANSPARENT, Stroke::new(1.0, t.text_faint.0));
                        "Checking…".to_string()
                    }
                    Some(Some(path)) => {
                        crate::theme::marker(p, dot, 8.0, t.text.0);
                        format!("Installed: {}", path.display())
                    }
                    Some(None) => {
                        crate::theme::marker_outline(p, dot, 8.0, Color32::TRANSPARENT, Stroke::new(1.0, t.text_faint.0));
                        p.line_segment([dot - Vec2::splat(2.0), dot + Vec2::splat(2.0)], Stroke::new(1.0, t.text_faint.0));
                        format!("`{program}` was not found on PATH")
                    }
                };
                if resp.clicked() {
                    self.agent = i;
                }
                resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand);
            }
            ui.add_space(8.0);
        });
    }

    fn options(&mut self, ui: &mut egui::Ui, t: &Theme) {
        let caption = |ui: &mut egui::Ui, s: &str| {
            ui.label(RichText::new(s).size(10.5).strong().color(t.text_faint.0));
        };

        // ---- count
        caption(ui, "INSTANCES");
        ui.horizontal(|ui| {
            let step = |ui: &mut egui::Ui, glyph: &str, enabled: bool| {
                ui.add_enabled(
                    enabled,
                    egui::Button::new(RichText::new(glyph).size(14.0)).min_size(Vec2::splat(28.0)).corner_radius(crate::theme::radius::MEDIUM),
                )
                .clicked()
            };
            if step(ui, icon::MINUS, self.count > 1) {
                self.set_count(self.count - 1);
            }
            ui.add_sized(
                Vec2::new(52.0, 28.0),
                egui::Label::new(RichText::new(self.count.to_string()).size(24.0).strong().color(t.text.0)),
            );
            if step(ui, icon::PLUS, self.count < MAX_INSTANCES) {
                self.set_count(self.count + 1);
            }
            ui.add_space(6.0);
            let mut n = self.count as u32;
            ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(60.0);
            if crate::theme::slider(ui, egui::Slider::new(&mut n, 1..=MAX_INSTANCES as u32).show_value(false)).changed() {
                self.set_count(n as usize);
            }
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for q in QUICK_COUNTS {
                let on = self.count == q;
                let txt = RichText::new(q.to_string()).size(11.5).color(if on { t.bg.0 } else { t.text_dim.0 });
                let b = egui::Button::new(txt)
                    .fill(if on { t.accent.0 } else { t.surface.0 })
                    .stroke(Stroke::new(1.0, if on { t.accent.0 } else { t.border.0 }))
                    .corner_radius(crate::theme::radius::SMALL)
                    .min_size(Vec2::new(34.0, 20.0));
                if ui.add(b).clicked() {
                    self.set_count(q);
                }
            }
        });
        ui.add_space(10.0);

        // ---- arrangement
        caption(ui, "ARRANGEMENT");
        let grid_ok = self.count <= MAX_GRID;
        let effective = self.arrangement.effective(self.count);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let half = (ui.available_width() / 2.0).floor();
            let mut seg = |ui: &mut egui::Ui, a: Arrangement, glyph: &str, label: &str, enabled: bool| {
                let on = effective == a;
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(half, 30.0), if enabled { Sense::click() } else { Sense::hover() });
                let left = a == Arrangement::Grid;
                let r = crate::theme::radius::MEDIUM;
                let cr = if left {
                    egui::CornerRadius { nw: r, sw: r, ne: 0, se: 0 }
                } else {
                    egui::CornerRadius { nw: 0, sw: 0, ne: r, se: r }
                };
                let p = ui.painter();
                p.rect(rect, cr, if on { t.surface_active.0 } else { t.bg.0 }, Stroke::new(1.0, if on { t.text_faint.0 } else { t.border.0 }), egui::StrokeKind::Inside);
                let color = if !enabled { t.text_faint.0.gamma_multiply(0.6) } else if on { t.text.0 } else { t.text_dim.0 };
                p.text(rect.center(), egui::Align2::CENTER_CENTER, format!("{glyph}  {label}"), egui::FontId::proportional(12.5), color);
                if resp.clicked() {
                    self.arrangement = a;
                }
                if !enabled {
                    resp.on_hover_text(format!("A grid holds up to {MAX_GRID} panes"));
                }
            };
            seg(ui, Arrangement::Grid, icon::SQUARES_FOUR, "Grid in one tab", grid_ok);
            seg(ui, Arrangement::Tabs, icon::TABS, "One tab each", true);
        });
        ui.add_space(6.0);

        // ---- preview
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 92.0), Sense::hover());
        paint_preview(ui.painter(), rect, t, self.count, effective, &self.agent());
        ui.add_space(10.0);

        // ---- command
        caption(ui, "START COMMAND");
        let agent = self.agent();
        let mut draft = self.draft();
        ui.horizontal(|ui| {
            let reset_w = 26.0;
            let edit = egui::TextEdit::singleline(&mut draft)
                .font(egui::TextStyle::Monospace)
                .hint_text(agent.default_command)
                .desired_width(ui.available_width() - reset_w - 8.0);
            ui.add(edit);
            let is_default = draft.trim() == agent.default_command;
            let reset = ui.add_enabled(!is_default, egui::Button::new(icon::ARROW_COUNTER_CLOCKWISE).frame(false));
            if reset.on_hover_text(format!("Reset to `{}`", agent.default_command)).clicked() {
                draft = agent.default_command.to_string();
            }
        });
        let program = program_of(&draft).to_string();
        let valid = validate_command(&draft);
        self.drafts.insert(agent.id, draft);
        match valid {
            Err(e) => {
                ui.label(RichText::new(e).small().color(t.error.0));
            }
            Ok(_) => {
                let (txt, color) = match self.probe.status(&program) {
                    None => {
                        self.probe.check(vec![program.clone()], ui.ctx());
                        ("Checking…".to_string(), t.text_faint.0)
                    }
                    Some(Some(path)) => (format!("{}  {}", icon::CHECK, path.display()), t.text_dim.0),
                    Some(None) => (format!("`{program}` isn't on PATH. Shell aliases and functions still work."), t.warning.0),
                };
                ui.add(egui::Label::new(RichText::new(txt).small().color(color)).truncate());
            }
        }
        // The warning's line is always reserved so the dialog never changes
        // size (a centered modal would jump under the mouse).
        ui.add_space(4.0);
        let warning = if self.count >= WARN_AT {
            format!("{}  {} processes: agents can use a lot of memory and API quota.", icon::WARNING, self.count)
        } else {
            String::new()
        };
        ui.add_sized(
            Vec2::new(ui.available_width(), 16.0),
            egui::Label::new(RichText::new(warning).small().color(t.warning.0)).truncate(),
        );
        if self.focus_list {
            self.focus_list = false;
            ui.ctx().memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
    }

    fn footer(&mut self, ui: &mut egui::Ui, t: &Theme, launch: &mut bool, close: &mut bool) {
        egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 10)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("\u{2191}\u{2193} agent   \u{23ce} launch   esc close").small().color(t.text_faint.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let agent = self.agent();
                    let valid = validate_command(&self.draft()).is_ok();
                    let label = format!("{}   Launch {} \u{00d7} {}", icon::PLAY, self.count, agent.label);
                    let b = egui::Button::new(RichText::new(label).strong().color(t.bg.0))
                        .fill(t.accent.0)
                        .corner_radius(crate::theme::radius::MEDIUM)
                        .min_size(Vec2::new(150.0, 30.0));
                    if ui.add_enabled(valid, b).clicked() {
                        *launch = true;
                    }
                    if ui.add(egui::Button::new(RichText::new("Cancel").color(t.text_dim.0)).frame(false)).clicked() {
                        *close = true;
                    }
                });
            });
        });
    }
}

/// Miniature of what will open: the pane grid, or a strip of tabs.
fn paint_preview(p: &egui::Painter, rect: Rect, t: &Theme, count: usize, arrangement: Arrangement, agent: &Agent) {
    p.rect(rect, 6.0, t.bg.0, Stroke::new(1.0, t.border.0), egui::StrokeKind::Inside);
    let inner = rect.shrink(8.0);
    match arrangement {
        Arrangement::Grid => {
            let cols = column_counts(count);
            let gap = 3.0;
            let cw = (inner.width() - gap * (cols.len() as f32 - 1.0)) / cols.len() as f32;
            for (c, &rows) in cols.iter().enumerate() {
                let rh = (inner.height() - gap * (rows as f32 - 1.0)) / rows as f32;
                for r in 0..rows {
                    let min = inner.min + Vec2::new(c as f32 * (cw + gap), r as f32 * (rh + gap));
                    let cell = Rect::from_min_size(min, Vec2::new(cw, rh));
                    p.rect(cell, 3.0, t.surface.0, Stroke::new(1.0, t.text_faint.0), egui::StrokeKind::Inside);
                    if cell.height() > 14.0 && cell.width() > 18.0 {
                        p.text(cell.left_top() + Vec2::new(4.0, 3.0), egui::Align2::LEFT_TOP, agent.icon, egui::FontId::proportional(9.0), t.text_dim.0);
                    }
                }
            }
        }
        Arrangement::Tabs => {
            // A tab strip: as many pills as fit, then "+N".
            let pill = Vec2::new(54.0, 18.0);
            let gap = 3.0;
            let fit = (((inner.width() + gap) / (pill.x + gap)).floor() as usize).max(1);
            let shown = if count > fit { fit.saturating_sub(1).max(1) } else { count };
            let y = inner.top();
            for i in 0..shown {
                let r = Rect::from_min_size(inner.min + Vec2::new(i as f32 * (pill.x + gap), 0.0), pill);
                let first = i == 0;
                p.rect(r, 4.0, if first { t.surface_active.0 } else { t.surface.0 }, Stroke::new(1.0, t.border.0), egui::StrokeKind::Inside);
                p.text(r.center(), egui::Align2::CENTER_CENTER, format!("{} {}", agent.icon, i + 1), egui::FontId::proportional(10.0), if first { t.text.0 } else { t.text_dim.0 });
            }
            if shown < count {
                let x = inner.left() + shown as f32 * (pill.x + gap);
                p.text(egui::pos2(x + 4.0, y + pill.y / 2.0), egui::Align2::LEFT_CENTER, format!("+{}", count - shown), egui::FontId::proportional(11.0), t.text_dim.0);
            }
            // The active tab's terminal below the strip.
            let body = Rect::from_min_max(egui::pos2(inner.left(), y + pill.y + 4.0), inner.max);
            p.rect(body, 3.0, t.surface.0, Stroke::new(1.0, t.text_faint.0), egui::StrokeKind::Inside);
            p.text(
                body.center(),
                egui::Align2::CENTER_CENTER,
                format!("{count} tabs \u{00b7} {} 1 \u{2026} {} {count}", agent.label, agent.label),
                egui::FontId::proportional(11.0),
                t.text_faint.0,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_and_program() {
        assert_eq!(validate_command("  claude --resume "), Ok("claude --resume".into()));
        assert!(validate_command("   ").is_err());
        assert!(validate_command("a\nb").is_err());
        assert!(validate_command(&"x".repeat(257)).is_err());
        assert!(validate_command(&"é".repeat(256)).is_ok());
        assert_eq!(program_of("claude --resume"), "claude");
        assert_eq!(program_of("  \"my agent\" x"), "my");
        assert_eq!(program_of("'pi'"), "pi");
        assert_eq!(program_of(""), "");
    }

    #[test]
    fn titles() {
        assert_eq!(group_title(&find("pi"), 4), "Pi \u{00d7} 4");
        assert_eq!(group_title(&find("claude"), 1), "Claude");
        assert_eq!(tab_title(&find("codex"), 7, 50), "Codex 7");
        assert_eq!(tab_title(&find("codex"), 1, 1), "Codex");
        assert_eq!(find("nope").id, "claude");
    }

    #[test]
    fn grid_columns() {
        assert_eq!(column_counts(0), Vec::<usize>::new());
        assert_eq!(column_counts(1), vec![1]);
        assert_eq!(column_counts(2), vec![1, 1]);
        assert_eq!(column_counts(3), vec![2, 1]);
        assert_eq!(column_counts(4), vec![2, 2]);
        assert_eq!(column_counts(5), vec![2, 2, 1]);
        assert_eq!(column_counts(10), vec![3, 3, 2, 2]);
        assert_eq!(column_counts(16), vec![4, 4, 4, 4]);
        for n in 1..=MAX_INSTANCES {
            let cols = column_counts(n);
            assert_eq!(cols.iter().sum::<usize>(), n, "{n}");
            assert!(cols.windows(2).all(|w| w[0] >= w[1]), "fuller columns first: {n}");
            assert!(cols.iter().max().unwrap() - cols.iter().min().unwrap() <= 1, "balanced: {n}");
        }
    }

    #[test]
    fn arrangement_caps_grids() {
        assert_eq!(Arrangement::Grid.effective(16), Arrangement::Grid);
        assert_eq!(Arrangement::Grid.effective(17), Arrangement::Tabs);
        assert_eq!(Arrangement::Tabs.effective(2), Arrangement::Tabs);
    }

    #[test]
    fn count_is_clamped() {
        let mut l = Launcher::default();
        l.set_count(0);
        assert_eq!(l.count, 1);
        l.set_count(500);
        assert_eq!(l.count, MAX_INSTANCES);
    }

    #[test]
    fn drafts_store_only_valid_overrides() {
        let mut s = Settings::default();
        let mut l = Launcher {
            drafts: AGENTS.iter().map(|a| (a.id, a.default_command.to_string())).collect(),
            ..Default::default()
        };
        assert!(!l.commit_drafts(&mut s), "defaults are not stored");
        l.drafts.insert("pi", " pi --model x ".into());
        l.drafts.insert("codex", "\n".into());
        assert!(l.commit_drafts(&mut s));
        assert_eq!(s.agent_commands.get("pi").map(String::as_str), Some("pi --model x"));
        assert!(!s.agent_commands.contains_key("codex"), "invalid drafts are ignored");
        assert!(!l.commit_drafts(&mut s), "unchanged");
        l.drafts.insert("pi", "pi".into());
        assert!(l.commit_drafts(&mut s));
        assert!(s.agent_commands.is_empty(), "back to default removes the override");
        assert_eq!(command_for(&s, &find("pi")), "pi");
    }

    #[test]
    fn launcher_draws_headless() {
        // The dialog renders and responds to Enter without a window.
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let mut settings = Settings::default();
        let mut l = Launcher::default();
        l.show(&settings, &ctx);
        l.set_count(50);
        let mut changed = false;
        let mut out = None;
        for frame in 0..3 {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(1280.0, 800.0))),
                ..Default::default()
            };
            if frame == 2 {
                input.events.push(egui::Event::Key {
                    key: Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let output = ctx.run_ui(input, |ui| {
                if let Some(r) = l.ui(ui.ctx(), &theme, &mut settings, &mut changed) {
                    out = Some(r);
                }
            });
            // Nothing is rendered here, so the texture updates go unused.
            output.drop_without_applying_deltas();
        }
        let req = out.expect("Enter launches");
        assert_eq!(req.count, 50);
        assert_eq!(req.arrangement, Arrangement::Tabs, "50 never fits a grid");
        assert_eq!(req.command, "claude");
        assert!(!l.open);
    }

    #[test]
    fn cancel_discards_edited_commands() {
        let mut settings = Settings::default();
        let drafts: HashMap<&'static str, String> = AGENTS
            .iter()
            .map(|a| (a.id, if a.id == "pi" { "pi --model x".to_string() } else { a.default_command.to_string() }))
            .collect();
        let mut cancelled = Launcher { open: true, drafts: drafts.clone(), ..Launcher::default() };
        assert!(!cancelled.close(false, &mut settings), "cancel changes nothing");
        assert!(!cancelled.open);
        assert!(settings.agent_commands.is_empty());

        let mut launched = Launcher { open: true, drafts, ..Launcher::default() };
        assert!(launched.close(true, &mut settings), "launch saves the edit");
        assert_eq!(settings.agent_commands.get("pi").map(String::as_str), Some("pi --model x"));
    }

    #[test]
    fn unchecked_skips_known_pending_empty_and_duplicates() {
        let known = |p: &str| p == "done" || p == "in-flight";
        let programs = vec!["claude".into(), "".into(), "done".into(), "in-flight".into(), "claude".into(), "pi".into()];
        assert_eq!(unchecked(programs, known), vec!["claude".to_string(), "pi".to_string()]);
    }
}

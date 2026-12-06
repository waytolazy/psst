//! Coding-agent launcher ("+" → Agents): pick an agent CLI, 1–4 instances and
//! a start command; the app opens one tab split into that many terminals, each
//! running the command.

use crate::settings::Settings;
use crate::theme::Theme;
use egui::{Color32, Key, RichText, Sense, Stroke, Vec2};
use egui_phosphor::regular as icon;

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

pub const MAX_INSTANCES: usize = 4;
const MAX_COMMAND_CHARS: usize = 256;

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

/// Tab title for a launched group: "Claude" or "Claude × 2".
pub fn group_title(agent: &Agent, instances: usize) -> String {
    if instances == 1 {
        agent.label.to_string()
    } else {
        format!("{} \u{00d7} {instances}", agent.label)
    }
}

/// What the user asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchRequest {
    pub agent: Agent,
    pub command: String,
    pub instances: usize,
}

/// Result of drawing the launcher this frame.
#[derive(Debug, PartialEq, Eq)]
pub enum LauncherOutcome {
    None,
    /// Back to the "+" menu.
    Back,
    Close,
    Launch(LaunchRequest),
}

/// State of the launcher panel.
pub struct Launcher {
    agent: Agent,
    instances: usize,
    /// Command being edited for the selected agent.
    draft: String,
    focus_command: bool,
}

impl Default for Launcher {
    fn default() -> Self {
        Self { agent: AGENTS[0], instances: 2, draft: String::new(), focus_command: false }
    }
}

impl Launcher {
    /// Reset the draft from settings when the panel opens.
    pub fn open(&mut self, settings: &Settings) {
        self.draft = command_for(settings, &self.agent);
        self.focus_command = false;
    }

    /// Persist a valid edited command into `settings` (returns true if it changed).
    fn commit_draft(&self, settings: &mut Settings) -> bool {
        let Ok(cmd) = validate_command(&self.draft) else { return false };
        let new = (cmd != self.agent.default_command).then_some(cmd);
        let old = settings.agent_commands.get(self.agent.id).cloned();
        if new == old {
            return false;
        }
        match new {
            Some(c) => settings.agent_commands.insert(self.agent.id.to_string(), c),
            None => settings.agent_commands.remove(self.agent.id),
        };
        true
    }

    /// Draw the panel inside `ui` (a popup). `settings_changed` is set when a
    /// start command was saved into `settings`.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        theme: &Theme,
        settings: &mut Settings,
        settings_changed: &mut bool,
    ) -> LauncherOutcome {
        let mut outcome = LauncherOutcome::None;
        ui.set_width(320.0);
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);

        // Header.
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::new(RichText::new(icon::ARROW_LEFT).color(theme.text_dim.0)).frame(false))
                .on_hover_text("Back")
                .clicked()
            {
                outcome = LauncherOutcome::Back;
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(RichText::new("Launch agents").strong().color(theme.text.0));
                ui.label(RichText::new("One tab, up to four panes").small().color(theme.text_faint.0));
            });
        });
        ui.separator();

        // Agent grid (2 columns).
        let mut picked = None;
        egui::Grid::new("agent-grid").num_columns(2).spacing(Vec2::new(6.0, 6.0)).show(ui, |ui| {
            for (i, agent) in AGENTS.iter().enumerate() {
                let selected = agent.id == self.agent.id;
                if choice_button(ui, theme, selected, 150.0, |ui, color| {
                    ui.label(RichText::new(agent.icon).size(15.0).color(color));
                    ui.label(RichText::new(agent.label).color(color));
                })
                .clicked()
                {
                    picked = Some(*agent);
                }
                if i % 2 == 1 {
                    ui.end_row();
                }
            }
        });
        if let Some(agent) = picked {
            if agent.id != self.agent.id {
                *settings_changed |= self.commit_draft(settings);
                self.agent = agent;
                self.draft = command_for(settings, &agent);
            }
        }

        // Instances.
        ui.add_space(4.0);
        ui.label(RichText::new("Instances").small().color(theme.text_dim.0));
        ui.horizontal(|ui| {
            for n in 1..=MAX_INSTANCES {
                let selected = n == self.instances;
                if choice_button(ui, theme, selected, 71.0, |ui, color| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                    paint_pane_glyph(ui.painter(), rect, n, color);
                    ui.label(RichText::new(n.to_string()).color(color));
                })
                .clicked()
                {
                    self.instances = n;
                }
            }
        });

        // Start command.
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Start command").small().color(theme.text_dim.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let is_default = self.draft.trim() == self.agent.default_command;
                let reset = ui.add_enabled(
                    !is_default,
                    egui::Button::new(RichText::new(format!("{} Reset", icon::ARROW_COUNTER_CLOCKWISE)).small()).frame(false),
                );
                if reset.on_hover_text(format!("Reset to {}", self.agent.default_command)).clicked() {
                    self.draft = self.agent.default_command.to_string();
                    *settings_changed |= self.commit_draft(settings);
                }
            });
        });
        let validation = validate_command(&self.draft);
        let edit = ui.add(
            egui::TextEdit::singleline(&mut self.draft)
                .font(egui::TextStyle::Monospace)
                .hint_text(self.agent.default_command)
                .desired_width(f32::INFINITY),
        );
        if self.focus_command {
            edit.request_focus();
            self.focus_command = false;
        }
        if edit.lost_focus() {
            *settings_changed |= self.commit_draft(settings);
        }
        let (hint, color) = match &validation {
            Ok(_) => ("Aliases and flags are supported.", theme.text_faint.0),
            Err(e) => (*e, theme.error.0),
        };
        ui.label(RichText::new(hint).small().color(color));

        // Launch.
        let label = format!(
            "{}  Launch {} {}",
            icon::PLAY,
            self.instances,
            if self.instances == 1 { "agent" } else { "agents" }
        );
        let launch = ui.add_enabled(
            validation.is_ok(),
            egui::Button::new(RichText::new(label).color(theme.bg.0).strong())
                .fill(theme.accent.0)
                .min_size(Vec2::new(ui.available_width(), 30.0)),
        );
        let enter = ui.input(|i| i.key_pressed(Key::Enter)) && validation.is_ok();
        if launch.clicked() || enter {
            if let Ok(command) = validation {
                *settings_changed |= self.commit_draft(settings);
                outcome = LauncherOutcome::Launch(LaunchRequest { agent: self.agent, command, instances: self.instances });
            }
        }
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            outcome = LauncherOutcome::Close;
        }
        outcome
    }
}

/// A selectable rounded "chip" button with custom contents.
fn choice_button(
    ui: &mut egui::Ui,
    theme: &Theme,
    selected: bool,
    width: f32,
    contents: impl FnOnce(&mut egui::Ui, Color32),
) -> egui::Response {
    let color = if selected { theme.text.0 } else { theme.text_dim.0 };
    let (fill, stroke) = if selected {
        (theme.surface_active.0, Stroke::new(1.0, theme.text_faint.0))
    } else {
        (theme.surface.0, Stroke::new(1.0, theme.border.0))
    };
    let inner = egui::Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(9, 6))
        .show(ui, |ui| {
            ui.set_width(width - 18.0);
            ui.horizontal(|ui| contents(ui, color));
        });
    let resp = ui.interact(inner.response.rect, ui.auto_id_with(("choice", inner.response.rect.min.x as i32, inner.response.rect.min.y as i32)), Sense::click());
    if resp.hovered() && !selected {
        ui.painter().rect_stroke(inner.response.rect, 8.0, Stroke::new(1.0, theme.text_faint.0), egui::StrokeKind::Inside);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Tiny picture of the pane layout for `n` instances (matches `workspace::grid_layout`).
fn paint_pane_glyph(p: &egui::Painter, rect: egui::Rect, n: usize, color: Color32) {
    p.rect_stroke(rect, 2.0, Stroke::new(1.0, color.gamma_multiply(0.6)), egui::StrokeKind::Inside);
    let r = rect.shrink(2.5);
    let fill = color.gamma_multiply(0.85);
    let gap = 1.0;
    let (l, rr) = (
        egui::Rect::from_min_max(r.min, egui::pos2(r.center().x - gap / 2.0, r.max.y)),
        egui::Rect::from_min_max(egui::pos2(r.center().x + gap / 2.0, r.min.y), r.max),
    );
    let halves = |x: egui::Rect| {
        (
            egui::Rect::from_min_max(x.min, egui::pos2(x.max.x, x.center().y - gap / 2.0)),
            egui::Rect::from_min_max(egui::pos2(x.min.x, x.center().y + gap / 2.0), x.max),
        )
    };
    let cells: Vec<egui::Rect> = match n {
        1 => vec![r],
        2 => vec![l, rr],
        3 => {
            let (t, b) = halves(rr);
            vec![l, t, b]
        }
        _ => {
            let (a, b) = halves(l);
            let (c, d) = halves(rr);
            vec![a, b, c, d]
        }
    };
    for c in cells {
        p.rect_filled(c, 0.5, fill);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation() {
        assert_eq!(validate_command("  claude --resume "), Ok("claude --resume".into()));
        assert!(validate_command("   ").is_err());
        assert!(validate_command("a\nb").is_err());
        assert!(validate_command("a\tb").is_err());
        assert!(validate_command(&"x".repeat(257)).is_err());
        assert!(validate_command(&"é".repeat(256)).is_ok());
    }

    #[test]
    fn titles_and_lookup() {
        assert_eq!(group_title(&find("pi"), 4), "Pi \u{00d7} 4");
        assert_eq!(group_title(&find("claude"), 1), "Claude");
        assert_eq!(find("nope").id, "claude");
        let ids: Vec<_> = AGENTS.iter().map(|a| a.id).collect();
        assert_eq!(ids, ["claude", "codex", "gemini", "pi", "opencode", "grok"]);
    }

    #[test]
    fn command_overrides() {
        let mut s = Settings::default();
        assert_eq!(command_for(&s, &find("codex")), "codex");
        s.agent_commands.insert("codex".into(), "codex --full-auto".into());
        assert_eq!(command_for(&s, &find("codex")), "codex --full-auto");
        // An invalid stored value falls back to the default.
        s.agent_commands.insert("codex".into(), "\n".into());
        assert_eq!(command_for(&s, &find("codex")), "codex");
    }

    #[test]
    fn draft_commit_stores_only_overrides() {
        let mut s = Settings::default();
        let mut l = Launcher { agent: find("pi"), ..Default::default() };
        l.draft = "pi --model x".into();
        assert!(l.commit_draft(&mut s));
        assert_eq!(s.agent_commands.get("pi").map(String::as_str), Some("pi --model x"));
        assert!(!l.commit_draft(&mut s), "unchanged");
        l.draft = " pi ".into();
        assert!(l.commit_draft(&mut s));
        assert!(!s.agent_commands.contains_key("pi"), "default is not stored");
        l.draft = "".into();
        assert!(!l.commit_draft(&mut s), "invalid drafts are not stored");
    }
}

//! The "Language Servers" section: the editable server list.
//!
//! Text fields edit drafts; a server's settings are only rewritten once its
//! fields lose focus, so servers are not restarted on every keystroke with a
//! half-typed command.

use super::widgets;
use crate::settings::{LspServerConfig, LspSettings, Settings};
use crate::theme::Theme;
use egui::{Align, Layout, RichText, Stroke};
use egui_phosphor::regular as icon;

/// Split a comma/space separated list of file extensions. Leading `*` and `.`
/// are dropped (`*.rs`, `.rs` and `rs` are the same) and duplicates removed.
pub fn parse_extensions(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in text.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        let ext = part.trim_start_matches('*').trim_start_matches('.');
        if !ext.is_empty() && !out.iter().any(|e| e == ext) {
            out.push(ext.to_string());
        }
    }
    out
}

/// Inverse of [`parse_extensions`]: `rs, toml`.
pub fn format_extensions(extensions: &[String]) -> String {
    extensions.join(", ")
}

/// Split a command line into arguments. Whitespace separates arguments;
/// single or double quotes keep it. Inside double quotes `\"` and `\\` are
/// escapes; everywhere else a backslash is literal, so Windows paths can be
/// typed as they are.
pub fn parse_args(text: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some('"') if c == '\\' && matches!(chars.peek(), Some('"' | '\\')) => {
                current.extend(chars.next());
            }
            Some(q) if c == q => quote = None,
            Some(_) => current.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            None => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

/// Inverse of [`parse_args`]: arguments that need it are double-quoted.
pub fn format_args(args: &[String]) -> String {
    let quoted = |arg: &String| {
        let plain = !arg.is_empty() && !arg.contains(|c: char| c.is_whitespace() || c == '"' || c == '\'');
        if plain {
            arg.clone()
        } else {
            format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\""))
        }
    };
    args.iter().map(quoted).collect::<Vec<_>>().join(" ")
}

/// The text fields of one server, as being typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    language: String,
    extensions: String,
    command: String,
    args: String,
}

impl Draft {
    fn of(server: &LspServerConfig) -> Self {
        Self {
            language: server.language.clone(),
            extensions: format_extensions(&server.extensions),
            command: server.command.clone(),
            args: format_args(&server.args),
        }
    }

    /// Write the draft into `server`. Returns `true` if that changed it.
    fn apply(&self, server: &mut LspServerConfig) -> bool {
        let command = self.command.trim().to_string();
        let new = LspServerConfig {
            language: self.language.trim().to_string(),
            extensions: parse_extensions(&self.extensions),
            // A server without a command cannot run.
            enabled: server.enabled && !command.is_empty(),
            command,
            args: parse_args(&self.args),
        };
        let changed = new != *server;
        *server = new;
        changed
    }
}

/// Editing state of the server list.
#[derive(Default)]
pub struct LspEditor {
    drafts: Vec<Draft>,
    /// The server list the drafts were made from. When the settings differ
    /// from it (reset, external change), the drafts are rebuilt.
    seen: Vec<LspServerConfig>,
}

impl LspEditor {
    fn sync(&mut self, servers: &[LspServerConfig]) {
        if self.seen != servers || self.drafts.len() != servers.len() {
            self.drafts = servers.iter().map(Draft::of).collect();
            self.seen = servers.to_vec();
        }
    }

    /// Apply every draft now (the window is closing).
    pub fn commit(&mut self, settings: &mut Settings) {
        if self.seen == settings.lsp.servers && self.drafts.len() == self.seen.len() {
            for (draft, server) in self.drafts.iter().zip(&mut settings.lsp.servers) {
                draft.apply(server);
            }
        }
        self.drafts.clear();
        self.seen.clear();
    }

    /// Draw the section.
    pub fn ui(&mut self, ui: &mut egui::Ui, t: &Theme, settings: &mut Settings) {
        widgets::heading(
            ui,
            t,
            "Language Servers",
            "Completions, diagnostics and go-to-definition in the editor. BenchLab starts the servers \
             listed here but does not install them: each command must be on your PATH.",
        );
        widgets::switch_row(
            ui,
            t,
            "Enable language servers",
            "Start a server when a file with a matching extension is opened.",
            &mut settings.lsp.enabled,
        );
        widgets::divider(ui, t);

        self.sync(&settings.lsp.servers);
        let mut remove = None;
        for (index, (server, draft)) in settings.lsp.servers.iter_mut().zip(&mut self.drafts).enumerate() {
            let editing = server_card(ui, t, index, server, draft, &mut remove);
            if !editing {
                draft.apply(server);
                // Show the normalized form ("*.rs" became "rs").
                *draft = Draft::of(server);
            }
            ui.add_space(8.0);
        }
        // Edits to the list itself invalidate the drafts; applying a draft does not.
        let mut list_replaced = false;
        if let Some(index) = remove {
            settings.lsp.servers.remove(index);
            list_replaced = true;
        }

        ui.horizontal(|ui| {
            if ui.button(format!("{}  Add server", icon::PLUS)).clicked() {
                settings.lsp.servers.push(LspServerConfig {
                    language: String::new(),
                    extensions: Vec::new(),
                    command: String::new(),
                    args: Vec::new(),
                    enabled: false,
                });
                list_replaced = true;
            }
            let defaults = LspSettings::default().servers;
            let reset = egui::Button::new("Reset to defaults");
            if ui.add_enabled(settings.lsp.servers != defaults, reset).clicked() {
                settings.lsp.servers = defaults;
                list_replaced = true;
            }
        });
        if list_replaced {
            self.drafts = settings.lsp.servers.iter().map(Draft::of).collect();
        }
        self.seen.clone_from(&settings.lsp.servers);
    }
}

/// One server. Returns `true` while one of its text fields has focus.
fn server_card(
    ui: &mut egui::Ui,
    t: &Theme,
    index: usize,
    server: &mut LspServerConfig,
    draft: &mut Draft,
    remove: &mut Option<usize>,
) -> bool {
    const LABEL_WIDTH: f32 = 84.0;
    let mut editing = false;
    egui::Frame::new().stroke(Stroke::new(1.0, t.border.0)).corner_radius(6).inner_margin(10).show(ui, |ui| {
        ui.push_id(("lsp-server", index), |ui| {
            ui.set_width(ui.available_width());
            let mut field = |ui: &mut egui::Ui, label: &str, text: &mut String, hint: &str, mono: bool| {
                ui.horizontal(|ui| {
                    let size = egui::vec2(LABEL_WIDTH, ui.spacing().interact_size.y);
                    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                    let font = egui::TextStyle::Body.resolve(ui.style());
                    ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, label, font, t.text_dim.0);
                    let mut edit = egui::TextEdit::singleline(text).hint_text(hint).desired_width(f32::INFINITY);
                    if mono {
                        edit = edit.font(egui::TextStyle::Monospace);
                    }
                    editing |= ui.add(edit).has_focus();
                });
            };

            ui.horizontal(|ui| {
                let can_run = !draft.command.trim().is_empty();
                ui.add_enabled_ui(can_run, |ui| widgets::switch(ui, t, &mut server.enabled))
                    .response
                    .on_disabled_hover_text("Set a command first");
                let title = if draft.language.trim().is_empty() { "New server" } else { draft.language.trim() };
                ui.label(RichText::new(title).color(if server.enabled { t.text.0 } else { t.text_dim.0 }));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let trash = egui::Button::new(RichText::new(icon::TRASH).color(t.text_dim.0)).frame_when_inactive(false);
                    if ui.add(trash).on_hover_text("Remove this server").clicked() {
                        *remove = Some(index);
                    }
                });
            });
            ui.add_space(4.0);
            field(ui, "Language", &mut draft.language, "LSP language id, e.g. rust", false);
            field(ui, "Extensions", &mut draft.extensions, "rs, toml", false);
            field(ui, "Command", &mut draft.command, "rust-analyzer", true);
            field(ui, "Arguments", &mut draft.args, "--stdio", true);
        });
    });
    editing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|i| i.to_string()).collect()
    }

    #[test]
    fn extensions_parse_and_format() {
        assert_eq!(parse_extensions("rs"), s(&["rs"]));
        assert_eq!(parse_extensions("ts, tsx,js ,  jsx"), s(&["ts", "tsx", "js", "jsx"]));
        assert_eq!(parse_extensions(".rs *.toml  **.md"), s(&["rs", "toml", "md"]));
        assert_eq!(parse_extensions("c;h\tcpp\nhpp"), s(&["c", "h", "cpp", "hpp"]));
        assert_eq!(parse_extensions("rs, rs, .rs"), s(&["rs"]), "duplicates collapse");
        assert_eq!(parse_extensions("tar.gz"), s(&["tar.gz"]), "inner dots are kept");
        assert_eq!(parse_extensions(""), s(&[]));
        assert_eq!(parse_extensions(" , ,, . * "), s(&[]));
        assert_eq!(parse_extensions("ß, 日本"), s(&["ß", "日本"]));
        assert_eq!(format_extensions(&s(&["ts", "tsx"])), "ts, tsx");
        assert_eq!(format_extensions(&[]), "");
        // Typing a trailing separator does not change the parsed value.
        assert_eq!(parse_extensions("rs, "), parse_extensions("rs"));
    }

    #[test]
    fn args_split_on_whitespace_and_respect_quotes() {
        assert_eq!(parse_args("--stdio"), s(&["--stdio"]));
        assert_eq!(parse_args("  --a   --b\t--c  "), s(&["--a", "--b", "--c"]));
        assert_eq!(parse_args(""), s(&[]));
        assert_eq!(parse_args("   "), s(&[]));
        assert_eq!(parse_args("--name \"two words\" tail"), s(&["--name", "two words", "tail"]));
        assert_eq!(parse_args("--name 'two words'"), s(&["--name", "two words"]));
        assert_eq!(parse_args("--x=\"a b\"c"), s(&["--x=a bc"]), "quotes can join with plain text");
        assert_eq!(parse_args("\"\" ''"), s(&["", ""]), "empty quoted arguments survive");
        assert_eq!(parse_args("\"say \\\"hi\\\"\""), s(&["say \"hi\""]));
        assert_eq!(parse_args("'it''s'"), s(&["its"]));
        assert_eq!(parse_args("\"it's\""), s(&["it's"]));
        // Backslashes are literal outside double quotes (Windows paths).
        assert_eq!(parse_args("--log C:\\Temp\\lsp.log"), s(&["--log", "C:\\Temp\\lsp.log"]));
        assert_eq!(parse_args("'C:\\Program Files\\x'"), s(&["C:\\Program Files\\x"]));
        assert_eq!(parse_args("\"C:\\\\Program Files\\\\x\""), s(&["C:\\Program Files\\x"]));
        assert_eq!(parse_args("\"C:\\Program Files\\x\""), s(&["C:\\Program Files\\x"]), "lone backslash stays");
        // An unterminated quote takes the rest.
        assert_eq!(parse_args("--a \"b c"), s(&["--a", "b c"]));
        assert_eq!(parse_args("ünï \"cö dé\""), s(&["ünï", "cö dé"]));
    }

    #[test]
    fn args_roundtrip() {
        let cases: Vec<Vec<String>> = vec![
            s(&[]),
            s(&["--stdio"]),
            s(&["--a", "--b=c"]),
            s(&["two words", "tail"]),
            s(&[""]),
            s(&["", "x", ""]),
            s(&["say \"hi\""]),
            s(&["it's"]),
            s(&["C:\\Temp\\lsp.log"]),
            s(&["C:\\Program Files\\x\\"]),
            s(&["tab\there"]),
            s(&["a\\\"b c"]),
            s(&["日本 語", "ü"]),
            s(&["\\", "\\\\", "\"", "'"]),
        ];
        for args in cases {
            let text = format_args(&args);
            assert_eq!(parse_args(&text), args, "via {text:?}");
        }
        assert_eq!(format_args(&s(&["--stdio"])), "--stdio");
        assert_eq!(format_args(&s(&["a b", "c"])), "\"a b\" c");
        assert_eq!(format_args(&s(&["C:\\x"])), "C:\\x", "plain backslashes are not escaped");
    }

    fn server() -> LspServerConfig {
        LspServerConfig {
            language: "rust".into(),
            extensions: s(&["rs"]),
            command: "rust-analyzer".into(),
            args: s(&[]),
            enabled: true,
        }
    }

    #[test]
    fn draft_roundtrip_changes_nothing() {
        for original in LspSettings::default().servers {
            let mut server = original.clone();
            assert!(!Draft::of(&server).apply(&mut server));
            assert_eq!(server, original);
        }
    }

    #[test]
    fn draft_apply_normalizes_input() {
        let mut srv = server();
        let draft = Draft {
            language: "  typescript ".into(),
            extensions: "*.ts, .tsx,ts".into(),
            command: "  typescript-language-server ".into(),
            args: "--stdio  --log \"my file.log\"".into(),
        };
        assert!(draft.apply(&mut srv));
        assert_eq!(srv.language, "typescript");
        assert_eq!(srv.extensions, s(&["ts", "tsx"]));
        assert_eq!(srv.command, "typescript-language-server");
        assert_eq!(srv.args, s(&["--stdio", "--log", "my file.log"]));
        assert!(srv.enabled);
        assert_eq!(Draft::of(&srv).extensions, "ts, tsx");
        assert_eq!(Draft::of(&srv).args, "--stdio --log \"my file.log\"");
    }

    #[test]
    fn a_server_without_a_command_is_disabled() {
        let mut srv = server();
        let mut draft = Draft::of(&srv);
        draft.command = "   ".into();
        assert!(draft.apply(&mut srv));
        assert_eq!(srv.command, "");
        assert!(!srv.enabled);
    }

    #[test]
    fn editor_rebuilds_drafts_when_the_list_changes_elsewhere() {
        let mut settings = Settings::default();
        let mut editor = LspEditor::default();
        editor.sync(&settings.lsp.servers);
        assert_eq!(editor.drafts.len(), settings.lsp.servers.len());
        editor.drafts[0].command = "half-typed".into();

        // Same list: the in-progress draft is kept.
        editor.sync(&settings.lsp.servers);
        assert_eq!(editor.drafts[0].command, "half-typed");

        // List replaced behind the editor's back: drafts follow the settings.
        settings.lsp.servers.remove(0);
        editor.sync(&settings.lsp.servers);
        assert_eq!(editor.drafts.len(), settings.lsp.servers.len());
        assert_eq!(editor.drafts[0], Draft::of(&settings.lsp.servers[0]));
    }

    #[test]
    fn commit_applies_pending_drafts_once() {
        let mut settings = Settings::default();
        let mut editor = LspEditor::default();
        editor.sync(&settings.lsp.servers);
        editor.drafts[0].command = "ra-multiplex".into();
        editor.commit(&mut settings);
        assert_eq!(settings.lsp.servers[0].command, "ra-multiplex");

        // Nothing pending: committing again (or with stale drafts) is a no-op.
        let snapshot = settings.clone();
        editor.commit(&mut settings);
        assert_eq!(settings, snapshot);

        editor.sync(&settings.lsp.servers);
        editor.drafts[0].command = "stale".into();
        settings.lsp.servers.pop();
        let snapshot = settings.clone();
        editor.commit(&mut settings);
        assert_eq!(settings, snapshot, "drafts for a different list are discarded");
    }
}

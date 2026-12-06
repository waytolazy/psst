//! Web preview pane (native child webview on macOS/Windows via wry; elsewhere
//! falls back to opening the system browser). OWNER: preview agent.

use crate::bus::{Ctx, PaneState, PaneView};

pub struct PreviewPane {
    url: String,
}

impl PreviewPane {
    pub fn new(url: &str) -> Self {
        Self { url: url.to_string() }
    }
}

impl PaneView for PreviewPane {
    fn title(&self) -> String {
        self.url.clone()
    }
    fn icon(&self) -> &'static str {
        egui_phosphor::regular::GLOBE
    }
    fn ui(&mut self, ui: &mut egui::Ui, _ctx: &mut Ctx, _active: bool) -> bool {
        ui.label(&self.url);
        false
    }
    fn state(&self) -> Option<PaneState> {
        Some(PaneState::Preview { url: self.url.clone() })
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

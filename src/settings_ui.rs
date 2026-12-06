//! Settings window + theme editor. OWNER: settings agent.

use crate::settings::Settings;
use crate::theme::Theme;

/// What changed this frame, so the app can react.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsChanged {
    pub any: bool,
    pub theme: bool,
    pub fonts: bool,
    pub lsp: bool,
}

/// User themes live in `config_dir()/themes/*.toml`.
#[derive(Default)]
pub struct ThemeStore {
    pub user: Vec<Theme>,
}

impl ThemeStore {
    pub fn load() -> Self {
        Self::default()
    }
    /// Presets + user themes.
    pub fn all(&self) -> Vec<Theme> {
        let mut v = Theme::presets();
        v.extend(self.user.iter().cloned());
        v
    }
    pub fn get(&self, name: &str) -> Theme {
        self.all().into_iter().find(|t| t.name == name).unwrap_or_default()
    }
}

#[derive(Default)]
pub struct SettingsWindow {
    pub open: bool,
}

impl SettingsWindow {
    /// Draw the settings window (if open). Saves settings when changed.
    pub fn ui(
        &mut self,
        ctx: &egui::Context,
        settings: &mut Settings,
        themes: &mut ThemeStore,
    ) -> SettingsChanged {
        let _ = (ctx, settings, themes);
        SettingsChanged::default()
    }
}

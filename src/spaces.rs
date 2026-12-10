//! Spaces: named workspaces (root dir + tabs + split layouts) persisted across
//! launches in `config_dir()/spaces.json`.

use crate::settings::{config_dir, write_atomic};
use crate::workspace::TabState;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SpaceState {
    pub name: String,
    pub root: PathBuf,
    #[serde(default)]
    pub tabs: Vec<TabState>,
    #[serde(default)]
    pub active_tab: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct SpacesFile {
    pub spaces: Vec<SpaceState>,
    #[serde(default)]
    pub active: usize,
}

impl SpacesFile {
    pub fn path() -> PathBuf {
        config_dir().join("spaces.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(s) = std::fs::read_to_string(path) else { return Self::default() };
        match serde_json::from_str::<SpacesFile>(&s) {
            Ok(mut f) => {
                f.active = f.active.min(f.spaces.len().saturating_sub(1));
                f
            }
            Err(e) => {
                log::warn!("invalid spaces file: {e}");
                // Keep the original: the next save replaces spaces.json.
                let _ = std::fs::copy(path, path.with_extension("json.bak"));
                Self::default()
            }
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> anyhow::Result<()> {
        write_atomic(path, serde_json::to_string_pretty(self)?.as_bytes())?;
        Ok(())
    }
}

/// Default space name for a root directory.
pub fn name_for(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| root.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::PaneState;
    use crate::workspace::NodeState;

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("spaces.json");
        let f = SpacesFile {
            spaces: vec![SpaceState {
                name: "x".into(),
                root: "/tmp".into(),
                tabs: vec![TabState {
                    root: NodeState::Leaf { pane: PaneState::Terminal { cwd: None, profile: None } },
                    active_leaf: 0,
                }],
                active_tab: 0,
            }],
            active: 5,
        };
        f.save_to(&p).unwrap();
        let back = SpacesFile::load_from(&p);
        assert_eq!(back.active, 0);
        assert_eq!(back.spaces, f.spaces);
        std::fs::write(&p, "garbage").unwrap();
        assert_eq!(SpacesFile::load_from(&p), SpacesFile::default());
        assert_eq!(std::fs::read_to_string(dir.path().join("spaces.json.bak")).unwrap(), "garbage");
    }

    #[test]
    fn names() {
        assert_eq!(name_for(Path::new("/home/me/proj")), "proj");
    }
}

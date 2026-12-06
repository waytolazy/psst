//! The keyboard shortcut reference shown in the settings window.
//!
//! App shortcuts mirror `app.rs::shortcuts`. They differ per platform: on
//! macOS the primary modifier is Cmd; elsewhere it is Ctrl+Shift, so plain
//! Ctrl+letter still reaches the shell.

/// A titled list of `(action, keys)` rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutGroup {
    pub title: &'static str,
    pub rows: Vec<(&'static str, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mod {
    Ctrl,
    Alt,
    Shift,
    Cmd,
}

/// Format a key combination the way the platform writes it: `⇧⌘P` on macOS,
/// `Ctrl+Shift+P` elsewhere.
fn combo(mac: bool, mods: &[Mod], key: &str) -> String {
    // Fixed order regardless of how the caller listed them.
    let order = [Mod::Ctrl, Mod::Alt, Mod::Shift, Mod::Cmd];
    let mut out = String::new();
    for m in order.into_iter().filter(|m| mods.contains(m)) {
        out.push_str(match (mac, m) {
            (true, Mod::Ctrl) => "⌃",
            (true, Mod::Alt) => "⌥",
            (true, Mod::Shift) => "⇧",
            (true, Mod::Cmd) => "⌘",
            (false, Mod::Ctrl) => "Ctrl+",
            (false, Mod::Alt) => "Alt+",
            (false, Mod::Shift) => "Shift+",
            // There is no Cmd key off macOS; callers never ask for it.
            (false, Mod::Cmd) => "Super+",
        });
    }
    out.push_str(key);
    out
}

/// The app's primary shortcut: Cmd+key on macOS, Ctrl+Shift+key elsewhere.
fn primary(mac: bool, key: &str) -> String {
    if mac {
        combo(mac, &[Mod::Cmd], key)
    } else {
        combo(mac, &[Mod::Ctrl, Mod::Shift], key)
    }
}

/// In-widget shortcut: Cmd+key on macOS, Ctrl+key elsewhere.
fn command(mac: bool, key: &str) -> String {
    combo(mac, &[if mac { Mod::Cmd } else { Mod::Ctrl }], key)
}

/// Either of two alternatives.
fn either(a: String, b: String) -> String {
    format!("{a}  /  {b}")
}

/// All shortcut groups, labelled for macOS (`mac`) or for Windows/Linux.
pub fn reference(mac: bool) -> Vec<ShortcutGroup> {
    use Mod::{Alt, Cmd, Ctrl, Shift};
    // Where the two platform families use different keys, not just modifiers.
    let pick = |mac_keys: String, other_keys: String| if mac { mac_keys } else { other_keys };
    let ctrl_tab = combo(mac, &[Ctrl], "Tab");
    let ctrl_shift_tab = combo(mac, &[Ctrl, Shift], "Tab");

    vec![
        ShortcutGroup {
            title: "General",
            rows: vec![
                ("Command palette", pick(combo(mac, &[Shift, Cmd], "P"), combo(mac, &[Ctrl, Shift], "P"))),
                ("Go to file", pick(primary(mac, "P"), primary(mac, "O"))),
                ("Settings", command(mac, ",")),
                ("Open folder", pick(primary(mac, "O"), primary(mac, "K"))),
                ("Quit", primary(mac, "Q")),
            ],
        },
        ShortcutGroup {
            title: "Tabs and panes",
            rows: vec![
                ("New terminal tab", primary(mac, "T")),
                ("Close pane", primary(mac, "W")),
                ("Split right", primary(mac, "D")),
                ("Split down", pick(combo(mac, &[Shift, Cmd], "D"), primary(mac, "E"))),
                ("Toggle pane zoom", primary(mac, "Enter")),
                (
                    "Focus pane in a direction",
                    pick(combo(mac, &[Alt, Cmd], "Arrows"), combo(mac, &[Ctrl, Alt], "Arrows")),
                ),
                ("Next tab", pick(either(ctrl_tab.clone(), combo(mac, &[Shift, Cmd], "]")), ctrl_tab)),
                (
                    "Previous tab",
                    pick(either(ctrl_shift_tab.clone(), combo(mac, &[Shift, Cmd], "[")), ctrl_shift_tab),
                ),
                ("Go to tab 1–8", pick(combo(mac, &[Cmd], "1–8"), combo(mac, &[Alt], "1–8"))),
                ("Go to last tab", pick(combo(mac, &[Cmd], "9"), combo(mac, &[Alt], "9"))),
            ],
        },
        ShortcutGroup {
            title: "Sidebar",
            rows: vec![
                ("Toggle sidebar", primary(mac, "B")),
                ("Explorer", pick(combo(mac, &[Shift, Cmd], "E"), primary(mac, "1"))),
                ("Source control", pick(combo(mac, &[Shift, Cmd], "G"), primary(mac, "G"))),
                ("Git history", pick(combo(mac, &[Shift, Cmd], "H"), primary(mac, "H"))),
            ],
        },
        ShortcutGroup {
            title: "Terminal",
            rows: vec![
                ("Copy selection", pick(command(mac, "C"), combo(mac, &[Ctrl, Shift], "C"))),
                ("Paste", pick(command(mac, "V"), combo(mac, &[Ctrl, Shift], "V"))),
                ("Interrupt the running command", combo(mac, &[Ctrl], "C")),
            ],
        },
        ShortcutGroup {
            title: "Editor",
            rows: vec![
                ("Save", command(mac, "S")),
                ("Find", command(mac, "F")),
                ("Undo", command(mac, "Z")),
                ("Redo", pick(combo(mac, &[Shift, Cmd], "Z"), combo(mac, &[Ctrl, Shift], "Z"))),
                ("Copy  /  Cut  /  Paste", format!("{}  {}  {}", command(mac, "C"), command(mac, "X"), command(mac, "V"))),
                ("Select all", command(mac, "A")),
            ],
        },
        ShortcutGroup {
            title: "Web preview",
            rows: vec![
                ("Reload", either(command(mac, "R"), "F5".to_string())),
                ("Focus the address bar", command(mac, "L")),
            ],
        },
        ShortcutGroup { title: "Settings", rows: vec![("Close this window", "Esc".to_string())] },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(groups: &[ShortcutGroup], action: &str) -> String {
        groups
            .iter()
            .flat_map(|g| &g.rows)
            .find(|(a, _)| *a == action)
            .map(|(_, k)| k.clone())
            .unwrap_or_else(|| panic!("no shortcut row for {action:?}"))
    }

    #[test]
    fn combos_use_platform_notation() {
        assert_eq!(combo(true, &[Mod::Cmd], "T"), "⌘T");
        assert_eq!(combo(true, &[Mod::Cmd, Mod::Shift], "P"), "⇧⌘P", "order is fixed");
        assert_eq!(combo(true, &[Mod::Cmd, Mod::Alt, Mod::Ctrl, Mod::Shift], "X"), "⌃⌥⇧⌘X");
        assert_eq!(combo(false, &[Mod::Shift, Mod::Ctrl], "T"), "Ctrl+Shift+T");
        assert_eq!(combo(false, &[Mod::Alt], "1–8"), "Alt+1–8");
        assert_eq!(combo(false, &[], "F5"), "F5");
    }

    #[test]
    fn macos_labels_match_the_app() {
        let g = reference(true);
        assert_eq!(keys(&g, "Command palette"), "⇧⌘P");
        assert_eq!(keys(&g, "Go to file"), "⌘P");
        assert_eq!(keys(&g, "Settings"), "⌘,");
        assert_eq!(keys(&g, "Open folder"), "⌘O");
        assert_eq!(keys(&g, "Quit"), "⌘Q");
        assert_eq!(keys(&g, "New terminal tab"), "⌘T");
        assert_eq!(keys(&g, "Close pane"), "⌘W");
        assert_eq!(keys(&g, "Split right"), "⌘D");
        assert_eq!(keys(&g, "Split down"), "⇧⌘D");
        assert_eq!(keys(&g, "Toggle pane zoom"), "⌘Enter");
        assert_eq!(keys(&g, "Focus pane in a direction"), "⌥⌘Arrows");
        assert_eq!(keys(&g, "Next tab"), "⌃Tab  /  ⇧⌘]");
        assert_eq!(keys(&g, "Previous tab"), "⌃⇧Tab  /  ⇧⌘[");
        assert_eq!(keys(&g, "Go to tab 1–8"), "⌘1–8");
        assert_eq!(keys(&g, "Go to last tab"), "⌘9");
        assert_eq!(keys(&g, "Toggle sidebar"), "⌘B");
        assert_eq!(keys(&g, "Explorer"), "⇧⌘E");
        assert_eq!(keys(&g, "Source control"), "⇧⌘G");
        assert_eq!(keys(&g, "Git history"), "⇧⌘H");
        assert_eq!(keys(&g, "Reload"), "⌘R  /  F5");
        assert_eq!(keys(&g, "Save"), "⌘S");
    }

    #[test]
    fn windows_and_linux_labels_match_the_app() {
        let g = reference(false);
        assert_eq!(keys(&g, "Command palette"), "Ctrl+Shift+P");
        assert_eq!(keys(&g, "Go to file"), "Ctrl+Shift+O");
        assert_eq!(keys(&g, "Settings"), "Ctrl+,");
        assert_eq!(keys(&g, "Open folder"), "Ctrl+Shift+K");
        assert_eq!(keys(&g, "Quit"), "Ctrl+Shift+Q");
        assert_eq!(keys(&g, "New terminal tab"), "Ctrl+Shift+T");
        assert_eq!(keys(&g, "Close pane"), "Ctrl+Shift+W");
        assert_eq!(keys(&g, "Split right"), "Ctrl+Shift+D");
        assert_eq!(keys(&g, "Split down"), "Ctrl+Shift+E");
        assert_eq!(keys(&g, "Toggle pane zoom"), "Ctrl+Shift+Enter");
        assert_eq!(keys(&g, "Focus pane in a direction"), "Ctrl+Alt+Arrows");
        assert_eq!(keys(&g, "Next tab"), "Ctrl+Tab");
        assert_eq!(keys(&g, "Previous tab"), "Ctrl+Shift+Tab");
        assert_eq!(keys(&g, "Go to tab 1–8"), "Alt+1–8");
        assert_eq!(keys(&g, "Go to last tab"), "Alt+9");
        assert_eq!(keys(&g, "Toggle sidebar"), "Ctrl+Shift+B");
        assert_eq!(keys(&g, "Explorer"), "Ctrl+Shift+1");
        assert_eq!(keys(&g, "Source control"), "Ctrl+Shift+G");
        assert_eq!(keys(&g, "Git history"), "Ctrl+Shift+H");
        assert_eq!(keys(&g, "Reload"), "Ctrl+R  /  F5");
        assert_eq!(keys(&g, "Focus the address bar"), "Ctrl+L");
        assert_eq!(keys(&g, "Copy selection"), "Ctrl+Shift+C");
    }

    #[test]
    fn same_actions_on_every_platform_and_no_blanks() {
        let (mac, other) = (reference(true), reference(false));
        assert_eq!(mac.len(), other.len());
        for (m, o) in mac.iter().zip(&other) {
            assert_eq!(m.title, o.title);
            let actions = |g: &ShortcutGroup| g.rows.iter().map(|r| r.0).collect::<Vec<_>>();
            assert_eq!(actions(m), actions(o));
            assert!(!m.rows.is_empty());
        }
        for g in mac.iter().chain(&other) {
            for (action, keys) in &g.rows {
                assert!(!action.trim().is_empty() && !keys.trim().is_empty());
            }
        }
        // Nothing off macOS mentions a Cmd/Super key, nothing on macOS says "Ctrl+".
        assert!(other.iter().flat_map(|g| &g.rows).all(|(_, k)| !k.contains("Super") && !k.contains('⌘')));
        assert!(mac.iter().flat_map(|g| &g.rows).all(|(_, k)| !k.contains("Ctrl+")));
    }
}

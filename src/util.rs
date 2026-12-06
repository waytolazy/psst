//! Small shared helpers.

use std::ffi::OsStr;
use std::process::Command;

/// `std::process::Command` that never flashes a console window on Windows.
/// ALWAYS use this (not `Command::new`) for background processes (git, LSP, …).
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// Shorten long strings for display: "abc…xyz".
pub fn ellipsize_middle(s: &str, max_chars: usize) -> String {
    let n = s.chars().count();
    if n <= max_chars || max_chars < 3 {
        return s.to_string();
    }
    let keep = max_chars - 1;
    let head = keep / 2;
    let tail = keep - head;
    let h: String = s.chars().take(head).collect();
    let t: String = s.chars().skip(n - tail).collect();
    format!("{h}…{t}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn ellipsize() {
        assert_eq!(super::ellipsize_middle("abcdef", 10), "abcdef");
        assert_eq!(super::ellipsize_middle("abcdefghij", 5), "ab…ij");
        assert_eq!(super::ellipsize_middle("ééééééé", 4), "é…éé");
    }
}

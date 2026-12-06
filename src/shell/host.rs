//! This machine's host name, used to tell local working-directory reports
//! (`file://this-host/path`) from ones printed by a shell on another machine
//! over ssh, whose paths mean nothing locally.

use parking_lot::Mutex;
use std::sync::OnceLock;

/// The set of host names that refer to this machine.
#[derive(Debug, Default)]
pub(crate) struct LocalHosts {
    /// Lower-cased names.
    names: Vec<String>,
}

impl LocalHosts {
    pub(crate) fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let names = names
            .into_iter()
            .map(|n| n.trim().to_lowercase())
            .filter(|n| !n.is_empty())
            .collect();
        Self { names }
    }

    /// Whether `host` names the machine this process runs on.
    ///
    /// The machine's names are cached. Because a host name can change while
    /// the app runs (macOS renames itself when it moves between networks), an
    /// unknown name triggers one fresh look at the current host name; names
    /// seen earlier stay valid for the shells that were started under them.
    pub(crate) fn system_contains(host: &str) -> bool {
        static SYSTEM: OnceLock<Mutex<LocalHosts>> = OnceLock::new();
        let system = SYSTEM.get_or_init(|| {
            let mut names = vec![local_hostname()];
            // Windows shells report the NetBIOS name, which can differ from
            // the DNS host name (upper case, truncated to 15 characters).
            names.extend(std::env::var("COMPUTERNAME").ok());
            Mutex::new(LocalHosts::new(names.iter().map(String::as_str)))
        });
        let mut hosts = system.lock();
        if hosts.contains(host) {
            return true;
        }
        let current = local_hostname().to_lowercase();
        if current.is_empty() || hosts.names.contains(&current) {
            return false;
        }
        hosts.names.push(current);
        hosts.contains(host)
    }

    /// Whether `host` (the authority of a `file://` URL) is this machine.
    /// An empty host and `localhost` always are. Names are compared without
    /// case, and a short name matches its fully qualified form
    /// (`mac` = `mac.local`), since shells differ in which one they report.
    pub(crate) fn contains(&self, host: &str) -> bool {
        let host = host.trim().to_lowercase();
        if host.is_empty() || host == "localhost" {
            return true;
        }
        let short = |name: &str| name.split('.').next().unwrap_or_default().to_string();
        self.names
            .iter()
            .any(|name| *name == host || short(name) == short(&host))
    }
}

/// This machine's host name (empty if it can't be determined).
pub(crate) fn local_hostname() -> String {
    gethostname::gethostname()
        .to_string_lossy()
        .trim()
        .to_string()
}

/// `name` if it is safe to embed verbatim in a `file://` URL authority (and in
/// a cmd.exe `PROMPT`), otherwise an empty host, which every consumer treats
/// as "this machine".
pub(crate) fn url_safe_host(name: &str) -> &str {
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if ok {
        name
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching() {
        let hosts = LocalHosts::new(["Mac.local", "", "  WORKPC "]);
        for local in [
            "",
            "localhost",
            "LOCALHOST",
            "mac.local",
            "MAC.LOCAL",
            "mac",
            "Mac",
            "workpc",
            "workpc.corp.example",
        ] {
            assert!(hosts.contains(local), "{local:?} should be local");
        }
        for remote in ["other", "mac2", "ma", "other.local", "local", "example.com"] {
            assert!(!hosts.contains(remote), "{remote:?} should be remote");
        }
        let none = LocalHosts::default();
        assert!(none.contains(""));
        assert!(none.contains("localhost"));
        assert!(!none.contains("anything"));
    }

    #[test]
    fn system_names_include_the_hostname() {
        assert!(LocalHosts::system_contains(&local_hostname()));
        assert!(LocalHosts::system_contains("localhost"));
        assert!(LocalHosts::system_contains(""));
        assert!(!LocalHosts::system_contains("no-such-host.invalid"));
    }

    #[test]
    fn url_safe() {
        assert_eq!(url_safe_host("my-pc.local"), "my-pc.local");
        assert_eq!(url_safe_host("DESKTOP_1"), "DESKTOP_1");
        assert_eq!(url_safe_host(""), "");
        assert_eq!(url_safe_host("bad host"), "");
        assert_eq!(url_safe_host("a$b"), "");
        assert_eq!(url_safe_host("a/b"), "");
        assert_eq!(url_safe_host("höst"), "");
    }
}

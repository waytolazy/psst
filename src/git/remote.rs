//! Remotes: web URLs for commits, and push/pull argument selection.

/// Hosting service flavor, which decides the commit URL layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    GitHub,
    GitLab,
    Bitbucket,
    Azure,
    /// Gitea, Forgejo, Codeberg, Gogs, GitHub Enterprise, …: `/commit/<sha>`.
    Generic,
}

/// A remote resolved to a browsable web repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebRepo {
    pub host: Host,
    /// `https://host/owner/repo` (for Azure: `https://dev.azure.com/org/project/_git/repo`).
    pub base: String,
}

impl WebRepo {
    /// Web URL of a commit.
    pub fn commit_url(&self, sha: &str) -> String {
        match self.host {
            Host::GitLab => format!("{}/-/commit/{sha}", self.base),
            Host::Bitbucket => format!("{}/commits/{sha}", self.base),
            Host::GitHub | Host::Azure | Host::Generic => format!("{}/commit/{sha}", self.base),
        }
    }
}

/// Split a remote URL into (scheme, host, path). Supports
/// `https://user:pw@host:port/path`, `ssh://git@host:port/path`,
/// `git://host/path` and scp-like `git@host:path`.
fn split_url(url: &str) -> Option<(String, String, String)> {
    let url = url.trim();
    if let Some((scheme, rest)) = url.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(scheme.as_str(), "http" | "https" | "ssh" | "git" | "git+ssh" | "ssh+git") {
            return None;
        }
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        // Web (http/https) ports are part of the web address; ssh/git ports aren't.
        let host = if scheme.starts_with("http") { host_port } else { strip_port(host_port) };
        if host.is_empty() || host.starts_with(':') {
            return None;
        }
        return Some((scheme, host.to_ascii_lowercase(), path.to_string()));
    }
    // scp-like: [user@]host:path — but not a Windows drive (`C:\x`) or local path.
    let (left, path) = url.split_once(':')?;
    if left.contains('/') || left.contains('\\') || path.starts_with('\\') {
        return None;
    }
    let host = left.rsplit_once('@').map_or(left, |(_, h)| h);
    if host.len() <= 1 {
        return None; // drive letter
    }
    Some(("ssh".into(), host.to_ascii_lowercase(), path.trim_start_matches('/').to_string()))
}

fn strip_port(host_port: &str) -> &str {
    if host_port.starts_with('[') {
        // IPv6 literal
        return host_port.split(']').next().map_or(host_port, |h| h.trim_start_matches('['));
    }
    host_port.split(':').next().unwrap_or(host_port)
}

/// Resolve a remote URL to its web repository, if it's a recognizable host.
pub fn web_repo(url: &str) -> Option<WebRepo> {
    let (scheme, host, path) = split_url(url)?;
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path).trim_end_matches('/');
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    // Azure DevOps (several historical URL shapes).
    if host == "ssh.dev.azure.com" || host.ends_with("vs-ssh.visualstudio.com") {
        // v3/org/project/repo
        if segs.len() >= 4 && segs[0] == "v3" {
            return Some(WebRepo {
                host: Host::Azure,
                base: format!("https://dev.azure.com/{}/{}/_git/{}", segs[1], segs[2], segs[3]),
            });
        }
        return None;
    }
    if host == "dev.azure.com" {
        // org/project/_git/repo
        let i = segs.iter().position(|s| *s == "_git")?;
        if i >= 2 && i + 1 < segs.len() {
            return Some(WebRepo {
                host: Host::Azure,
                base: format!("https://dev.azure.com/{}/{}/_git/{}", segs[0], segs[i - 1], segs[i + 1]),
            });
        }
        return None;
    }
    if let Some(org) = host.strip_suffix(".visualstudio.com") {
        // [DefaultCollection/]project/_git/repo
        let i = segs.iter().position(|s| *s == "_git")?;
        if i >= 1 && i + 1 < segs.len() {
            return Some(WebRepo {
                host: Host::Azure,
                base: format!("https://dev.azure.com/{org}/{}/_git/{}", segs[i - 1], segs[i + 1]),
            });
        }
        return None;
    }

    if segs.len() < 2 {
        return None;
    }
    let kind = if host == "github.com" || host.ends_with(".github.com") {
        Host::GitHub
    } else if host == "bitbucket.org" {
        Host::Bitbucket
    } else if host.contains("gitlab") {
        Host::GitLab
    } else {
        Host::Generic
    };
    // GitHub/Bitbucket are owner/repo; GitLab and others may nest groups.
    let segs: &[&str] = if matches!(kind, Host::GitHub | Host::Bitbucket) { &segs[..2] } else { &segs };
    // Plain http remotes stay http; everything else (ssh, git) maps to https.
    let web_scheme = if scheme == "http" { "http" } else { "https" };
    Some(WebRepo { host: kind, base: format!("{web_scheme}://{host}/{}", segs.join("/")) })
}

/// Arguments for `git push`, given the current branch, its upstream, the
/// branch's configured remote and the list of remotes.
pub fn push_args(
    branch: Option<&str>,
    upstream: Option<&str>,
    branch_remote: Option<&str>,
    remotes: &[String],
) -> Result<Vec<String>, String> {
    let Some(branch) = branch else {
        return Err("Cannot push: HEAD is detached. Check out a branch first.".into());
    };
    if upstream.is_some() {
        return Ok(vec!["push".into()]);
    }
    let remote = pick_remote(branch_remote, remotes)
        .ok_or_else(|| "Cannot push: this repository has no remotes. Add one with `git remote add`.".to_string())?;
    Ok(vec!["push".into(), "-u".into(), remote, branch.to_string()])
}

/// The branch's configured remote, else `origin`, else the only remote.
pub fn pick_remote(branch_remote: Option<&str>, remotes: &[String]) -> Option<String> {
    if let Some(r) = branch_remote.filter(|r| !r.is_empty() && *r != ".") {
        if remotes.iter().any(|x| x == r) {
            return Some(r.to_string());
        }
    }
    if remotes.iter().any(|r| r == "origin") {
        return Some("origin".into());
    }
    match remotes {
        [only] => Some(only.clone()),
        _ => None,
    }
}

/// Remote name of an upstream like `origin/feature/x`, given known remotes
/// (remote names may contain `/`, so pick the longest matching prefix).
pub fn upstream_remote<'a>(upstream: &str, remotes: &'a [String]) -> Option<&'a str> {
    remotes
        .iter()
        .filter(|r| upstream.len() > r.len() && upstream.starts_with(r.as_str()) && upstream.as_bytes()[r.len()] == b'/')
        .max_by_key(|r| r.len())
        .map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(remote: &str) -> Option<String> {
        web_repo(remote).map(|w| w.commit_url("abc123"))
    }

    #[test]
    fn github_forms() {
        let want = Some("https://github.com/owner/repo/commit/abc123".to_string());
        for r in [
            "https://github.com/owner/repo.git",
            "https://github.com/owner/repo",
            "https://github.com/owner/repo/",
            "https://user:token@github.com/owner/repo.git",
            "git@github.com:owner/repo.git",
            "ssh://git@github.com/owner/repo.git",
            "ssh://git@github.com:22/owner/repo.git",
            "git://github.com/owner/repo.git",
            "GIT@GitHub.com:owner/repo",
        ] {
            assert_eq!(url(r), want, "{r}");
        }
    }

    #[test]
    fn gitlab_bitbucket_generic() {
        assert_eq!(url("git@gitlab.com:group/sub/repo.git").as_deref(), Some("https://gitlab.com/group/sub/repo/-/commit/abc123"));
        assert_eq!(url("https://gitlab.example.org/a/b.git").as_deref(), Some("https://gitlab.example.org/a/b/-/commit/abc123"));
        assert_eq!(url("git@bitbucket.org:team/repo.git").as_deref(), Some("https://bitbucket.org/team/repo/commits/abc123"));
        assert_eq!(url("https://me@bitbucket.org/team/repo.git").as_deref(), Some("https://bitbucket.org/team/repo/commits/abc123"));
        assert_eq!(url("https://codeberg.org/owner/repo.git").as_deref(), Some("https://codeberg.org/owner/repo/commit/abc123"));
        assert_eq!(url("https://git.example.com:8443/o/r").as_deref(), Some("https://git.example.com:8443/o/r/commit/abc123"));
        assert_eq!(url("ssh://git@gitea.local:2222/owner/repo.git").as_deref(), Some("https://gitea.local/owner/repo/commit/abc123"));
        assert_eq!(url("http://192.168.1.5:3000/owner/repo.git").as_deref(), Some("http://192.168.1.5:3000/owner/repo/commit/abc123"));
    }

    #[test]
    fn azure_forms() {
        let want = Some("https://dev.azure.com/org/proj/_git/repo/commit/abc123".to_string());
        for r in [
            "https://dev.azure.com/org/proj/_git/repo",
            "https://org@dev.azure.com/org/proj/_git/repo",
            "git@ssh.dev.azure.com:v3/org/proj/repo",
            "https://org.visualstudio.com/proj/_git/repo",
            "https://org.visualstudio.com/DefaultCollection/proj/_git/repo",
            "org@vs-ssh.visualstudio.com:v3/org/proj/repo",
        ] {
            assert_eq!(url(r), want, "{r}");
        }
    }

    #[test]
    fn not_web() {
        for r in [
            "/srv/git/repo.git",
            "../other",
            "file:///srv/git/repo.git",
            r"C:\repos\x.git",
            "C:/repos/x.git",
            "https://github.com/",
            "https://github.com/onlyowner",
            "",
        ] {
            assert_eq!(url(r), None, "{r}");
        }
    }

    #[test]
    fn push_selection() {
        let remotes = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(push_args(Some("main"), Some("origin/main"), None, &remotes(&["origin"])).unwrap(), vec!["push"]);
        assert_eq!(
            push_args(Some("feat"), None, None, &remotes(&["upstream", "origin"])).unwrap(),
            vec!["push", "-u", "origin", "feat"]
        );
        assert_eq!(
            push_args(Some("feat"), None, Some("fork"), &remotes(&["fork", "origin"])).unwrap(),
            vec!["push", "-u", "fork", "feat"]
        );
        assert_eq!(push_args(Some("f"), None, None, &remotes(&["only"])).unwrap(), vec!["push", "-u", "only", "f"]);
        assert!(push_args(Some("f"), None, None, &remotes(&["a", "b"])).is_err());
        assert!(push_args(Some("f"), None, None, &[]).is_err());
        assert!(push_args(None, None, None, &remotes(&["origin"])).is_err());
        // A configured remote that doesn't exist falls back to origin.
        assert_eq!(pick_remote(Some("gone"), &remotes(&["origin"])).as_deref(), Some("origin"));
        assert_eq!(pick_remote(Some("."), &remotes(&["x"])).as_deref(), Some("x"));
    }

    #[test]
    fn upstream_remote_name() {
        let remotes = vec!["origin".to_string(), "my/fork".to_string(), "my".to_string()];
        assert_eq!(upstream_remote("origin/main", &remotes), Some("origin"));
        assert_eq!(upstream_remote("my/fork/feature/x", &remotes), Some("my/fork"));
        assert_eq!(upstream_remote("my/x", &remotes), Some("my"));
        assert_eq!(upstream_remote("origin", &remotes), None);
        assert_eq!(upstream_remote("other/main", &remotes), None);
    }
}

//! Where a push goes (REV-12). The project's settings name the address, and an agent can have written
//! them, so only plain ones are taken: a user name, a host and a path of characters that mean nothing
//! more, to Git, to ssh, to a shell or to a reader.

use super::super::commit::repo::Scoped;
use super::outside::For;

/// The address of a repository on a server.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Address {
    /// As Git gets it.
    pub url: String,
    /// In lower case.
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    /// Such as `owner/name`, without `.git`.
    pub repository: String,
    pub ssh: bool,
}

fn plain(t: &str, more: &str) -> bool {
    t.starts_with(|c: char| c.is_ascii_alphanumeric()) && t.chars().all(|c| c.is_ascii_alphanumeric() || more.contains(c))
}

impl Address {
    pub fn parse(url: &str) -> Result<Address, String> {
        let (ssh, rest, scheme) = match url.split_once("://") {
            Some(("https", r)) => (false, r, true),
            Some(("ssh", r)) => (true, r, true),
            Some(("http", _)) => return Err("it is not encrypted (http), so your sign-in and the commits could be read on the way".into()),
            Some(_) => return Err("it is not https or ssh".into()),
            // As in git@example.org:a/b.git
            None => (true, url, false),
        };
        let unusual = || String::from("it is not a usual address, such as https://example.org/a/b.git or git@example.org:a/b.git");
        let (place, path) = rest.split_once(if scheme { '/' } else { ':' }).ok_or_else(unusual)?;
        let (user, host) = place.split_once('@').map_or((None, place), |(u, h)| (Some(u), h));
        if user.is_some_and(|u| u.contains(':')) {
            return Err("it has a password in it; take that out and let Git ask your keychain".into());
        }
        let (host, port) = match host.split_once(':').filter(|_| scheme) {
            Some((h, p)) => (h, Some(p.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(unusual)?)),
            None => (host, None),
        };
        // `~user/x` is a place for ssh. No part goes up, or could be read as an option. Nor is a dot, a slash or a
        // percent sign written in another way, as Git writes it out for ssh.
        let hidden = ["%2e", "%2f", "%5c", "%25", "%0", "%1"].iter().any(|h| path.to_ascii_lowercase().contains(h));
        let path = if scheme { path } else { path.strip_prefix('/').unwrap_or(path) };
        let path = path.strip_suffix('/').unwrap_or(path);
        let part = |p: &str| !p.is_empty() && !p.starts_with('-') && ![".", "..", ".git"].contains(&p) && p.chars().all(|c| c.is_ascii_alphanumeric() || "._~+%-".contains(c));
        if !plain(host, ".-_") || user.is_some_and(|u| !plain(u, "._-")) || hidden || !path.split('/').all(part) || url.len() > 1000 {
            return Err(unusual());
        }
        let repository = path.strip_suffix(".git").filter(|p| !p.is_empty() && !p.ends_with('/')).unwrap_or(path).to_string();
        Ok(Address { url: url.into(), host: host.to_ascii_lowercase(), port, user: user.map(String::from), repository, ssh })
    }

    /// The host as GitHub's own program calls it, and the repository as `owner/name`, if this may be a
    /// GitHub: the public one, or one of a company with a name that says so.
    pub fn hub(&self) -> Option<String> {
        let host = if self.host == "ssh.github.com" { "github.com" } else { &self.host };
        let two = self.repository.split('/').count() == 2 && self.repository.split('/').all(|p| p.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)));
        (host.contains("github") && two && (self.ssh || self.port.is_none())).then(|| host.to_string())
    }
}

/// The address that Git makes of one with the user's settings `url.….insteadOf` and `pushInsteadOf`.
/// It is worked out here, so that what is shown and checked is where the push goes.
pub(super) fn rewritten(url: &str, users: &[Scoped], to: For) -> Result<String, String> {
    let rules = |name: &str| {
        let end = format!(".{name}");
        let base = move |s: &Scoped| Some((s.key.strip_prefix("url.")?.strip_suffix(&end)?.to_string(), s.value.clone()?));
        users.iter().filter_map(base).collect::<Vec<_>>()
    };
    let (push, all) = (if to == For::Push { rules("pushinsteadof") } else { vec![] }, rules("insteadof"));
    // The longest one counts, and the first of two that are as long.
    let by = |rules: &[(String, String)]| {
        let mut best: Option<&(String, String)> = None;
        for r in rules.iter().filter(|r| url.starts_with(&r.1)) {
            if best.is_none_or(|b| b.1.len() < r.1.len()) {
                best = Some(r);
            }
        }
        best.map(|(base, start)| format!("{base}{}", &url[start.len()..]))
    };
    let to = by(&push).or_else(|| by(&all)).unwrap_or_else(|| url.into());
    // Ours, that keeps it as it is, would come second.
    match push.iter().chain(&all).any(|r| r.1 == to && r.0 != to) {
        true => Err("your settings url.….insteadOf rewrite it more than once".into()),
        false => Ok(to),
    }
}

/// A link that came from a server, if it leads to that server and nowhere else.
pub(super) fn link(url: &str, host: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let fine = u.scheme() == "https" && u.host_str() == Some(host) && u.port().is_none() && u.username().is_empty() && u.password().is_none();
    Some(u.to_string()).filter(|u| fine && u.len() < 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_addresses_are_taken() {
        let a = |u: &str| Address::parse(u).map(|a| (a.host, a.repository, a.ssh, a.port));
        let is = |h: &str, r: &str, ssh, port| Ok((h.to_string(), r.to_string(), ssh, port));
        assert_eq!(a("https://GitHub.com/a/b.git"), is("github.com", "a/b", false, None));
        assert_eq!(a("https://me@example.org:8443/a/My%20Work/_git/b/"), is("example.org", "a/My%20Work/_git/b", false, Some(8443)));
        assert_eq!(a("git@github.com:a/b.git"), is("github.com", "a/b", true, None));
        assert_eq!(a("ssh://git@example.org:22/~me/b"), is("example.org", "~me/b", true, Some(22)));
        for bad in [
            "http://example.org/a", "file:///a", "/a", "../a", "c:/x y", "ext::sh -c evil", "fd::3", "git://x.test/a", "https://me:key@example.org/a", "ssh://-oProxyCommand=evil/x",
            "ssh://-oProxyCommand=evil@h/x", "-oProxyCommand=evil@h:x", "-x:a", "git@h:-x", "git@h:a/../b", "git@h:a//b", "https://h/a?b", "https://h/a#b", "https://h/a b", "https://h/$(x)",
            "https://h/a'b", "https://h/a\nb", "https://h\u{202e}/a", "https://h/", "https:///a", "https://a@b@h/x", "https://h:0/a", "https://h:x/a", "https://h\\@evil.test/a", "h:.git",
            "ssh://git@h/a/%2e%2E/b", "ssh://git@h/a%2Fb", "https://h/a%5Cb", "https://h/%252e%252e/b", "https://h/a%0ab",
        ] {
            assert!(a(bad).is_err(), "{bad}");
        }
        assert!(Address::parse("http://h/a").unwrap_err().contains("not encrypted"));
    }

    #[test]
    fn a_github_is_known_by_its_name() {
        let hub = |u: &str| Address::parse(u).unwrap().hub();
        assert_eq!(hub("ssh://git@ssh.github.com:443/a/b.git").as_deref(), Some("github.com"));
        assert_eq!(hub("https://github.example.org/a/.github").as_deref(), Some("github.example.org"));
        for other in ["https://gitlab.com/a/b", "https://github.com/a", "https://github.com/a/b/c", "https://github.example.org:8443/a/b"] {
            assert_eq!(hub(other), None, "{other}");
        }
    }

    #[test]
    fn a_link_leads_to_the_server_of_the_repository() {
        assert_eq!(link("https://github.com/a/b/pull/1", "github.com").as_deref(), Some("https://github.com/a/b/pull/1"));
        for bad in ["http://github.com/a", "javascript:alert(1)", "https://evil.test/github.com", "https://github.com@evil.test/", "https://me@github.com/", "https://github.com:8443/a", "https://github.com.evil.test/", "x"] {
            assert_eq!(link(bad, "github.com"), None, "{bad}");
        }
    }

    #[test]
    fn the_users_rewriting_counts_once() {
        let rule = |k: &str, v: &str| Scoped { scope: "global".into(), file: "".into(), key: k.into(), value: Some(v.into()) };
        let to = |rules: &[Scoped]| rewritten("https://github.com/a/b", rules, For::Push);
        assert_eq!(to(&[]).unwrap(), "https://github.com/a/b");
        let (hub, mine) = (rule("url.git@github.com:.insteadof", "https://github.com/"), rule("url.https://x.test/.insteadof", "https://github.com/a/"));
        assert_eq!(to(&[hub]).unwrap(), "git@github.com:a/b");
        assert_eq!(to(&[rule("url.git@github.com:.insteadof", "https://github.com/"), mine]).unwrap(), "https://x.test/b");
        // One for pushes comes first, however short.
        assert_eq!(to(&[rule("url.https://x.test/.insteadof", "https://github.com/a/"), rule("url.ssh://h/.pushinsteadof", "https://")]).unwrap(), "ssh://h/github.com/a/b");
        // Which does not count for what comes from there.
        assert_eq!(rewritten("https://github.com/a/b", &[rule("url.ssh://h/.pushinsteadof", "https://")], For::Get).unwrap(), "https://github.com/a/b");
        assert!(to(&[rule("url.https://x.test/.insteadof", "https://github.com/a/b"), rule("url.y.insteadof", "https://x.test/")]).is_err());
    }
}

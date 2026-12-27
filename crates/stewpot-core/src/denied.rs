//! Deny rules for a sandbox that are more than a place: patterns of paths, and hosts (POL-5).

use std::net::IpAddr;

use crate::policy::{self, HostPattern, Matcher, PathPattern};
use crate::reach::Network;

/// The patterns and hosts that deny rules name. They win over everything that a profile opens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Denied {
    /// Patterns over whole paths, with `*` for any run of characters and `?` for one. What lies in a
    /// folder that matches is closed too.
    pub paths: Vec<ClosedPattern>,
    /// Hosts.
    pub hosts: Vec<HostPattern>,
    /// What holds for everything in this program (NET-3).
    pub network: Network,
}

/// One pattern of paths.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ClosedPattern {
    /// Such as `/home/u/project/*.pem`.
    pub glob: String,
    /// From a rule about writing only, so that reading stays open.
    pub only_writing: bool,
}

impl Denied {
    /// What `rules` say.
    pub fn new(rules: &[policy::Rule]) -> Self {
        let mut d = Denied { network: (*crate::reach::network()).clone(), ..Default::default() };
        for r in rules.iter().filter(|r| crate::copies::guards(r).is_none()) {
            match &r.matcher {
                Matcher::Path(PathPattern::Glob(g)) | Matcher::Read(PathPattern::Glob(g)) => d.paths.push(ClosedPattern { glob: g.clone(), only_writing: false }),
                Matcher::Write(PathPattern::Glob(g)) => d.paths.push(ClosedPattern { glob: g.clone(), only_writing: true }),
                Matcher::Host(h) => d.hosts.push(h.clone()),
                _ => {}
            }
        }
        d.paths.sort();
        d.paths.dedup();
        d
    }

    /// Whether a host may be closed, so that something has to look at each.
    pub fn any_host(&self) -> bool {
        !self.hosts.is_empty() || !self.network.is_open()
    }

    /// Whether a rule closes `path`, in the form the policy uses, for writing or for reading.
    pub fn path(&self, path: &str, write: bool) -> bool {
        self.paths.iter().any(|p| (write || !p.only_writing) && p.covers(path))
    }

    /// Whether a rule names `host`. Not for addresses that are written in an odd way: see
    /// [`Self::address`].
    pub fn host(&self, host: &str) -> bool {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        self.hosts.iter().any(|h| h.matches(host))
    }

    /// Whether a rule names the address that a name led to. `localhost` stands for all addresses of
    /// this computer.
    pub fn address(&self, ip: IpAddr) -> bool {
        let ip = plain(ip);
        let here = ip.is_loopback() || ip.is_unspecified();
        here && self.host("localhost")
            || self.hosts.iter().any(|h| match h {
                HostPattern::Any => true,
                HostPattern::Exact(e) | HostPattern::Domain(e) => {
                    e.trim_start_matches('[').trim_end_matches(']').parse().is_ok_and(|d| plain(d) == ip || here && ip.is_unspecified() && plain(d).is_loopback())
                }
            })
    }

    /// Whether some rule names a host by its name, which an address alone does not show.
    pub fn names(&self) -> bool {
        self.hosts.iter().any(|h| match h {
            HostPattern::Any => true,
            HostPattern::Exact(e) | HostPattern::Domain(e) => e.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().is_err(),
        })
    }
}

impl ClosedPattern {
    /// Whether the pattern fits `path` or a folder that holds it.
    pub fn covers(&self, path: &str) -> bool {
        path.match_indices('/').map(|(i, _)| i).filter(|i| *i > 0).chain([path.len()]).any(|i| self.fits(&path[..i]))
    }

    /// Whether the pattern fits `path` itself. For a search, which has seen the folders above.
    pub fn fits(&self, path: &str) -> bool {
        // On a Mac, `A` and `a` are nearly always the same file, and its sandbox sees them as the same.
        // Most paths end differently, which is quick to see.
        let tail = self.glob.rsplit(['*', '?']).next().unwrap_or_default().as_bytes();
        if self.glob.is_ascii() && !path.len().checked_sub(tail.len()).is_some_and(|i| path.as_bytes()[i..].eq_ignore_ascii_case(tail)) {
            return false;
        }
        match cfg!(target_os = "macos") {
            true => policy::glob_match(&self.glob.to_lowercase(), &path.to_lowercase()),
            false => policy::glob_match(&self.glob, path),
        }
    }

    /// The folder that everything it can match lies in.
    pub fn below(&self) -> &str {
        let wild = self.glob.find(['*', '?']).unwrap_or(self.glob.len());
        match self.glob[..wild].rfind('/') {
            Some(0) | None => "/",
            Some(i) => &self.glob[..i],
        }
    }
}

/// An IPv4 address that is wrapped in an IPv6 one is that address.
fn plain(ip: IpAddr) -> IpAddr {
    let IpAddr::V6(a) = ip else { return ip };
    let s = a.segments();
    let wrapped = a.to_ipv4_mapped().is_some() || s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] || s[..6] == [0; 6] && s[6] != 0;
    match wrapped {
        true => IpAddr::from([(s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8]),
        false => ip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{Layer, Rule};

    fn denied(m: Vec<Matcher>) -> Denied {
        Denied::new(&m.into_iter().map(|m| Rule::new("r", Layer::User, m)).collect::<Vec<_>>())
    }

    #[test]
    fn a_pattern_closes_what_it_fits_and_what_is_in_it() {
        let d = denied(vec![
            Matcher::Path(PathPattern::Glob("/w/*.pem".into())),
            Matcher::Write(PathPattern::Glob("/w/lock?".into())),
            Matcher::Path(PathPattern::Under("/w/plain".into())),
        ]);
        assert_eq!(d.paths.len(), 2, "a plain place is in the profile already");
        assert!(d.path("/w/a.pem", false) && d.path("/w/sub/a.pem", true) && d.path("/w/dir.pem/inside", false));
        assert!(!d.path("/w/a.pem.txt", false) && !d.path("/other/a.pem", false));
        assert!(d.path("/w/lock1", true) && !d.path("/w/lock1", false) && !d.path("/w/lock", true));
        assert_eq!(d.path("/w/A.PEM", false), cfg!(target_os = "macos"));
        assert_eq!(d.paths.iter().map(ClosedPattern::below).collect::<Vec<_>>(), ["/w", "/w"]);
        assert_eq!(ClosedPattern { glob: "*.pem".into(), only_writing: false }.below(), "/");
        assert_eq!(ClosedPattern { glob: "/*/x".into(), only_writing: false }.below(), "/");
    }

    #[test]
    fn addresses_are_the_same_in_every_wrapping() {
        let d = denied(vec![Matcher::Host(HostPattern::Exact("192.0.2.7".into())), Matcher::Host(HostPattern::Domain("evil.test".into()))]);
        for ip in ["192.0.2.7", "::ffff:192.0.2.7", "64:ff9b::192.0.2.7"] {
            assert!(d.address(ip.parse().unwrap()), "{ip}");
        }
        assert!(!d.address("192.0.2.8".parse().unwrap()) && !d.address("127.0.0.1".parse().unwrap()));
        assert!(d.host("a.EVIL.test.") && !d.host("notevil.test") && d.names());
        let here = denied(vec![Matcher::Host(HostPattern::Exact("localhost".into()))]);
        assert!(["127.0.0.1", "127.9.9.9", "::1", "0.0.0.0"].iter().all(|ip| here.address(ip.parse().unwrap())));
        let v4 = denied(vec![Matcher::Host(HostPattern::Exact("127.0.0.1".into()))]);
        assert!(v4.address("0.0.0.0".parse().unwrap()) && !v4.names());
    }
}

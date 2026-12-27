//! Where Stewpot and what it runs may connect to (NET-1 to NET-3, NET-5).
//!
//! There is one [`Network`], and every way out asks it: the proxy of commands, MCP servers, model
//! providers, notifications, telemetry, storage, sign-ins and connections to other computers.
//!
//! A host is judged by its name first and then by every address the name leads to, in the lookup
//! that the connection itself uses. So a name that points to a blocked address is no way around.
//!
//! This computer itself is not "outside": a list of allowed hosts does not close it. A block does.

use std::net::IpAddr;

/// Who made a rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum By {
    /// The administrator of the computer.
    Administrator,
    /// The user.
    User,
}

impl By {
    fn whose(self) -> &'static str {
        match self {
            By::Administrator => "the administrator's",
            By::User => "your",
        }
    }
}

/// One entry of a list: `api.example.com`; `*.example.com`, which is that domain and everything in
/// it; an address; a range such as `10.0.0.0/8`; `localhost`, which is all of this computer; or `*`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Host {
    kind: Kind,
    /// As it was written.
    text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Kind {
    Any,
    Here,
    Name(String),
    Domain(String),
    Range(IpAddr, u8),
}

impl Host {
    /// Read an entry. One that would never fit is an error, as it would leave something open.
    pub fn parse(text: &str) -> Result<Host, String> {
        let t = text.trim();
        let bad = |why: &str| Err(format!("{text:?} is not a host: {why}"));
        let kind = if t == "*" {
            Kind::Any
        } else if let Some((ip, bits)) = t.split_once('/') {
            let (Ok(ip), Ok(bits)) = (bare(ip).parse::<IpAddr>(), bits.parse::<u8>()) else {
                return bad("write only the host, without https:// or a path, or a range such as 10.0.0.0/8");
            };
            if bits > if ip.is_ipv4() { 32 } else { 128 } {
                return bad("that is more than the address has");
            }
            match (plain(ip), ip) {
                // An IPv4 address in the form of an IPv6 one is judged as what it is.
                (IpAddr::V4(a), IpAddr::V6(_)) if bits >= 96 => Kind::Range(a.into(), bits - 96),
                _ => Kind::Range(ip, bits),
            }
        } else if let Ok(ip) = bare(t).parse::<IpAddr>() {
            let ip = plain(ip);
            Kind::Range(ip, if ip.is_ipv4() { 32 } else { 128 })
        } else {
            let (domain, name) = match t.strip_prefix("*.") {
                Some(n) => (true, n),
                None => (false, t),
            };
            if name.contains(['*', '?']) {
                return bad("a * stands alone or in front of a domain, as in *.example.com");
            }
            if name.contains([':', '@']) {
                return bad("write only the host, without https://, a port or a path");
            }
            let Some(name) = plain_name(name) else { return bad("a name has only letters, digits, - and _; write others as xn--…") };
            if as_number(&name) {
                return bad("write an address in the usual way, such as 192.0.2.1");
            }
            match (domain, name.as_str()) {
                (_, "localhost") => Kind::Here,
                (true, _) => Kind::Domain(name),
                (false, _) => Kind::Name(name),
            }
        };
        Ok(Host { kind, text: t.into() })
    }

    fn is_range(&self) -> bool {
        matches!(self.kind, Kind::Range(..))
    }

    fn fits_name(&self, name: &str) -> bool {
        match &self.kind {
            Kind::Any => true,
            Kind::Here => is_here_name(name),
            Kind::Name(n) => name == n,
            Kind::Domain(d) => name.strip_suffix(d.as_str()).is_some_and(|r| r.is_empty() || r.ends_with('.')),
            Kind::Range(..) => false,
        }
    }

    fn fits_address(&self, ip: IpAddr) -> bool {
        match self.kind {
            Kind::Any => true,
            Kind::Here => is_here(ip),
            Kind::Name(_) | Kind::Domain(_) => false,
            Kind::Range(net, bits) => {
                let same = |a: u128, b: u128, all: u32| bits == 0 || (a ^ b) >> (all - u32::from(bits)) == 0;
                // A connection to 0.0.0.0 ends at 127.0.0.1.
                net.is_loopback() && ip.is_unspecified()
                    || match (net, ip) {
                        (IpAddr::V4(a), IpAddr::V4(b)) => same(a.to_bits().into(), b.to_bits().into(), 32),
                        (IpAddr::V6(a), IpAddr::V6(b)) => same(a.to_bits(), b.to_bits(), 128),
                        _ => false,
                    }
            }
        }
    }
}

impl std::fmt::Display for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// Without the brackets of an IPv6 address.
fn bare(host: &str) -> &str {
    host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host)
}

/// A name in the form it is looked up: small letters, and no dot at the end. `None` for one that some
/// systems read as another: with letters outside ASCII, or signs that no name has.
fn plain_name(name: &str) -> Option<String> {
    let name = name.strip_suffix('.').unwrap_or(name);
    let label = |l: &str| !l.is_empty() && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    (name.len() <= 253 && name.split('.').all(label)).then(|| name.to_ascii_lowercase())
}

/// Whether some systems read this name as an address: `127.1`, `0x7f000001`, `2130706433`.
fn as_number(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or(host).to_ascii_lowercase();
    host.contains(':') || !last.is_empty() && (last.bytes().all(|b| b.is_ascii_digit()) || last.strip_prefix("0x").is_some_and(|x| x.bytes().all(|b| b.is_ascii_hexdigit())))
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

fn is_here(ip: IpAddr) -> bool {
    ip.is_loopback() || ip.is_unspecified()
}

fn is_here_name(name: &str) -> bool {
    name == "localhost" || name.ends_with(".localhost")
}

/// Why a host may not be reached.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Refusal {
    /// The host that was asked for.
    pub host: String,
    /// The setting that refused it, such as `network.only` or `network.block *.example.com`.
    pub rule: String,
    /// For people.
    pub why: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for Refusal {}

/// Whether a host is on a list by what is written alone: no lookup, and no exception for this computer.
pub fn on_list(host: &str, list: &[String]) -> Result<bool, String> {
    let list = list.iter().map(|h| Host::parse(h)).collect::<Result<Vec<_>, _>>()?;
    let host = bare(host.trim());
    Ok(match (host.parse::<IpAddr>(), plain_name(host)) {
        (Ok(ip), _) => list.iter().any(|h| h.fits_address(plain(ip))),
        (_, Some(name)) => list.iter().any(|h| h.fits_name(&name)),
        _ => false,
    })
}

/// Which hosts may be reached. The default is every one.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Network {
    /// The lists of allowed hosts. A host must be on each of them.
    only: Vec<(By, Vec<Host>)>,
    block: Vec<(By, Host)>,
    /// Nothing outside may be reached, and why: the settings are there and cannot be used.
    shut: Option<String>,
}

impl Network {
    /// Nothing outside this computer, because of `why`.
    pub fn shut(why: impl Into<String>) -> Network {
        Network { shut: Some(why.into()), ..Default::default() }
    }

    /// Add the lists of one file. An empty `only` allows nothing.
    pub fn with(mut self, by: By, only: Option<&[String]>, block: &[String]) -> Result<Network, String> {
        if let Some(only) = only {
            self.only.push((by, only.iter().map(|h| Host::parse(h)).collect::<Result<_, _>>()?));
        }
        for h in block {
            self.block.push((by, Host::parse(h)?));
        }
        Ok(self)
    }

    /// Both hold.
    pub fn and(mut self, other: &Network) -> Network {
        self.only.extend(other.only.iter().cloned());
        self.block.extend(other.block.iter().cloned());
        self.shut = self.shut.or_else(|| other.shut.clone());
        self.only.sort();
        self.only.dedup();
        self.block.sort();
        self.block.dedup();
        self
    }

    /// Whether nothing is forbidden.
    pub fn is_open(&self) -> bool {
        self.only.is_empty() && self.block.is_empty() && self.shut.is_none()
    }

    /// Why nothing outside may be reached, if that is so.
    pub fn why_shut(&self) -> Option<&str> {
        self.shut.as_deref()
    }

    /// Whether the administrator set some of it. Commands then need a sandbox, which alone can hold
    /// them to it.
    pub fn administered(&self) -> bool {
        self.shut.is_some() || self.only.iter().map(|o| o.0).chain(self.block.iter().map(|b| b.0)).any(|by| by == By::Administrator)
    }

    /// Before the lookup: whether a name, or an address that stands for itself, may be asked for.
    /// What passes still has to pass [`Self::address`] with each address it leads to. `false` says
    /// that the name alone does not decide it, so a proxy may not be left to look it up.
    pub fn name(&self, host: &str) -> Result<bool, Refusal> {
        if self.is_open() {
            return Ok(true);
        }
        let host = bare(host.trim());
        if let Ok(ip) = host.parse::<IpAddr>() {
            return self.address(host, ip).map(|()| true);
        }
        let Some(name) = plain_name(host) else {
            let why = format!("{host:?} cannot be checked against the network settings: a name has only letters, digits, - and _, and others are written as xn--…");
            return Err(Refusal { host: host.into(), rule: "network".into(), why });
        };
        if let Some((by, h)) = self.block.iter().find(|(_, h)| h.fits_name(&name)) {
            return Err(blocked(&name, *by, h, ""));
        }
        if is_here_name(&name) {
            return Ok(false);
        }
        let number = as_number(&name);
        if let Some(why) = self.shut.as_ref().filter(|_| !number) {
            return Err(closed(&name, why));
        }
        let mut decided = !number && !self.block.iter().any(|(_, h)| h.is_range() || h.kind == Kind::Here);
        for (by, list) in &self.only {
            if !list.iter().any(|h| h.fits_name(&name)) {
                // Its address may be on the list.
                if !number && !list.iter().any(Host::is_range) {
                    return Err(unlisted(&name, *by, ""));
                }
                decided = false;
            }
        }
        Ok(decided)
    }

    /// Whether `host` may be reached at `ip`, one of the addresses it leads to.
    pub fn address(&self, host: &str, ip: IpAddr) -> Result<(), Refusal> {
        if self.is_open() {
            return Ok(());
        }
        let (ip, host) = (plain(ip), bare(host.trim()));
        let itself = host.parse::<IpAddr>().is_ok() || as_number(host);
        let how = if itself { String::new() } else { format!(" ({host} leads to {ip})") };
        let name = if itself { None } else { plain_name(host) };
        let fits = |h: &Host| h.fits_address(ip) || name.as_deref().is_some_and(|n| h.fits_name(n));
        if let Some((by, h)) = self.block.iter().find(|(_, h)| fits(h)) {
            return Err(blocked(host, *by, h, &how));
        }
        if is_here(ip) {
            return Ok(());
        }
        if let Some(why) = &self.shut {
            return Err(closed(host, why));
        }
        if let Some((by, _)) = self.only.iter().find(|(_, list)| !list.iter().any(fits)) {
            return Err(unlisted(host, *by, &how));
        }
        // An address says nothing about the name it belongs to, so it could be that of a blocked one.
        // What the user blocks they may still write as an address themselves.
        let names = |(by, h): &(By, Host)| *by == By::Administrator && matches!(h.kind, Kind::Name(_) | Kind::Domain(_));
        if itself && self.only.is_empty() && self.block.iter().any(names) {
            let why = format!("{host} is an address, which cannot be checked against the names in the administrator's setting network.block; ask for it by name");
            return Err(Refusal { host: host.into(), rule: "network.block".into(), why });
        }
        Ok(())
    }

    /// Every list, with whose it is and the name of the setting.
    pub fn lists(&self) -> Vec<(By, &'static str, Vec<String>)> {
        let mut out: Vec<_> = self.only.iter().map(|(by, l)| (*by, "network.only", l.iter().map(Host::to_string).collect())).collect();
        for by in [By::Administrator, By::User] {
            let l: Vec<String> = self.block.iter().filter(|(b, _)| *b == by).map(|(_, h)| h.to_string()).collect();
            if !l.is_empty() {
                out.push((by, "network.block", l));
            }
        }
        out
    }
}

fn blocked(host: &str, by: By, h: &Host, how: &str) -> Refusal {
    Refusal { host: host.into(), rule: format!("network.block {h}"), why: format!("{host} is blocked by {} setting network.block, which has {h}{how}", by.whose()) }
}

fn unlisted(host: &str, by: By, how: &str) -> Refusal {
    Refusal { host: host.into(), rule: "network.only".into(), why: format!("{host} is not on {} list of allowed hosts, network.only{how}", by.whose()) }
}

fn closed(host: &str, why: &str) -> Refusal {
    Refusal { host: host.into(), rule: "network".into(), why: format!("{host} cannot be reached, because the network settings cannot be used: {why}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    fn lists(only: Option<&[&str]>, block: &[&str]) -> Network {
        Network::default().with(By::Administrator, only.map(own).as_deref(), &own(block)).unwrap()
    }

    /// As a connection asks: the name, then the address it leads to.
    fn ask(n: &Network, host: &str, ip: &str) -> Result<(), Refusal> {
        n.name(host).and_then(|_| n.address(host, ip.parse().unwrap()))
    }

    const OUT: &str = "192.0.2.7";
    const FAR: &str = "198.51.100.1";

    #[test]
    fn only_named_hosts_are_open_in_every_spelling() {
        let n = lists(Some(&["api.Example.com", "*.corp.test.", "10.1.0.0/16", "2001:db8::/32"]), &[]);
        for (h, ip) in [
            ("api.example.com", OUT), ("API.example.COM.", OUT), ("corp.test", OUT), ("a.b.corp.test", OUT), ("other.test", "10.1.2.3"),
            ("10.1.2.3", "10.1.2.3"), ("[2001:db8::1]", "2001:db8::1"), ("::ffff:10.1.2.3", "::ffff:10.1.2.3"),
        ] {
            assert_eq!(ask(&n, h, ip), Ok(()), "{h}");
        }
        for (h, ip) in [
            ("example.com", OUT), ("x.api.example.com", OUT), ("notcorp.test", OUT), ("corp.test.evil.test", OUT), (OUT, OUT), ("10.2.0.1", "10.2.0.1"),
            ("evil.test", OUT), ("", OUT), ("api.example.com/@evil.test", OUT), ("\u{ff45}vil.test", OUT), ("api.example.com..", OUT), ("3221225991", OUT),
        ] {
            assert!(ask(&n, h, ip).unwrap_err().rule.starts_with("network"), "{h}");
        }
        assert!(ask(&n, "evil.test", OUT).unwrap_err().why.contains("the administrator's list of allowed hosts, network.only"));
        // This computer is not outside, and with an empty list it is all there is.
        let none = lists(Some(&[]), &[]);
        assert!(ask(&none, "localhost", "127.0.0.1").is_ok() && ask(&none, "127.0.0.1", "127.0.0.1").is_ok() && ask(&none, "x.test", OUT).is_err());
        assert!(ask(&none, "localhost", OUT).is_err(), "a name that is made to lead elsewhere");
        assert!(!none.is_open() && Network::default().is_open());
    }

    #[test]
    fn a_block_wins_and_an_address_is_no_way_around() {
        let n = lists(Some(&["*"]), &["*.evil.test", "192.0.2.0/24", "169.254.169.254"]);
        for (h, ip) in [
            ("evil.test", FAR), ("A.EVIL.test.", FAR), ("harmless.test", OUT), (OUT, OUT), ("::ffff:192.0.2.7", "::ffff:192.0.2.7"),
            ("64:ff9b::192.0.2.7", "64:ff9b::192.0.2.7"), ("3221225991", OUT), ("0xa9fea9fe", "169.254.169.254"),
        ] {
            assert!(ask(&n, h, ip).is_err(), "{h}");
        }
        assert!(ask(&n, "harmless.test", FAR).is_ok() && ask(&n, "notevil.test", FAR).is_ok());
        let e = ask(&n, "harmless.test", OUT).unwrap_err();
        assert!(e.rule == "network.block 192.0.2.0/24" && e.why.contains("harmless.test leads to 192.0.2.7"), "{e}");

        // An address may belong to a blocked name.
        let names = lists(None, &["evil.test"]);
        assert!(ask(&names, OUT, OUT).unwrap_err().why.contains("ask for it by name"));
        assert!(ask(&names, "fine.test", OUT).is_ok() && ask(&names, "127.0.0.1", "127.0.0.1").is_ok() && names.administered());
        let user = Network::default().with(By::User, None, &own(&["evil.test"])).unwrap();
        assert!(ask(&user, OUT, OUT).is_ok() && ask(&user, "evil.test", OUT).is_err() && !user.administered());

        let here = lists(None, &["localhost"]);
        for (h, ip) in [("localhost", "127.0.0.1"), ("x.localhost", "127.0.0.1"), ("127.9.9.9", "127.9.9.9"), ("0.0.0.0", "0.0.0.0"), ("::1", "::1"), ("points-here.test", "127.0.0.1"), ("127.1", "127.0.0.1")] {
            assert!(ask(&here, h, ip).is_err(), "{h}");
        }
        assert!(ask(&lists(None, &["127.0.0.1"]), "0.0.0.0", "0.0.0.0").is_err());
    }

    #[test]
    fn nobody_can_add_to_the_list_of_another() {
        let n = lists(Some(&["a.test", "b.test"]), &[]).with(By::User, Some(&own(&["b.test", "c.test"])), &[]).unwrap();
        assert!(ask(&n, "b.test", OUT).is_ok());
        assert!(ask(&n, "a.test", OUT).unwrap_err().why.contains("your list"));
        assert!(ask(&n, "c.test", OUT).unwrap_err().why.contains("the administrator's list"));
        assert_eq!(n.clone().and(&n), n);
        let shut = n.and(&Network::shut("line 3"));
        assert!(ask(&shut, "b.test", OUT).unwrap_err().why.contains("line 3") && ask(&shut, FAR, FAR).is_err());
        assert!(ask(&shut, "localhost", "127.0.0.1").is_ok() && shut.administered());
    }

    #[test]
    fn a_name_says_whether_it_is_enough() {
        assert_eq!(lists(Some(&["a.test"]), &["b.test"]).name("a.test"), Ok(true));
        assert_eq!(lists(Some(&["a.test"]), &["10.0.0.0/8"]).name("a.test"), Ok(false));
        assert_eq!(lists(Some(&["10.0.0.0/8"]), &[]).name("a.test"), Ok(false));
        assert_eq!(lists(None, &["b.test"]).name("127.1"), Ok(false));
    }

    #[test]
    fn an_entry_that_would_never_fit_is_an_error() {
        for bad in [
            "", "https://a.test", "a.test/x", "a.test:443", "a*.test", "*.*.test", "a..test", "10.0.0.0/33", "10.0.0.x/8", "127.1", "0x7f000001",
            "b\u{fc}cher.test", "u@a.test", "a b", "*.",
        ] {
            assert!(Host::parse(bad).is_err(), "{bad:?}");
        }
        for good in ["*", "a.test", "*.a.test", "a.test.", "[::1]", "::1", "10.0.0.0/8", "0.0.0.0/0", "xn--bcher-kva.test", "localhost", "intranet"] {
            assert!(Host::parse(good).is_ok(), "{good:?}");
        }
    }
}

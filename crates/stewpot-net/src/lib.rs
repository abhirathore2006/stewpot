//! Requests to addresses that somebody else had a say in: a webhook receiver, a telemetry collector,
//! the sign-in service an MCP server names.
//!
//! A name can point anywhere, and an answer can be a redirect. So redirects are not followed, and
//! the addresses a name stands for are filtered in the resolver the connection itself uses. There is
//! no second lookup that could answer differently.
//!
//! What the administrator and the user say about hosts ([`stewpot_core::reach`]) is asked in the
//! same places, also for addresses that the user chose: [`follow`] and [`send`].

#![warn(missing_docs)]
#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::Url;
use stewpot_core::reach::{self, Refusal};

/// The kinds of address there are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// On the internet.
    Public,
    /// This computer or a private network.
    Internal,
    /// Never a receiver: link-local (where cloud machines hand out credentials), multicast, reserved.
    Never,
}

fn place(ip: IpAddr) -> Place {
    match ip {
        IpAddr::V4(a) => place4(a),
        IpAddr::V6(a) => place6(a),
    }
}

fn place4(a: Ipv4Addr) -> Place {
    match a.octets() {
        [10 | 127, ..] | [172, 16..=31, ..] | [192, 168, ..] | [100, 64..=127, ..] | [198, 18 | 19, ..] => Place::Internal,
        [0 | 224..=255, ..] | [169, 254, ..] | [192, 0, 0 | 2, _] | [192, 88, 99, _] | [198, 51, 100, _] | [203, 0, 113, _] => Place::Never,
        _ => Place::Public,
    }
}

fn place6(a: Ipv6Addr) -> Place {
    if a == Ipv6Addr::LOCALHOST {
        return Place::Internal;
    }
    let s = a.segments();
    let low = Ipv4Addr::from(((u32::from(s[6])) << 16) | u32::from(s[7]));
    match s {
        // An IPv4 address in another form, and NAT64.
        [0, 0, 0, 0, 0, 0xffff, ..] | [0x64, 0xff9b, 0, 0, 0, 0, ..] => place4(low),
        [0xfc00..=0xfdff, ..] => Place::Internal,
        // Teredo and other special uses, documentation, 6to4.
        [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..] => Place::Never,
        [0x2000..=0x3fff, ..] => Place::Public,
        _ => Place::Never,
    }
}

/// Which addresses one request may go to.
#[derive(Clone, Copy, Debug)]
struct Rule {
    public: bool,
    internal: bool,
}

impl Rule {
    /// The address and its rule. The error is for the user, and does not repeat the address.
    fn of(url: &str, allow_internal: bool) -> Result<(Url, Rule), String> {
        let url = Url::parse(url.trim()).map_err(|_| "that is not a web address".to_string())?;
        let rule = match url.scheme() {
            "https" => Rule { public: true, internal: allow_internal },
            // Without encryption only where the user allowed it, and never across the internet.
            "http" if allow_internal => Rule { public: false, internal: true },
            "http" => return Err("the address must start with https://. Only on this computer or inside your network it may be http; allow it with --allow-internal if you mean it".into()),
            _ => return Err("the address must be a web address that starts with https://".into()),
        };
        // An address in numbers is not looked up, so the resolver below never sees it.
        let host = bare_host(&url);
        if let Ok(ip) = host.parse::<IpAddr>() {
            rule.check(ip)?;
        }
        reach::network().name(host).map_err(|r| noted(r).to_string())?;
        Ok((url, rule))
    }

    fn check(self, ip: IpAddr) -> Result<(), String> {
        match place(ip) {
            Place::Public if self.public => Ok(()),
            Place::Internal if self.internal => Ok(()),
            Place::Public => Err("http:// is only for an address inside your network; use https://".into()),
            Place::Internal => Err("that address is on this computer or inside your network; allow it with --allow-internal if you mean it".into()),
            Place::Never => Err("nothing can be sent to that address".into()),
        }
    }
}

/// Looks names up, and leaves out what the rule does not allow.
struct Guard(Rule);

type Why = Box<dyn std::error::Error + Send + Sync>;

async fn look_up(rule: Option<Rule>, name: &str) -> Result<Vec<SocketAddr>, Why> {
    let network = reach::network();
    network.name(name).map_err(noted)?;
    let found: Vec<SocketAddr> = tokio::net::lookup_host((name, 0)).await.map_err(|_| "the host was not found")?.collect();
    let mut why: Why = "the host has no address".into();
    let mut ok = vec![];
    for a in found {
        let listed = network.address(name, a.ip()).map_err(Why::from);
        match listed.and_then(|()| rule.map_or(Ok(()), |r| r.check(a.ip())).map_err(Why::from)) {
            Ok(()) => ok.push(a),
            Err(e) => why = e,
        }
    }
    if !ok.is_empty() {
        return Ok(ok);
    }
    if let Some(r) = why.downcast_ref::<Refusal>() {
        reach::log(r, "Stewpot");
    }
    Err(why)
}

/// Written down in the log of the program.
fn noted(r: Refusal) -> Refusal {
    reach::log(&r, "Stewpot");
    r
}

/// Looks names up for addresses that the user chose: only what is said about hosts counts.
struct Listed;

impl Resolve for Listed {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move { Ok(Box::new(look_up(None, name.as_str()).await?.into_iter()) as Addrs) })
    }
}

/// A client that connects only to hosts that may be reached, also after a redirect. Requests go
/// through [`send`], as an address in numbers is not looked up.
pub fn follow(b: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    let hops = reqwest::redirect::Policy::custom(|a| {
        if a.previous().len() >= 10 {
            return a.error("too many redirects");
        }
        match named(a.url()) {
            Ok(()) => a.follow(),
            Err(r) => a.error(noted(r)),
        }
    });
    b.redirect(hops).dns_resolver(Arc::new(Listed))
}

/// What can be said before a lookup. A proxy looks names up itself, so then the name must be enough.
fn named(url: &Url) -> Result<(), Refusal> {
    let network = reach::network();
    let host = bare_host(url);
    if network.is_open() {
        return Ok(());
    }
    let by_name = network.name(host)?;
    if is_loopback(url) {
        return Ok(());
    }
    for (var, proxy) in proxies() {
        // One that is written as an address is not looked up either.
        network.name(bare_host(&proxy)).map_err(|r| Refusal { why: format!("the proxy in {var} may not be used: {}", r.why), ..r })?;
        if !by_name {
            let why = format!("{host} is allowed or blocked by its address, which only the proxy in {var} would see; name it in network.only");
            return Err(Refusal { host: host.into(), rule: "network.only".into(), why });
        }
    }
    Ok(())
}

/// The proxies that requests may go through.
fn proxies() -> Vec<(&'static str, Url)> {
    let set = |k: &'static str| {
        let v = std::env::var(k).ok().filter(|v| !v.trim().is_empty())?;
        let v = if v.contains("://") { v } else { format!("http://{v}") };
        Some((k, Url::parse(&v).ok()?))
    };
    ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"].into_iter().filter_map(set).collect()
}

/// Why a request was not answered.
#[derive(Debug)]
pub enum Failed {
    /// The host may not be reached.
    Refused(Refusal),
    /// Everything else.
    Http(reqwest::Error),
}

impl From<reqwest::Error> for Failed {
    fn from(e: reqwest::Error) -> Self {
        let mut at: Option<&(dyn std::error::Error + 'static)> = Some(&e);
        while let Some(x) = at {
            if let Some(r) = x.downcast_ref::<Refusal>() {
                return Failed::Refused(r.clone());
            }
            at = x.source();
        }
        Failed::Http(e)
    }
}

/// Send a request with a client from [`follow`].
pub async fn send(req: reqwest::RequestBuilder) -> Result<reqwest::Response, Failed> {
    ask(req, named).await
}

/// The same for a client that was made to use no proxy, so that each address is seen here.
pub async fn send_directly(req: reqwest::RequestBuilder) -> Result<reqwest::Response, Failed> {
    ask(req, |url| reach::network().name(bare_host(url)).map(|_| ())).await
}

async fn ask(req: reqwest::RequestBuilder, may: impl FnOnce(&Url) -> Result<(), Refusal>) -> Result<reqwest::Response, Failed> {
    let (client, req) = req.build_split();
    let req = req?;
    may(req.url()).map_err(|r| Failed::Refused(noted(r)))?;
    Ok(client.execute(req).await?)
}

impl Resolve for Guard {
    fn resolve(&self, name: Name) -> Resolving {
        let rule = self.0;
        Box::pin(async move {
            let found = look_up(Some(rule), name.as_str()).await?;
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

/// The innermost cause. The outer ones only say that sending failed.
pub fn cause(e: &dyn std::error::Error) -> String {
    let mut at = e;
    while let Some(next) = at.source() {
        at = next;
    }
    at.to_string()
}

/// The address, and a client that connects only where the rule allows. It is for one request: a
/// kept connection would skip the check. No proxy, which would look the name up itself.
pub fn guarded(url: &str, allow_internal: bool, timeout: Duration) -> Result<(Url, reqwest::Client), String> {
    let (url, rule) = Rule::of(url, allow_internal)?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Arc::new(Guard(rule)))
        .timeout(timeout)
        .user_agent("Stewpot")
        .build()
        .map_err(|e| cause(&e))?;
    Ok((url, client))
}

/// As [`guarded`], for an answer that may go on for long: `quiet` is how long nothing may come.
pub fn guarded_long(url: &str, allow_internal: bool, quiet: Duration) -> Result<(Url, reqwest::Client), String> {
    let (url, rule) = Rule::of(url, allow_internal)?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Arc::new(Guard(rule)))
        .connect_timeout(quiet.min(Duration::from_secs(15)))
        .read_timeout(quiet)
        .user_agent("Stewpot")
        .build()
        .map_err(|e| cause(&e))?;
    Ok((url, client))
}

/// A client for one streamed request over TLS, which connects only where the rule allows. HTTP/1.1
/// only, so that what is sent is what was checked. `ca_pem` are certificate authorities to trust
/// besides the public ones.
pub fn guarded_stream(url: &str, allow_internal: bool, ca_pem: Option<&str>) -> Result<(Url, reqwest::Client), String> {
    let (url, rule) = Rule::of(url, allow_internal)?;
    if url.scheme() != "https" {
        return Err("the address must start with https://".into());
    }
    let mut b = reqwest::Client::builder()
        .https_only(true)
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Arc::new(Guard(rule)))
        .pool_max_idle_per_host(0)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(300));
    for ca in ca_pem.map(authorities).transpose()?.unwrap_or_default() {
        b = b.add_root_certificate(ca);
    }
    Ok((url, b.build().map_err(|e| cause(&e))?))
}

/// The certificates in a PEM text.
fn authorities(pem: &str) -> Result<Vec<reqwest::Certificate>, String> {
    let all = reqwest::Certificate::from_pem_bundle(pem.as_bytes()).map_err(|_| "that is not a certificate in PEM form".to_string())?;
    if all.is_empty() { Err("there is no certificate in it".into()) } else { Ok(all) }
}

/// Whether a PEM text holds certificates that [`guarded_stream`] can use.
pub fn check_authorities(pem: &str) -> Result<(), String> {
    authorities(pem).map(|_| ())
}

/// Look `url` up, and say why it may not be used.
pub async fn check(url: &str, allow_internal: bool) -> Result<(), String> {
    let (url, rule) = Rule::of(url, allow_internal)?;
    look_up(Some(rule), bare_host(&url)).await.map(|_| ()).map_err(|e| e.to_string())
}

/// The host, without the brackets of an IPv6 address.
fn bare_host(url: &Url) -> &str {
    url.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']')
}

/// Whether the address itself, without a lookup, says that it is this computer.
pub fn is_loopback(url: &Url) -> bool {
    let host = bare_host(url);
    host == "localhost" || host.parse::<IpAddr>().is_ok_and(|a| a.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_told_apart() {
        for a in ["1.1.1.1", "172.32.0.1", "100.128.0.1", "2606:4700::1111", "::ffff:1.1.1.1", "64:ff9b::101:101"] {
            assert_eq!(place(a.parse().unwrap()), Place::Public, "{a}");
        }
        for a in ["127.0.0.1", "127.9.9.9", "10.1.2.3", "172.16.0.1", "192.168.1.1", "100.64.0.1", "::1", "fd00::1", "::ffff:127.0.0.1", "64:ff9b::7f00:1"] {
            assert_eq!(place(a.parse().unwrap()), Place::Internal, "{a}");
        }
        for a in ["0.0.0.0", "169.254.169.254", "224.0.0.1", "255.255.255.255", "::", "fe80::1", "ff02::1", "::127.0.0.1", "2002:7f00:1::", "2001:0:1::1", "::ffff:169.254.169.254", "64:ff9b:1::1", "2001:db8::1"] {
            assert_eq!(place(a.parse().unwrap()), Place::Never, "{a}");
        }
    }

    #[test]
    fn numbers_in_any_spelling_are_checked() {
        for u in ["https://127.0.0.1/x", "https://127.1/x", "https://2130706433/", "https://0x7f.1/", "https://[::1]/", "https://[::ffff:10.0.0.1]/", "https://192.168.0.1:8443/"] {
            assert!(Rule::of(u, false).unwrap_err().contains("--allow-internal"), "{u}");
            assert!(Rule::of(u, true).is_ok(), "{u}");
        }
        for u in ["https://169.254.169.254/latest", "http://169.254.169.254/latest", "https://0.0.0.0/", "http://1.1.1.1/", "ftp://1.1.1.1/", "file:///etc/passwd", "hello"] {
            assert!(Rule::of(u, true).is_err(), "{u}");
        }
        assert!(Rule::of("http://example.com/", false).unwrap_err().contains("--allow-internal"));
        assert!(Rule::of("https://1.1.1.1/", false).is_ok());
    }

    #[tokio::test]
    async fn a_name_is_judged_by_what_it_stands_for() {
        assert!(check("https://localhost/x", false).await.unwrap_err().contains("--allow-internal"));
        check("http://localhost/x", true).await.unwrap();
        // `http` is for the network inside, so a public address is left out.
        assert!(Rule { public: false, internal: true }.check("1.1.1.1".parse().unwrap()).is_err());
        for (u, yes) in [("http://localhost:1/", true), ("http://127.0.0.2/", true), ("http://[::1]/", true), ("http://localhost.example.com/", false), ("http://10.0.0.1/", false)] {
            assert_eq!(is_loopback(&Url::parse(u).unwrap()), yes, "{u}");
        }
    }
}

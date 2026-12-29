//! `HostFilterProxy`: the egress filter behind `NetworkAccess::Hosts` (SBX-5, POL-5).
//!
//! A forward proxy on `127.0.0.1` with an ephemeral port. It handles `CONNECT host:port`
//! tunnels (HTTPS and anything else) and plain-HTTP requests in absolute form
//! (`GET http://host/path`). A host is allowed when it equals an allowlist entry or, for an
//! entry `*.domain`, when it is a subdomain of `domain` (the apex itself needs its own entry).
//! Every other host gets `403 Forbidden`. Any port on an allowed host is allowed.
//!
//! A denied host (POL-5) gets `403` whatever allows it: the list, open network or a credential. It
//! is judged by the name in the request, and by the addresses that the name leads to. The connection
//! goes to those addresses, so a second look-up cannot lead elsewhere. (Only the hosts of credentials
//! are looked up again, by `intercept`.) Each request is judged, so a
//! redirect is as well.
//!
//! The proxy authenticates its clients (CSEC-3: no unauthenticated listener, even on
//! loopback). Each proxy has a random token; clients send it as HTTP Basic
//! `Proxy-Authorization`, which every common tool does when the credentials are in the proxy
//! URL, as in [`ProxyHandle::proxy_url`]. Requests without it get `407`.
//!
//! The sandbox backends confine the command so that the proxy port is its only network
//! destination; the proxy is the only thing that talks to the outside.
//!
//! A command that may use stored credentials gets a proxy of its own, which also adds them (see
//! `intercept`). It ends with the command.
//!
//! The proxy stops when its [`ProxyHandle`] is dropped.

use std::collections::BTreeSet;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use rand::Rng as _;
use stewpot_core::credentials::CredentialAccess;
use stewpot_core::denied::Denied;
use stewpot_core::policy::HostPattern;
use stewpot_core::reach::Network;
use stewpot_core::sandbox::{NetworkAccess, Reached, Refused, SandboxError, SandboxProfile};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::intercept::Interceptor;

/// User name the proxy expects in `Proxy-Authorization`.
pub const PROXY_USER: &str = "stewpot";

const MAX_HEAD: usize = 64 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// A set of allowed host names: exact names and `*.domain` suffix patterns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostAllowlist {
    exact: BTreeSet<String>,
    suffixes: BTreeSet<String>,
}

fn normalize_host(h: &str) -> String {
    let h = h.trim();
    let h = h.strip_prefix('[').and_then(|x| x.strip_suffix(']')).unwrap_or(h);
    h.trim_end_matches('.').to_ascii_lowercase()
}

impl HostAllowlist {
    /// Build an allowlist. Entries are case-insensitive; a trailing dot is ignored.
    pub fn new<I, S>(hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut out = HostAllowlist::default();
        for h in hosts {
            let h = h.as_ref().trim();
            if let Some(domain) = h.strip_prefix("*.") {
                let d = normalize_host(domain);
                if !d.is_empty() {
                    out.suffixes.insert(d);
                }
            } else {
                let d = normalize_host(h);
                if !d.is_empty() {
                    out.exact.insert(d);
                }
            }
        }
        out
    }

    /// True when `host` is allowed.
    pub fn matches(&self, host: &str) -> bool {
        let host = normalize_host(host);
        if host.is_empty() {
            return false;
        }
        if self.exact.contains(&host) {
            return true;
        }
        self.suffixes.iter().any(|d| {
            host.len() > d.len() + 1 && host.ends_with(d.as_str()) && host.as_bytes()[host.len() - d.len() - 1] == b'.'
        })
    }

    /// True when nothing is allowed.
    pub fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.suffixes.is_empty()
    }

    /// The entries in canonical form, sorted. Used as the key for sharing proxies.
    pub fn entries(&self) -> Vec<String> {
        self.exact.iter().cloned().chain(self.suffixes.iter().map(|d| format!("*.{d}"))).collect()
    }
}

struct State {
    allow: HostAllowlist,
    /// Every host is allowed that is not denied.
    any: bool,
    /// Hosts that nothing opens: not the list, not `any`, and not a credential.
    denied: Denied,
    /// Adds credentials, for the hosts they are for.
    credentials: Option<Arc<Interceptor>>,
    /// Where refused hosts are written down.
    refused: Option<Refused>,
    /// Where to write down the hosts it connects to.
    reached: Option<Reached>,
    /// The expected `Proxy-Authorization` header value.
    expected_auth: String,
}

impl State {
    /// Take over what a profile says.
    fn follow(&mut self, profile: &SandboxProfile) {
        self.any = profile.network == NetworkAccess::Any;
        self.denied = Denied { paths: vec![], ..profile.denied.clone() };
        self.refused = profile.refused.clone();
        self.reached = profile.reached.clone();
    }

    /// Write down that a host was refused, and why.
    fn note(&self, host: &str, rule: &str) {
        if let Some(r) = &self.refused {
            r.add(host);
        }
        if let Some(r) = &self.reached {
            r.refused(host, rule);
        }
        tracing::info!(%host, rule, "egress proxy refused a host");
    }

    /// Why a host is closed whatever else is said about it, judged by the name asked for.
    fn closed(&self, name: &str) -> Option<(String, String)> {
        if let Err(r) = self.denied.network.name(name) {
            return Some((r.rule, r.why));
        }
        if self.denied.hosts.is_empty() {
            return None;
        }
        let deny = |why| Some(("deny".to_string(), why));
        // Some systems turn `ｅvil.example` into `evil.example` when they look it up.
        if !name.is_ascii() {
            return deny(format!("host has letters outside ASCII, which cannot be checked against the deny list; write it as xn--…: {name}"));
        }
        self.denied.host(name).then(|| format!("host is on the deny list: {name}")).and_then(deny)
    }

    /// The same, by the addresses that the name led to. The connection goes to these and no others.
    fn closed_at(&self, name: &str, to: &[SocketAddr]) -> Option<(String, String)> {
        if let Some(r) = to.iter().find_map(|a| self.denied.network.address(name, a.ip()).err()) {
            return Some((r.rule, r.why));
        }
        let deny = |why| Some(("deny".to_string(), why));
        if let Some(a) = to.iter().find(|a| self.denied.address(a.ip())) {
            return deny(format!("host is on the deny list: {name} is {}", a.ip()));
        }
        // Nobody chose this address by allowing it, and it may be that of a denied name.
        let chosen = !self.any || self.allow.matches(name);
        let elsewhere = to.iter().any(|a| !a.ip().is_loopback());
        (is_number(name) && !chosen && elsewhere && self.denied.names())
            .then(|| format!("host is an address, which cannot be checked against the names on the deny list; ask for it by name: {name}"))
            .and_then(deny)
    }
}

/// Whether a host is written as an address. `127.1`, `0x7f000001` and `017700000001` are as well.
fn is_number(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or(host).to_ascii_lowercase();
    host.contains(':') || !last.is_empty() && (last.bytes().all(|b| b.is_ascii_digit()) || last.strip_prefix("0x").is_some_and(|x| x.bytes().all(|b| b.is_ascii_hexdigit())))
}

/// A running proxy. Dropping it stops the proxy and closes its connections.
#[derive(Debug)]
pub struct ProxyHandle {
    port: u16,
    token: String,
    allow: HostAllowlist,
    cancel: CancellationToken,
    /// More variables for the command.
    env: Vec<(String, String)>,
    /// The private network namespace the proxy listens in, if any.
    #[cfg(target_os = "linux")]
    netns: Option<crate::netns::NetNs>,
}

impl ProxyHandle {
    /// The process holding the proxy's private network namespace, for `nsenter -t`.
    pub(crate) fn netns_pid(&self) -> Option<i32> {
        #[cfg(target_os = "linux")]
        return self.netns.as_ref().map(|n| n.pid());
        #[cfg(not(target_os = "linux"))]
        None
    }

    /// The loopback port the proxy listens on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The proxy URL with credentials: `http://stewpot:<token>@127.0.0.1:<port>`.
    pub fn proxy_url(&self) -> String {
        format!("http://{PROXY_USER}:{}@127.0.0.1:{}", self.token, self.port)
    }

    /// The value of the `Proxy-Authorization` header clients must send.
    pub fn proxy_authorization(&self) -> String {
        basic_auth(&self.token)
    }

    /// The hosts this proxy allows.
    pub fn allowlist(&self) -> &HostAllowlist {
        &self.allow
    }

    /// Environment variables that point common tools at the proxy: `HTTP_PROXY`,
    /// `HTTPS_PROXY` and `ALL_PROXY`, in upper and lower case.
    pub fn proxy_env(&self) -> Vec<(String, String)> {
        let url = self.proxy_url();
        ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"]
            .iter()
            .flat_map(|k| [(k.to_string(), url.clone()), (k.to_ascii_lowercase(), url.clone())])
            .chain(self.env.iter().cloned())
            .collect()
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn basic_auth(token: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{PROXY_USER}:{token}")))
}

/// The hosts a profile lists.
fn hosts(profile: &SandboxProfile) -> &[String] {
    match &profile.network {
        NetworkAccess::Hosts(h) => h,
        _ => &[],
    }
}

/// The host-filtering forward proxy. See the module docs.
pub struct HostFilterProxy;

impl HostFilterProxy {
    /// Start a proxy on the current tokio runtime. Returns the handle and the port.
    ///
    /// The proxy runs as long as the handle lives and the runtime is running.
    pub async fn start<I, S>(hosts: I) -> io::Result<(ProxyHandle, u16)>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let (handle, state) = Self::prepare(hosts, listener.local_addr()?.port());
        tokio::spawn(serve(listener, state, handle.cancel.clone()));
        let port = handle.port;
        Ok((handle, port))
    }

    /// Start a proxy on its own thread with its own single-threaded runtime.
    ///
    /// Usable from synchronous code and independent of any caller runtime. This is what
    /// the sandbox backends use, because `Sandbox::wrap` is synchronous.
    pub fn start_on_thread<I, S>(hosts: I) -> io::Result<(ProxyHandle, u16)>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self::serve_on_thread(std::net::TcpListener::bind(("127.0.0.1", 0))?, |port| Self::prepare(hosts, port))
    }

    /// Start one on its own thread. When `isolated`, it listens on loopback inside a new private network
    /// namespace that has no other way out (Linux only).
    fn start_with(make: impl FnOnce(u16) -> (ProxyHandle, Arc<State>), isolated: bool) -> io::Result<ProxyHandle> {
        if isolated {
            #[cfg(target_os = "linux")]
            {
                let (ns, listener) = crate::netns::NetNs::create()?;
                let (mut handle, _) = Self::serve_on_thread(listener, make)?;
                handle.netns = Some(ns);
                return Ok(handle);
            }
            #[cfg(not(target_os = "linux"))]
            return Err(io::Error::new(io::ErrorKind::Unsupported, "network namespaces need Linux"));
        }
        Ok(Self::serve_on_thread(std::net::TcpListener::bind(("127.0.0.1", 0))?, make)?.0)
    }

    /// A proxy for one command, which adds the credentials it may use. It ends with the command.
    fn start_for(profile: &SandboxProfile, access: &CredentialAccess, isolated: bool) -> Result<Arc<ProxyHandle>, SandboxError> {
        let start = || -> io::Result<ProxyHandle> {
            let (adds, files) = Interceptor::new(access.gate.clone())?;
            let adds = Arc::new(adds);
            access.keep(files);
            let make = |port| {
                let (mut handle, mut state) = Self::prepare(hosts(profile), port);
                handle.env = adds.env().to_vec();
                if let Some(s) = Arc::get_mut(&mut state) {
                    s.follow(profile);
                    s.credentials = Some(adds);
                    s.refused = None;
                }
                (handle, state)
            };
            Self::start_with(make, isolated)
        };
        let handle = Arc::new(start().map_err(|e| SandboxError(format!("cannot start the proxy for credentials: {e}")))?);
        access.keep(handle.clone());
        Ok(handle)
    }

    /// A proxy for one program, which writes down the hosts it refuses and those it reaches. It ends
    /// with the program.
    fn start_noting(profile: &SandboxProfile, isolated: bool) -> Result<Arc<ProxyHandle>, SandboxError> {
        let make = |port| {
            let (handle, mut state) = Self::prepare(hosts(profile), port);
            if let Some(s) = Arc::get_mut(&mut state) {
                s.follow(profile);
            }
            (handle, state)
        };
        let handle = Arc::new(Self::start_with(make, isolated).map_err(cannot_start)?);
        if let Some(r) = profile.refused.as_ref().or(profile.reached.as_ref()) {
            r.keep(handle.clone());
        }
        Ok(handle)
    }

    fn serve_on_thread(std_listener: std::net::TcpListener, make: impl FnOnce(u16) -> (ProxyHandle, Arc<State>)) -> io::Result<(ProxyHandle, u16)> {
        std_listener.set_nonblocking(true)?;
        let (handle, state) = make(std_listener.local_addr()?.port());
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let cancel = handle.cancel.clone();
        std::thread::Builder::new().name(format!("stewpot-proxy-{}", handle.port)).spawn(move || {
            rt.block_on(async move {
                match TcpListener::from_std(std_listener) {
                    Ok(listener) => serve(listener, state, cancel).await,
                    Err(e) => tracing::error!(error = %e, "egress proxy failed to start"),
                }
            });
        })?;
        let port = handle.port;
        Ok((handle, port))
    }

    fn prepare<I, S>(hosts: I, port: u16) -> (ProxyHandle, Arc<State>)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let allow = HostAllowlist::new(hosts);
        let token: String =
            rand::thread_rng().sample_iter(&rand::distributions::Alphanumeric).take(32).map(char::from).collect();
        let state = Arc::new(State { allow: allow.clone(), any: false, denied: Denied::default(), credentials: None, refused: None, reached: None, expected_auth: basic_auth(&token) });
        let handle = ProxyHandle {
            port,
            token,
            allow,
            cancel: CancellationToken::new(),
            env: vec![],
            #[cfg(target_os = "linux")]
            netns: None,
        };
        (handle, state)
    }
}

/// What makes two shared proxies different: whether it is isolated in its own network namespace, its
/// host set, whether every host is allowed, and what is closed.
type PoolKey = (bool, Vec<String>, bool, Vec<HostPattern>, Network);

/// Proxies shared per distinct host set.
///
/// The backends call [`ProxyPool::get`] from `wrap`: the first profile with a given host set
/// starts a proxy (on its own thread) and later profiles with the same set reuse it. Proxies
/// live as long as the pool.
#[derive(Debug, Default)]
pub struct ProxyPool {
    proxies: Mutex<Vec<(PoolKey, Arc<ProxyHandle>)>>,
}

impl ProxyPool {
    /// An empty pool.
    pub fn new() -> Self {
        ProxyPool::default()
    }

    /// The proxy for this host set, started on first use.
    pub fn get(&self, hosts: &[String]) -> Result<Arc<ProxyHandle>, SandboxError> {
        self.shared(hosts, false, &Denied::default(), false)
    }

    /// The proxy that a command with this profile goes through. `None`: it has no network, or all of it
    /// and needs none.
    pub(crate) fn for_command(&self, profile: &SandboxProfile, isolated: bool) -> Result<Option<Arc<ProxyHandle>>, SandboxError> {
        if let Some(c) = &profile.credentials {
            return HostFilterProxy::start_for(profile, c, isolated).map(Some);
        }
        let some = match &profile.network {
            NetworkAccess::None => false,
            NetworkAccess::Hosts(h) => !h.is_empty(),
            NetworkAccess::Any => !profile.open_network(),
        };
        let any = profile.network == NetworkAccess::Any;
        match (some, profile.refused.is_some(), profile.reached.is_some()) {
            _ if profile.open_network() => Ok(None),
            (true, true, _) | (true, _, true) | (false, true, _) => HostFilterProxy::start_noting(profile, isolated).map(Some),
            (true, false, false) => self.shared(hosts(profile), any, &profile.denied, isolated).map(Some),
            (false, false, _) => Ok(None),
        }
    }

    fn shared(&self, hosts: &[String], any: bool, denied: &Denied, isolated: bool) -> Result<Arc<ProxyHandle>, SandboxError> {
        let entries = HostAllowlist::new(hosts).entries();
        let key = (isolated, entries, any, denied.hosts.clone(), denied.network.clone());
        let mut all = self.proxies.lock().map_err(|_| SandboxError("proxy pool lock poisoned".into()))?;
        if let Some((_, h)) = all.iter().find(|(k, _)| *k == key) {
            return Ok(h.clone());
        }
        let make = |port| {
            let (handle, mut state) = HostFilterProxy::prepare(&key.1, port);
            if let Some(s) = Arc::get_mut(&mut state) {
                s.any = any;
                s.denied = Denied { paths: vec![], hosts: key.3.clone(), network: key.4.clone() };
            }
            (handle, state)
        };
        let handle = HostFilterProxy::start_with(make, isolated).map_err(cannot_start)?;
        let handle = Arc::new(handle);
        all.push((key, handle.clone()));
        Ok(handle)
    }

    /// Number of running proxies.
    pub fn len(&self) -> usize {
        self.proxies.lock().map(|m| m.len()).unwrap_or(0)
    }

    /// True when no proxy has been started.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Ubuntu lets bubblewrap make namespaces, and nobody else. Then all works but what has some network.
fn cannot_start(e: io::Error) -> SandboxError {
    let help = match e.kind() {
        io::ErrorKind::PermissionDenied if cfg!(target_os = "linux") => ". A sandbox that reaches some hosts needs a user namespace of Stewpot's own, which this system does not allow it. On Ubuntu: `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`, or an AppArmor profile for stewpot that has `userns,`",
        _ => "",
    };
    SandboxError(format!("cannot start egress proxy: {e}{help}"))
}

async fn serve(listener: TcpListener, state: Arc<State>, cancel: CancellationToken) {
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let state = state.clone();
                    let cancel = cancel.clone();
                    tokio::spawn(async move {
                        tokio::select! {
                            _ = cancel.cancelled() => {}
                            r = handle_conn(stream, &state) => {
                                if let Err(e) = r {
                                    tracing::debug!(error = %e, "egress proxy connection ended with error");
                                }
                            }
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!(error = %e, "egress proxy accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }
}

struct Request<'a> {
    method: &'a str,
    target: &'a str,
    version: &'a str,
    headers: Vec<(&'a str, &'a str)>,
}

impl Request<'_> {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| *v)
    }
}

fn parse_head(head: &str) -> Option<Request<'_>> {
    // A bare CR or LF would be a line break to some servers: a header we did not see.
    if head.split("\r\n").any(|l| l.contains(['\r', '\n', '\0'])) {
        return None;
    }
    let mut lines = head.split("\r\n");
    let mut parts = lines.next()?.split(' ');
    let method = parts.next().filter(|s| !s.is_empty())?;
    let target = parts.next().filter(|s| !s.is_empty())?;
    let version = parts.next().filter(|s| s.starts_with("HTTP/"))?;
    if parts.next().is_some() {
        return None;
    }
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (k, v) = line.split_once(':')?;
        // `Name : value` and folded lines are read differently by different servers.
        if k.is_empty() || k.contains([' ', '\t']) {
            return None;
        }
        headers.push((k, v.trim()));
    }
    Some(Request { method, target, version, headers })
}

/// Split `host:port`, `[v6]:port` or a bare host, with `default_port` when none is given.
fn split_host_port(authority: &str, default_port: Option<u16>) -> Option<(String, u16)> {
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (h, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None if after.is_empty() => default_port?,
            None => return None,
        };
        (h.to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().ok()?),
            None => (authority.to_string(), default_port?),
        }
    };
    if host.is_empty() || host.contains(['/', '@', ' ']) {
        return None;
    }
    Some((host, port))
}

/// Parse `http://[userinfo@]host[:port][/path]` into host, port and origin-form path.
fn parse_absolute_http(target: &str) -> Option<(String, u16, String)> {
    let scheme_end = target.find("://")?;
    if !target[..scheme_end].eq_ignore_ascii_case("http") {
        return None;
    }
    let rest = &target[scheme_end + 3..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let authority = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    let mut path = rest[end..].to_string();
    if !path.starts_with('/') {
        path.insert(0, '/');
    }
    let (host, port) = split_host_port(authority, Some(80))?;
    Some((host, port, path))
}

/// The request parsers, for `fuzz/`.
#[cfg(fuzzing)]
pub fn fuzz_request(head: &str) {
    let Some(r) = parse_head(head) else { return };
    let target = split_host_port(r.target, None).map(|(h, p)| (h, p, String::new())).or_else(|| parse_absolute_http(r.target));
    let fields = r.headers.iter().flat_map(|(k, v)| [*k, *v]).chain([r.method, r.target, r.version]);
    for f in fields {
        assert!(!f.contains(['\r', '\n', '\0']), "line break in {f:?}");
    }
    if let Some((host, _, path)) = target {
        assert!(!host.is_empty() && !host.contains(['/', '@', ' ']), "bad host {host:?}");
        assert!(!path.contains(' '), "bad path {path:?}");
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn respond(stream: &mut TcpStream, code: u16, reason: &str, body: &str) -> io::Result<()> {
    let extra = if code == 407 { "Proxy-Authenticate: Basic realm=\"stewpot\"\r\n" } else { "" };
    let msg = format!(
        "HTTP/1.1 {code} {reason}\r\n{extra}Content-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(msg.as_bytes()).await?;
    stream.shutdown().await
}

/// Read up to the end of the request head. Returns the head and any bytes read past it.
async fn read_head(stream: &mut TcpStream) -> io::Result<Option<(String, Vec<u8>)>> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(pos + 4);
            buf.truncate(pos);
            return Ok(String::from_utf8(buf).ok().map(|h| (h, rest)));
        }
        if buf.len() > MAX_HEAD {
            return Ok(None);
        }
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "client closed before request head"));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

async fn handle_conn(mut client: TcpStream, state: &State) -> io::Result<()> {
    let head = match tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut client)).await {
        Ok(Ok(Some(h))) => h,
        Ok(Ok(None)) => return respond(&mut client, 400, "Bad Request", "malformed request head\n").await,
        Ok(Err(e)) => return Err(e),
        Err(_) => return respond(&mut client, 408, "Request Timeout", "request head timed out\n").await,
    };
    let (head, rest) = head;
    let Some(req) = parse_head(&head) else {
        return respond(&mut client, 400, "Bad Request", "malformed request\n").await;
    };

    let authorized =
        req.header("Proxy-Authorization").is_some_and(|v| ct_eq(v.as_bytes(), state.expected_auth.as_bytes()));
    if !authorized {
        return respond(&mut client, 407, "Proxy Authentication Required", "proxy authentication required\n").await;
    }

    let connect = req.method.eq_ignore_ascii_case("CONNECT");
    let (host, port, path) = if connect {
        match split_host_port(req.target, None) {
            Some((h, p)) => (h, p, String::new()),
            None => return respond(&mut client, 400, "Bad Request", "CONNECT needs host:port\n").await,
        }
    } else {
        match parse_absolute_http(req.target) {
            Some(t) => t,
            None => {
                return respond(&mut client, 400, "Bad Request", "only CONNECT and absolute http:// requests are proxied\n")
                    .await
            }
        }
    };

    let name = normalize_host(&host);
    let deny = |(rule, why): (String, String)| {
        state.note(&name, &rule);
        why + "\n"
    };
    if let Some(why) = state.closed(&name) {
        return respond(&mut client, 403, "Forbidden", &deny(why)).await;
    }
    let open = state.any || state.allow.matches(&host);
    let adds = state.credentials.as_ref().filter(|a| connect && a.takes(&name, port));
    // Looked up once: what is checked here is what the connection goes to.
    let mut to = vec![];
    if open || adds.is_some() && state.denied.any_host() {
        to = match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host.as_str(), port))).await {
            Ok(Ok(a)) => a.collect(),
            Ok(Err(e)) => return respond(&mut client, 502, "Bad Gateway", &format!("cannot reach {host}:{port}: {e}\n")).await,
            Err(_) => return respond(&mut client, 504, "Gateway Timeout", &format!("timed out reaching {host}:{port}\n")).await,
        };
        if let Some(why) = state.closed_at(&name, &to) {
            return respond(&mut client, 403, "Forbidden", &deny(why)).await;
        }
    }
    if let Some(adds) = adds {
        // It may let the request through even when no rule opens the host.
        if let Some(r) = &state.reached {
            r.reached(&normalize_host(&host));
        }
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
        let (read, write) = client.into_split();
        let stream = tokio::io::join(std::io::Cursor::new(rest).chain(read), write);
        return adds.clone().serve(stream, normalize_host(&host), port, open).await;
    }
    if !open {
        state.note(&name, "sandbox.network");
        return respond(&mut client, 403, "Forbidden", &format!("host not in sandbox allowlist: {host}\n")).await;
    }

    // Before the connection: what comes back is untrusted content, however it ends.
    if let Some(r) = &state.reached {
        r.reached(&normalize_host(&host));
    }
    let mut upstream = match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(&to[..])).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return respond(&mut client, 502, "Bad Gateway", &format!("cannot reach {host}:{port}: {e}\n")).await,
        Err(_) => return respond(&mut client, 504, "Gateway Timeout", &format!("timed out reaching {host}:{port}\n")).await,
    };

    if connect {
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    } else {
        // The Host header is ours, so a request cannot name a site other than the one checked.
        let name = if host.contains(':') { format!("[{host}]") } else { host.clone() };
        let name = if port == 80 { name } else { format!("{name}:{port}") };
        let mut out = format!("{} {} {}\r\nHost: {name}\r\n", req.method, path, req.version);
        for (k, v) in &req.headers {
            let drop = ["host", "proxy-authorization", "proxy-connection", "connection", "keep-alive"]
                .iter()
                .any(|h| k.eq_ignore_ascii_case(h));
            if !drop {
                out.push_str(&format!("{k}: {v}\r\n"));
            }
        }
        out.push_str("Connection: close\r\n\r\n");
        upstream.write_all(out.as_bytes()).await?;
    }
    if !rest.is_empty() {
        upstream.write_all(&rest).await?;
    }
    tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_matching() {
        let a = HostAllowlist::new(["Example.COM.", "*.github.com", "  crates.io "]);
        assert!(a.matches("example.com"));
        assert!(a.matches("EXAMPLE.com."));
        assert!(!a.matches("www.example.com"));
        assert!(a.matches("api.github.com"));
        assert!(a.matches("a.b.github.com"));
        assert!(!a.matches("github.com"));
        assert!(!a.matches("evilgithub.com"));
        assert!(!a.matches("github.com.evil.net"));
        assert!(a.matches("crates.io"));
        assert!(!a.matches(""));
        assert_eq!(a.entries(), vec!["crates.io", "example.com", "*.github.com"]);
        assert!(HostAllowlist::new(Vec::<String>::new()).is_empty());
    }

    #[test]
    fn host_port_parsing() {
        assert_eq!(split_host_port("example.com:443", None), Some(("example.com".into(), 443)));
        assert_eq!(split_host_port("[::1]:8080", None), Some(("::1".into(), 8080)));
        assert_eq!(split_host_port("example.com", None), None);
        assert_eq!(split_host_port("example.com", Some(80)), Some(("example.com".into(), 80)));
        assert_eq!(split_host_port("example.com:notaport", None), None);
        assert_eq!(split_host_port(":443", None), None);
    }

    #[test]
    fn absolute_uri_parsing_uses_the_real_host() {
        assert_eq!(parse_absolute_http("http://example.com/a?b"), Some(("example.com".into(), 80, "/a?b".into())));
        assert_eq!(parse_absolute_http("http://example.com"), Some(("example.com".into(), 80, "/".into())));
        assert_eq!(parse_absolute_http("HTTP://h:81/x"), Some(("h".into(), 81, "/x".into())));
        // Userinfo is not the host: the request goes to evil.net and must be checked as such.
        assert_eq!(parse_absolute_http("http://allowed.com@evil.net/"), Some(("evil.net".into(), 80, "/".into())));
        assert_eq!(parse_absolute_http("https://example.com/"), None);
        assert_eq!(parse_absolute_http("/relative"), None);
    }

    #[test]
    fn ambiguous_heads_are_refused() {
        assert!(parse_head("GET http://a/ HTTP/1.1\r\nX: 1\r\nY: 2").is_some());
        for h in ["X: 1\nHost: evil", "X: 1\rHost: evil", "X : 1", " folded: 1", ": 1", "X"] {
            assert!(parse_head(&format!("GET http://a/ HTTP/1.1\r\n{h}")).is_none(), "{h:?}");
        }
    }

    #[tokio::test]
    async fn host_header_is_the_checked_host() {
        let (origin_port, mut seen) = origin().await;
        let (proxy, port) = HostFilterProxy::start(["localhost"]).await.unwrap();
        let auth = proxy.proxy_authorization();
        let req = format!("GET http://localhost:{origin_port}/ HTTP/1.1\r\nHost: evil.test\r\nProxy-Authorization: {auth}\r\n\r\n");
        assert!(exchange(port, req).await.ends_with("hello"));
        let head = seen.recv().await.unwrap();
        assert!(head.contains(&format!("Host: localhost:{origin_port}\r\n")) && !head.contains("evil"), "{head}");
    }

    /// A proxy for a profile with this network and these denied hosts, and what it says to a request.
    fn denying(network: NetworkAccess, hosts: &[&str]) -> Arc<ProxyHandle> {
        limited(network, hosts, Network::default(), None)
    }

    fn limited(network: NetworkAccess, hosts: &[&str], lists: Network, reached: Option<Reached>) -> Arc<ProxyHandle> {
        let host = |h: &&str| match h.strip_prefix("*.") {
            _ if *h == "*" => HostPattern::Any,
            Some(d) => HostPattern::Domain(d.into()),
            None => HostPattern::Exact(h.to_string()),
        };
        let profile = SandboxProfile {
            fixed: vec![],
            read_roots: vec![],
            write_roots: vec![],
            deny_paths: vec![],
            denied: Denied { paths: vec![], hosts: hosts.iter().map(host).collect(), network: lists },
            exceptions: vec![],
            network,
            credentials: None,
            refused: Some(Refused::default()),
            reached,
            limits: Default::default(),
        };
        ProxyPool::new().for_command(&profile, false).unwrap().unwrap()
    }

    async fn connect(p: &ProxyHandle, to: &str) -> String {
        exchange(p.port(), format!("CONNECT {to} HTTP/1.1\r\nProxy-Authorization: {}\r\n\r\n", p.proxy_authorization())).await
    }

    /// Windows does not take the old ways to write an IPv4 address, so there is nothing to connect to.
    fn no_address_here(to: &str, answer: &str) -> bool {
        let old = ["127.1", "0x7f000001", "2130706433", "0", "0xc0000201:1"].contains(&to);
        cfg!(windows) && old && answer.starts_with("HTTP/1.1 502") && answer.contains("cannot reach")
    }

    #[tokio::test]
    async fn a_denied_host_is_closed_in_every_spelling() {
        let (port, _seen) = origin().await;
        let hosts = |h: &[&str]| NetworkAccess::Hosts(h.iter().map(|h| h.to_string()).collect());
        // By name, whatever allows it.
        for network in [NetworkAccess::Any, hosts(&["evil.test", "*.evil.test"])] {
            let p = denying(network, &["*.evil.test"]);
            for to in ["evil.test:1", "EVIL.test.:1", "a.b.evil.test:1", "evil.test..:1"] {
                let a = connect(&p, to).await;
                assert!(a.starts_with("HTTP/1.1 403") && a.contains("on the deny list"), "{to}: {a}");
            }
            let a = connect(&p, "ｅvil.test:1").await;
            assert!(a.starts_with("HTTP/1.1 403"), "{a}");
            assert!(!connect(&p, "notevil.test:1").await.contains("on the deny list"));
        }
        // An address, in every way to write it, and by a name that leads to it.
        for network in [NetworkAccess::Any, hosts(&["127.0.0.1", "127.1", "0x7f000001", "2130706433", "localhost", "::ffff:127.0.0.1", "0"])] {
            let p = denying(network, &["127.0.0.1"]);
            for to in ["127.0.0.1", "127.1", "0x7f000001", "2130706433", "localhost", "[::ffff:127.0.0.1]", "0"] {
                let a = connect(&p, &format!("{to}:{port}")).await;
                assert!(a.starts_with("HTTP/1.1 403") && a.contains("on the deny list") || no_address_here(to, &a), "{to}: {a}");
            }
        }
        // A name also closes its address where it is known, and `localhost` stands for all of its own.
        let p = denying(NetworkAccess::Any, &["localhost"]);
        assert!(connect(&p, &format!("127.0.0.1:{port}")).await.starts_with("HTTP/1.1 403"));
        let p = denying(NetworkAccess::Any, &["*"]);
        assert!(connect(&p, &format!("localhost:{port}")).await.starts_with("HTTP/1.1 403"));
    }

    /// What the administrator closed stays closed, whatever the sandbox of the user opens (NET-3).
    #[tokio::test]
    async fn the_administrators_lists_hold_for_commands_and_name_their_rule() {
        use stewpot_core::reach::By;
        let (port, _seen) = origin().await;
        let list = |only: Option<&[&str]>, block: &[&str]| {
            let own = |l: &[&str]| l.iter().map(|h| h.to_string()).collect::<Vec<_>>();
            Network::default().with(By::Administrator, only.map(own).as_deref(), &own(block)).unwrap()
        };
        let noted = Reached::default();
        let p = limited(NetworkAccess::Any, &[], list(Some(&["good.test"]), &["127.0.0.0/8"]), Some(noted.clone()));
        for (to, why) in [("evil.test:1", "network.only"), ("192.0.2.1:1", "network.only"), ("GOOD.test.evil.test:1", "network.only"), (&*format!("localhost:{port}"), "network.block"), (&*format!("[::ffff:127.0.0.1]:{port}"), "network.block")] {
            let a = connect(&p, to).await;
            assert!(a.starts_with("HTTP/1.1 403") && a.contains(why), "{to}: {a}");
        }
        assert!(!connect(&p, "good.test:1").await.starts_with("HTTP/1.1 403"));
        let rules = noted.refusals();
        assert!(rules.contains(&("evil.test".into(), "network.only".into())) && rules.contains(&("localhost".into(), "network.block 127.0.0.0/8".into())), "{rules:?}");
        // What the administrator allows is not opened by that.
        let p = limited(NetworkAccess::Hosts(vec!["other.test".into()]), &[], list(Some(&["good.test"]), &[]), Some(noted.clone()));
        assert!(connect(&p, "good.test:1").await.starts_with("HTTP/1.1 403"));
        assert!(noted.refusals().contains(&("good.test".into(), "sandbox.network".into())));
    }

    /// An address says nothing about the name it belongs to, so it could be that of a denied host.
    #[tokio::test]
    async fn an_address_is_no_way_around_a_denied_name() {
        let (port, _seen) = origin().await;
        let p = denying(NetworkAccess::Any, &["evil.test"]);
        for to in ["192.0.2.1:1", "0xc0000201:1", "[2001:db8::1]:1", "[::ffff:192.0.2.1]:1"] {
            let a = connect(&p, to).await;
            assert!(a.starts_with("HTTP/1.1 403") && a.contains("ask for it by name") || no_address_here(to, &a), "{to}: {a}");
        }
        // Servers on this computer are not what a public name leads to.
        let through = format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\nProxy-Authorization: {}\r\n\r\nGET / HTTP/1.1\r\n\r\n", p.proxy_authorization());
        assert!(exchange(p.port(), through).await.starts_with("HTTP/1.1 200"));
        // Someone allowed this one by name of the address, and here only an address is denied.
        let to = ["192.0.2.1:1".parse().unwrap()];
        let state = |any: bool, denied: &str| {
            let (_, mut s) = HostFilterProxy::prepare(["192.0.2.1"].iter().filter(|_| !any), 1);
            let st = Arc::get_mut(&mut s).unwrap();
            (st.any, st.denied.hosts) = (any, vec![HostPattern::Exact(denied.into())]);
            s
        };
        assert!(state(true, "evil.test").closed_at("192.0.2.1", &to).is_some());
        assert!(state(false, "evil.test").closed_at("192.0.2.1", &to).is_none());
        assert!(state(true, "192.0.2.9").closed_at("192.0.2.1", &to).is_none());
    }

    #[test]
    fn proxy_env_has_both_cases_and_credentials() {
        let (handle, _state) = HostFilterProxy::prepare(["a.com"], 1234);
        let env = handle.proxy_env();
        let keys: Vec<_> = env.iter().map(|(k, _)| k.as_str()).collect();
        for k in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
            assert!(keys.contains(&k), "missing {k}");
        }
        assert!(env[0].1.starts_with("http://stewpot:") && env[0].1.ends_with("@127.0.0.1:1234"));
    }

    /// A local origin server that answers every connection with a fixed HTTP response
    /// and reports the request head it saw.
    async fn origin() -> (u16, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let tx = tx.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match s.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello").await;
                    let _ = s.shutdown().await;
                });
            }
        });
        (port, rx)
    }

    async fn exchange(proxy_port: u16, request: String) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", proxy_port)).await.unwrap();
        s.write_all(request.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut out)).await.unwrap().unwrap();
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test]
    async fn connect_to_allowed_host_tunnels_and_other_host_is_refused() {
        let (origin_port, mut seen) = origin().await;
        let (proxy, port) = HostFilterProxy::start(["localhost"]).await.unwrap();
        let auth = proxy.proxy_authorization();

        let ok = exchange(
            port,
            format!(
                "CONNECT localhost:{origin_port} HTTP/1.1\r\nHost: localhost:{origin_port}\r\nProxy-Authorization: {auth}\r\n\r\nGET / HTTP/1.1\r\nHost: localhost\r\n\r\n"
            ),
        )
        .await;
        assert!(ok.starts_with("HTTP/1.1 200 Connection Established"), "{ok}");
        assert!(ok.ends_with("hello"), "{ok}");
        assert!(seen.recv().await.unwrap().starts_with("GET / HTTP/1.1"));

        // Same server, but by an address that is not on the allowlist.
        let denied = exchange(
            port,
            format!("CONNECT 127.0.0.1:{origin_port} HTTP/1.1\r\nProxy-Authorization: {auth}\r\n\r\n"),
        )
        .await;
        assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");
    }

    #[tokio::test]
    async fn plain_http_is_forwarded_in_origin_form_without_proxy_credentials() {
        let (origin_port, mut seen) = origin().await;
        let (proxy, port) = HostFilterProxy::start(["*.localhost", "localhost"]).await.unwrap();
        let auth = proxy.proxy_authorization();
        let resp = exchange(
            port,
            format!(
                "GET http://localhost:{origin_port}/path?q=1 HTTP/1.1\r\nHost: localhost:{origin_port}\r\nProxy-Authorization: {auth}\r\nProxy-Connection: keep-alive\r\n\r\n"
            ),
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
        assert!(resp.ends_with("hello"));
        let head = seen.recv().await.unwrap();
        assert!(head.starts_with("GET /path?q=1 HTTP/1.1\r\n"), "{head}");
        assert!(!head.to_ascii_lowercase().contains("proxy-"), "{head}");
        assert!(head.contains("Connection: close"));

        let denied = exchange(
            port,
            format!("GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\nProxy-Authorization: {auth}\r\n\r\n"),
        )
        .await;
        assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");
    }

    #[tokio::test]
    async fn missing_or_wrong_credentials_get_407() {
        let (origin_port, _seen) = origin().await;
        let (_proxy, port) = HostFilterProxy::start(["localhost"]).await.unwrap();
        let none = exchange(port, format!("CONNECT localhost:{origin_port} HTTP/1.1\r\n\r\n")).await;
        assert!(none.starts_with("HTTP/1.1 407"), "{none}");
        assert!(none.contains("Proxy-Authenticate: Basic"));
        let wrong = exchange(
            port,
            format!("CONNECT localhost:{origin_port} HTTP/1.1\r\nProxy-Authorization: {}\r\n\r\n", basic_auth("nope")),
        )
        .await;
        assert!(wrong.starts_with("HTTP/1.1 407"), "{wrong}");
    }

    #[tokio::test]
    async fn malformed_request_gets_400() {
        let (_proxy, port) = HostFilterProxy::start(["localhost"]).await.unwrap();
        let resp = exchange(port, "garbage\r\n\r\n".into()).await;
        assert!(resp.starts_with("HTTP/1.1 400"), "{resp}");
    }

    #[tokio::test]
    async fn dropping_the_handle_stops_the_proxy() {
        let (proxy, port) = HostFilterProxy::start(["localhost"]).await.unwrap();
        drop(proxy);
        // Let the accept loop observe the cancellation and release the socket.
        let mut refused = false;
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
                refused = true;
                break;
            }
        }
        assert!(refused, "proxy still accepting after drop");
    }

    #[test]
    fn pool_shares_one_proxy_per_host_set_and_threaded_proxy_works() {
        let pool = ProxyPool::new();
        let a = pool.get(&["b.com".into(), "A.com".into()]).unwrap();
        let b = pool.get(&["a.com".into(), "b.com".into(), "a.com".into()]).unwrap();
        let c = pool.get(&["c.com".into()]).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!(pool.len(), 2);

        // The threaded proxy answers without any caller runtime.
        let mut s = std::net::TcpStream::connect(("127.0.0.1", c.port())).unwrap();
        use std::io::{Read, Write};
        write!(s, "CONNECT a.com:443 HTTP/1.1\r\nProxy-Authorization: {}\r\n\r\n", c.proxy_authorization()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 403"), "{out}");
    }
}

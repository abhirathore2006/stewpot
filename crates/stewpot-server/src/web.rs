//! The web app (CLD-44) and its sign-in (CLD-46), on one address of its own.
//!
//! The files are part of the binary. Everything the app does goes through `/ws`, which runs
//! the same connection loop, scopes and limits as [`crate::WsServer`]; the only other requests
//! are the ones that handle the sign-in cookie, change settings, make a commit or push
//! it, which no method of the protocol does. Every request is checked for its Host, and the
//! WebSocket and every POST also for its Origin, because browsers send cookies along with
//! requests made by other sites. Someone who is not signed in gets the sign-in page and no more.

use std::sync::atomic::{AtomicU64, Ordering};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde_json::{json, Value};
use stewpot_auth::{AuthError, Device, TokenInfo, TokenIssuer, DEVICE_TTL};
use stewpot_core::interfaces::PushSender;
use stewpot_core::plugin_sources::{CatalogueToml, PluginFrom};
use stewpot_core::plugins::{Accepted, PluginError};
use stewpot_core::settings::{Change, Refused};
use stewpot_core::{ChecksSendParams, ClientCtx, CommitParams, Engine, PushParams};
use stewpot_protocol::{ErrorCode, NotificationType, PluginSettingKind, RpcError, Scope, SessionId};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;

use crate::conn::{AuthMode, ConnConfig};
use crate::push::{PushRequest, WebPush};
use crate::ws::{serve_accepted, socket_limits, ServeError};

const MAX_HEAD: usize = 16 * 1024;
/// A list of hosts is the longest thing that is sent.
const MAX_BODY: usize = 16 * 1024;
/// A commit names its files, and its message can be long, as can the text of a pull request.
const MAX_COMMIT: usize = 256 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_CONNECTIONS: usize = 128;

/// How long what a page signs counts.
const NONCE_TTL: u64 = 10 * 60;
/// Before that and its signature, where a page opens a WebSocket: it can send no header with it.
const PROOF: &str = "stewpot.page.";

const HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
/// The scripts of the app, in the order the page loads them. Only for who is signed in.
const SCRIPTS: &[(&str, &[u8])] = &[
    ("/logic.js", include_bytes!("../web/logic.js")),
    ("/base.js", include_bytes!("../web/base.js")),
    ("/link.js", include_bytes!("../web/link.js")),
    ("/code.js", include_bytes!("../web/code.js")),
    ("/attach.js", include_bytes!("../web/attach.js")),
    ("/tickets.js", include_bytes!("../web/tickets.js")),
    ("/log.js", include_bytes!("../web/log.js")),
    ("/dictation.js", include_bytes!("../web/dictation.js")),
    ("/recorder.js", include_bytes!("../web/recorder.js")),
    ("/composer.js", include_bytes!("../web/composer.js")),
    ("/trace.js", include_bytes!("../web/trace.js")),
    ("/panel.js", include_bytes!("../web/panel.js")),
    ("/session.js", include_bytes!("../web/session.js")),
    ("/usage.js", include_bytes!("../web/usage.js")),
    ("/pages.js", include_bytes!("../web/pages.js")),
    ("/board.js", include_bytes!("../web/board.js")),
    ("/plugin-panels.js", include_bytes!("../web/plugin-panels.js")),
    ("/page-frame.js", include_bytes!("../web/page-frame.js")),
    ("/attempts.js", include_bytes!("../web/attempts.js")),
    ("/agents.js", include_bytes!("../web/agents.js")),
    ("/measure.js", include_bytes!("../web/measure.js")),
    ("/schedules.js", include_bytes!("../web/schedules.js")),
    ("/themes.js", include_bytes!("../web/themes.js")),
    ("/settings.js", include_bytes!("../web/settings.js")),
    ("/notifications.js", include_bytes!("../web/notifications.js")),
    ("/app.js", include_bytes!("../web/app.js")),
];
/// What a page may ask the browser for: nothing. The app's own page may use the microphone, for
/// dictation, and the browser asks the person first.
const NOTHING: &str = "camera=(), microphone=(), geolocation=()";
const DICTATION: &str = "camera=(), microphone=(self), geolocation=()";

/// The rules for pages of plugins and MCP servers. The browser gives them an origin that belongs to nobody, so they reach
/// neither the app around them nor its cookie, and lets them load and send nothing. `frame-src` of the app keeps them from
/// going elsewhere.
const FRAMED: &str = "sandbox allow-scripts allow-forms; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
                      img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; form-action 'none'; \
                      base-uri 'none'; frame-ancestors 'self'; require-trusted-types-for 'script'; trusted-types default";

/// Settings of the web app's address.
#[derive(Clone, Default)]
pub struct WebConfig {
    /// The address people open, such as `https://pot.example.com`, when it is not the bound one.
    pub url: Option<String>,
    /// TLS. Needed for an address other machines can reach.
    pub tls: Option<Arc<ServerConfig>>,
    /// Accept plain connections on an address other machines could reach. Only right when they
    /// cannot: the port of a container that is published to this computer alone, or one that only
    /// a proxy with TLS reaches. Browsers are still only served under `url`.
    pub behind_proxy: bool,
    /// Limits per connection.
    pub conn: ConnConfig,
    /// Lets signed-in browsers get notifications while the app is closed.
    pub push: Option<Arc<WebPush>>,
}

/// A bound listener for the web app.
pub struct WebServer {
    listener: TcpListener,
    addr: SocketAddr,
    tls: Option<TlsAcceptor>,
    app: Arc<App>,
}

struct App {
    engine: Engine,
    issuer: Arc<TokenIssuer>,
    conn: ConnConfig,
    /// The first one is the address to show.
    origins: Vec<String>,
    cookie: String,
    secure: bool,
    push: Option<Arc<WebPush>>,
    /// Held while a new subscription is tried, so that a browser can have one request made at a time.
    subscribing: Mutex<()>,
    /// Marks what this process gave pages to sign. What another one gave, perhaps to somebody who had the port in
    /// between, does not count.
    nonces: ring::hmac::Key,
    asked: AtomicU64,
}

/// `scheme://host[:port]` in one spelling: lower case, without a default port or a final `/`.
/// `None` when `url` is anything but an http(s) origin.
pub fn web_origin(url: &str) -> Option<String> {
    let url = url.trim().to_ascii_lowercase();
    let (scheme, rest) = url.split_once("://")?;
    let default = match scheme {
        "http" => ":80",
        "https" => ":443",
        _ => return None,
    };
    let host = rest.strip_suffix('/').unwrap_or(rest);
    let host = host.strip_suffix(default).unwrap_or(host);
    let known = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']');
    (!host.is_empty() && !host.starts_with(':') && host.chars().all(known)).then(|| format!("{scheme}://{host}"))
}

fn is_loopback(origin: &str) -> bool {
    let host = origin.split_once("://").map_or("", |(_, h)| h);
    let host = match host.rsplit_once(':') {
        Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => host,
    };
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// Whether what was made up at that time may still be signed.
fn still_counts(at: &str, now: i64) -> bool {
    at.parse::<i64>().ok().and_then(|at| u64::try_from(now.checked_sub(at)?).ok()).is_some_and(|age| age <= NONCE_TTL)
}

impl WebServer {
    /// Bind. Refuses an address other machines can reach without TLS, and a plain `http` address
    /// for them, because the sign-in cookie would travel in the clear.
    pub async fn bind(engine: Engine, issuer: Arc<TokenIssuer>, addr: SocketAddr, cfg: WebConfig) -> Result<Self, ServeError> {
        if !addr.ip().is_loopback() && cfg.tls.is_none() && !cfg.behind_proxy {
            return Err(ServeError::NonLoopbackWithoutTls(addr));
        }
        let given = match &cfg.url {
            Some(u) => {
                let o = web_origin(u).ok_or_else(|| ServeError::WebUrl(format!("{u} is not an address like https://pot.example.com, without a path")))?;
                if o.starts_with("http://") && !is_loopback(&o) {
                    return Err(ServeError::WebUrl(format!("{u} must start with https://, or anyone on the way could take over your sign-in")));
                }
                Some(o)
            }
            None if !addr.ip().is_loopback() => {
                return Err(ServeError::WebUrl("an address other machines can reach also needs the web address people will open".into()));
            }
            None => None,
        };
        let listener = TcpListener::bind(addr).await?;
        let addr = listener.local_addr()?;
        let port = addr.port();
        let scheme = if cfg.tls.is_some() { "https" } else { "http" };
        let local = |h: &str| web_origin(&format!("{scheme}://{h}:{port}")).unwrap_or_default();
        let origins = match given {
            // One name only: somebody else could listen at `[::1]`, where browsers also look for `localhost`.
            Some(o) => vec![o],
            None if addr.is_ipv6() => vec![local("[::1]")],
            None => vec![local("127.0.0.1")],
        };
        let secure = origins[0].starts_with("https://");
        // Browsers share cookies between ports, so two services on one computer need two names.
        let cookie = if secure { "__Host-stewpot".to_string() } else { format!("stewpot-{port}") };
        let nonces = ring::hmac::Key::generate(ring::hmac::HMAC_SHA256, &ring::rand::SystemRandom::new()).map_err(|_| std::io::Error::other("no random numbers"))?;
        let app = App { engine, issuer, conn: cfg.conn, origins, cookie, secure, push: cfg.push, subscribing: Mutex::new(()), nonces, asked: AtomicU64::new(0) };
        Ok(WebServer { listener, addr, tls: cfg.tls.map(TlsAcceptor::from), app: Arc::new(app) })
    }

    /// The bound address.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// The address to open.
    pub fn url(&self) -> &str {
        &self.app.origins[0]
    }

    /// True when `url` is this app's own address. Published pages must never be served there.
    pub fn has_origin(&self, url: &str) -> bool {
        let end = url.find("://").and_then(|i| url[i + 3..].find('/').map(|j| i + 3 + j));
        web_origin(&url[..end.unwrap_or(url.len())]).is_some_and(|o| self.app.origins.contains(&o))
    }

    /// Serve forever.
    pub async fn run(self) {
        let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        loop {
            let Ok((stream, peer)) = self.listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                tracing::warn!(%peer, "connection limit reached; dropping connection");
                continue;
            };
            let (app, tls) = (self.app.clone(), self.tls.clone());
            tokio::spawn(async move {
                let _ = accept(app, stream, tls).await;
                drop(slot);
            });
        }
    }
}

async fn accept(app: Arc<App>, stream: TcpStream, tls: Option<TlsAcceptor>) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
    match tls {
        Some(t) => match tokio::time::timeout(READ_TIMEOUT, t.accept(stream)).await {
            Ok(Ok(s)) => handle(app, s).await,
            _ => Ok(()),
        },
        None => handle(app, stream).await,
    }
}

pub(crate) struct Request {
    pub method: String,
    pub path: String,
    headers: Vec<(String, String)>,
}

impl Request {
    /// Strict on purpose: what this reads and what the WebSocket library reads must agree.
    pub fn parse(head: &[u8]) -> Option<Request> {
        let text = std::str::from_utf8(head).ok()?.strip_suffix("\r\n\r\n")?;
        let mut lines = text.split("\r\n");
        let mut words = lines.next()?.split(' ');
        let (method, target, version) = (words.next()?, words.next()?, words.next()?);
        if version != "HTTP/1.1" || words.next().is_some() || !target.starts_with('/') {
            return None;
        }
        let mut headers: Vec<(String, String)> = vec![];
        for l in lines {
            let (name, value) = l.split_once(':')?;
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) || value.contains(['\r', '\n', '\0']) {
                return None;
            }
            let name = name.to_ascii_lowercase();
            let once = matches!(name.as_str(), "host" | "origin" | "cookie" | "content-length" | "content-type" | "x-stewpot-page" | "sec-websocket-protocol");
            if name == "transfer-encoding" || (once && headers.iter().any(|(n, _)| *n == name)) {
                return None;
            }
            headers.push((name, value.trim().to_string()));
        }
        let path = target.split('?').next()?.to_string();
        Some(Request { method: method.to_string(), path, headers })
    }

    /// How often a header came.
    pub fn count(&self, name: &str) -> usize {
        self.headers.iter().filter(|(n, _)| n == name).count()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

struct Reply {
    status: &'static str,
    media_type: &'static str,
    cookie: Option<String>,
    /// Where the browser goes instead.
    location: Option<String>,
    permissions: &'static str,
    /// The page in which pages of others are shown, and no other one, goes into a frame.
    framed: bool,
    body: Vec<u8>,
}

impl Reply {
    fn file(media_type: &'static str, body: &'static [u8]) -> Reply {
        Reply { status: "200 OK", media_type, cookie: None, location: None, permissions: NOTHING, framed: false, body: body.into() }
    }

    fn json(status: &'static str, body: Value) -> Reply {
        Reply { status, media_type: "application/json", cookie: None, location: None, permissions: NOTHING, framed: false, body: body.to_string().into() }
    }

    fn error(status: &'static str, message: &str) -> Reply {
        Reply::json(status, json!({ "error": message }))
    }

    fn failed(e: &AuthError) -> Reply {
        if e.is_credential_error() {
            return Reply::error("401 Unauthorized", &e.to_string());
        }
        tracing::error!(error = %e, "sign-in state unavailable");
        Reply::error("500 Internal Server Error", "the sign-in records cannot be read")
    }
}

fn client_of(info: TokenInfo) -> ClientCtx {
    ClientCtx {
        client_id: info.id,
        owner: info.owner,
        scopes: info.scopes,
        sessions: info.sessions,
        agent: info.agent,
        capabilities: Default::default(),
        outbound: tokio::sync::mpsc::unbounded_channel().0,
    }
}

fn refused(e: &RpcError) -> Reply {
    let status = match e.data.code {
        ErrorCode::Forbidden => "403 Forbidden",
        ErrorCode::NotFound => "404 Not Found",
        ErrorCode::InvalidParams => "400 Bad Request",
        _ => "409 Conflict",
    };
    Reply::error(status, &e.message)
}

/// What a person asks of plugins on the settings page.
#[derive(serde::Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
enum PluginAsk {
    /// Show the plugin in a folder of this computer, at the address of a repository, or as `NAME@CATALOGUE`.
    Look {
        path: String,
        #[serde(default)]
        at: Option<String>,
        #[serde(default)]
        folder: Option<String>,
    },
    /// Install that, if it still is what was shown.
    Install {
        path: String,
        #[serde(default)]
        at: Option<String>,
        #[serde(default)]
        folder: Option<String>,
        /// Which one was shown, as `look` and `update` give it.
        shown: String,
        /// Somebody else signed it than before, or nobody, and that was shown.
        #[serde(default)]
        new_publisher: bool,
        /// It may be older than the installed one, and that was shown.
        #[serde(default)]
        older: bool,
    },
    /// Look for a newer version of one that came from a repository.
    Update { name: String },
    Catalogues,
    /// The plugins that one lists.
    Catalogue { name: String },
    /// Add one, which has to be there, or without an address take one out.
    SetCatalogue { name: String, address: Option<String>, at: Option<String> },
    Turn { name: String, on: bool },
    Remove { name: String },
    /// Without a value, take back what was set.
    Set { name: String, setting: String, value: Option<Value> },
}

impl App {
    /// The origin this request was sent to, when it is one of ours.
    fn origin(&self, r: &Request) -> Option<&String> {
        let scheme = if self.secure { "https" } else { "http" };
        let asked = web_origin(&format!("{scheme}://{}", r.header("host")?))?;
        self.origins.iter().find(|o| **o == asked)
    }

    /// Whether somebody typed another name of this computer.
    fn elsewhere(&self, r: &Request) -> bool {
        let port = |o: &str| o.rsplit_once(':').map(|(_, p)| p.to_string());
        let asked = r.header("host").and_then(|h| web_origin(&format!("http://{h}")));
        asked.is_some_and(|a| is_loopback(&a) && is_loopback(&self.origins[0]) && !self.secure && port(&a) == port(&self.origins[0]))
    }

    /// True when the request comes from a page of this app. A missing Origin does not count:
    /// browsers always send it with a POST and a WebSocket.
    fn own_page(&self, r: &Request) -> bool {
        let from = r.header("origin").and_then(web_origin);
        from.is_some() && from.as_ref() == self.origin(r)
    }

    fn device(&self, r: &Request) -> Result<(TokenInfo, Device), AuthError> {
        let token = r
            .header("cookie")
            .unwrap_or_default()
            .split(';')
            .filter_map(|c| c.trim().split_once('='))
            .find(|(n, _)| *n == self.cookie)
            .map(|(_, v)| v)
            .ok_or(AuthError::Malformed)?;
        self.issuer.verify_device(token)
    }

    /// Something for the page of this device to sign. Nothing is kept of it.
    fn nonce(&self, device: &str) -> String {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        // Only so that two of one second differ. The mark at the end is what nobody else can make.
        let some = self.asked.fetch_add(1, Ordering::Relaxed);
        let tag = ring::hmac::sign(&self.nonces, format!("{now}.{some}.{device}").as_bytes());
        format!("{now}.{some}.{}", URL_SAFE_NO_PAD.encode(tag))
    }

    /// The device, when its page signed something with its key. The cookie alone is no sign-in: a browser sends it to
    /// every port of this host.
    fn signed_in(&self, r: &Request) -> Result<(TokenInfo, Device), AuthError> {
        let (info, device) = self.device(r)?;
        let Some(key) = &device.key else { return Ok((info, device)) };
        let offered = r.header("sec-websocket-protocol").into_iter().flat_map(|p| p.split(',')).find_map(|p| p.trim().strip_prefix(PROOF));
        let good = r.header("x-stewpot-page").or(offered).and_then(|p| p.split_once('~')).is_some_and(|(nonce, signature)| {
            let mut parts = nonce.split('.');
            let (Some(at), Some(some), Some(tag), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return false };
            let (Ok(tag), Ok(signature), Ok(key)) = (URL_SAFE_NO_PAD.decode(tag), URL_SAFE_NO_PAD.decode(signature), URL_SAFE_NO_PAD.decode(key)) else { return false };
            let said = format!("stewpot page\n{}\n{nonce}", self.origin(r).map_or("", |o| o));
            still_counts(at, time::OffsetDateTime::now_utc().unix_timestamp())
                && ring::hmac::verify(&self.nonces, format!("{at}.{some}.{}", device.id).as_bytes(), &tag).is_ok()
                && ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, key).verify(said.as_bytes(), &signature).is_ok()
        });
        if good { Ok((info, device)) } else { Err(AuthError::Malformed) }
    }

    fn set_cookie(&self, value: &str, max_age: u64) -> String {
        let secure = if self.secure { "; Secure" } else { "" };
        format!("{}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}", self.cookie)
    }

    fn reply(&self, r: &Request, body: &[u8]) -> Reply {
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/") => match self.device(r) {
                Ok(_) => Reply { permissions: DICTATION, ..Reply::file(HTML, include_bytes!("../web/app.html")) },
                Err(e) if e.is_credential_error() => Reply::file(HTML, include_bytes!("../web/signin.html")),
                Err(e) => Reply::failed(&e),
            },
            // Before the sign-in too, so that nobody is dazzled by a page in other colours.
            ("GET", "/theme.css") => Reply::file(CSS, include_bytes!("../web/theme.css")),
            ("GET", "/theme.js") => Reply::file(JS, include_bytes!("../web/theme.js")),
            ("GET", "/style.css") => Reply::file(CSS, include_bytes!("../web/style.css")),
            ("GET", "/app.css") => Reply::file(CSS, include_bytes!("../web/app.css")),
            ("GET", "/code.css") => Reply::file(CSS, include_bytes!("../web/code.css")),
            ("GET", "/key.js") => Reply::file(JS, include_bytes!("../web/key.js")),
            ("GET", "/signin.js") => Reply::file(JS, include_bytes!("../web/signin.js")),
            // Anybody gets it, as it is empty: a frame with an origin of its own has no cookie to show.
            ("GET", "/frame") => Reply { framed: true, ..Reply::file(HTML, include_bytes!("../web/frame.html")) },
            ("GET", "/mark.svg") => Reply::file("image/svg+xml", include_bytes!("../web/mark.svg")),
            // Without anything of the user's: browsers ask for the manifest without the cookie.
            ("GET", "/manifest.webmanifest") => Reply::file("application/manifest+json", include_bytes!("../web/manifest.webmanifest")),
            ("GET", "/worker.js") => Reply::file(JS, include_bytes!("../web/worker.js")),
            ("GET", "/icon-180.png") => Reply::file("image/png", include_bytes!("../web/icon-180.png")),
            ("GET", "/icon-192.png") => Reply::file("image/png", include_bytes!("../web/icon-192.png")),
            ("GET", "/icon-512.png") => Reply::file("image/png", include_bytes!("../web/icon-512.png")),
            ("GET", p) if SCRIPTS.iter().any(|(name, _)| *name == p) => match (self.device(r), SCRIPTS.iter().find(|(name, _)| *name == p)) {
                (Ok(_), Some((_, body))) => Reply::file(JS, body),
                (Err(e), _) => Reply::failed(&e),
                (_, None) => Reply::error("404 Not Found", "not found"),
            },
            ("GET", "/auth/nonce") => match self.device(r) {
                Ok((_, me)) => Reply::json("200 OK", json!({ "nonce": self.nonce(&me.id) })),
                Err(e) => Reply::failed(&e),
            },
            ("GET", "/auth/devices") => match self.signed_in(r).and_then(|(_, me)| Ok((me, self.issuer.devices()?))) {
                Ok((me, devices)) => Reply::json("200 OK", json!({ "this": me.id, "devices": devices })),
                Err(e) => Reply::failed(&e),
            },
            ("GET", "/auth/push") => match (self.signed_in(r), &self.push) {
                (Err(e), _) => Reply::failed(&e),
                (_, None) => Reply::error("404 Not Found", "this service does not reach closed browsers"),
                (Ok((_, me)), Some(push)) => match push.public_key() {
                    Ok(key) => {
                        let chosen = push.choice(&me.owner, &me.id);
                        let on = chosen.is_some();
                        let (kinds, names) = chosen.unwrap_or_else(|| (NotificationType::usual(), false));
                        Reply::json("200 OK", json!({ "on": on, "key": key, "kinds": kinds, "names": names }))
                    }
                    Err(e) => Reply::failed(&e),
                },
            },
            // For the desktop app. Whoever passes the question on to the real service gets the answer
            // for that one's address, which is of no use for their own.
            ("GET", p) if !self.secure && p.strip_prefix("/auth/proof/").is_some_and(|n| (16..=64).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric())) => {
                let origin = self.origin(r).map_or("", |o| o);
                Reply::json("200 OK", json!({ "proof": self.issuer.proof_of(origin, &p["/auth/proof/".len()..]) }))
            }
            ("POST", "/auth/sign-in" | "/auth/sign-out" | "/auth/revoke" | "/auth/push" | "/auth/push/off" | "/auth/settings" | "/auth/settings/allow" | "/auth/plugins" | "/session/commit" | "/session/commit/preview" | "/session/push" | "/session/push/preview" | "/session/checks" | "/session/checks/send" | "/session/trace") => {
                if !self.own_page(r) {
                    return Reply::error("403 Forbidden", "forbidden");
                }
                if r.header("content-type") != Some("application/json") {
                    return Reply::error("415 Unsupported Media Type", "send JSON");
                }
                let Ok(body) = serde_json::from_slice::<Value>(body) else {
                    return Reply::error("400 Bad Request", "send JSON");
                };
                self.post(r, &body)
            }
            ("GET" | "POST", _) => Reply::error("404 Not Found", "not found"),
            _ => Reply::error("405 Method Not Allowed", "use GET or POST"),
        }
    }

    fn post(&self, r: &Request, body: &Value) -> Reply {
        let text = |k: &str| body[k].as_str().unwrap_or_default();
        if r.path == "/auth/sign-in" {
            return match self.issuer.sign_in(text("code"), text("device"), body.get("key").map(|k| k.as_str().unwrap_or_default())) {
                Ok((token, d)) => {
                    tracing::info!(device = %d.id, "browser signed in");
                    let cookie = Some(self.set_cookie(&token, DEVICE_TTL.as_secs()));
                    Reply { cookie, ..Reply::json("200 OK", json!({ "device": d.id })) }
                }
                Err(e) => Reply::failed(&e),
            };
        }
        // A browser that lost its key can still leave.
        let (info, me) = match if r.path == "/auth/sign-out" { self.device(r) } else { self.signed_in(r) } {
            Ok(d) => d,
            Err(e) => return Reply::failed(&e),
        };
        if r.path.starts_with("/session/commit") {
            return self.commit(info, r.path == "/session/commit", body);
        }
        if r.path.starts_with("/session/push") || r.path.starts_with("/session/checks") {
            return self.share(info, &r.path, body);
        }
        if r.path == "/session/trace" {
            return self.trace(info, text("session_id"));
        }
        if r.path.starts_with("/auth/push") {
            return self.push(&me, r.path == "/auth/push", body);
        }
        match r.path.as_str() {
            "/auth/settings/allow" => {
                return match self.issuer.allow_settings(&me, text("code")) {
                    Ok(until) => {
                        tracing::warn!(device = %me.id, "this browser may change settings for some minutes");
                        Reply::json("200 OK", json!({ "until": until }))
                    }
                    // Not 401: the browser is still signed in.
                    Err(e) if e.is_credential_error() => Reply::error("403 Forbidden", "this code has expired, was already used, or is none for settings"),
                    Err(e) => Reply::failed(&e),
                };
            }
            "/auth/settings" => return self.settings(me, body),
            "/auth/plugins" => return self.plugins(me, body),
            _ => {}
        }
        let me = me.id;
        let id = if r.path == "/auth/sign-out" { me.as_str() } else { text("id") };
        match self.issuer.revoke_device(id) {
            Ok(true) => {
                tracing::info!(device = %id, "browser signed out");
                let cookie = (id == me).then(|| self.set_cookie("", 0));
                Reply { cookie, ..Reply::json("200 OK", json!({})) }
            }
            Ok(false) => Reply::error("404 Not Found", "that device is not signed in"),
            Err(e) => Reply::failed(&e),
        }
    }

    /// The traces of a session, for the person to keep. Only read, and without content.
    fn trace(&self, info: TokenInfo, session: &str) -> Reply {
        match self.engine.events_with_subagents(&client_of(info), &SessionId(session.into())) {
            Ok(events) => Reply::json("200 OK", crate::otlp::trace(&events)),
            Err(e) => refused(&e),
        }
    }

    /// Show or make a commit (REV-6). Only here, so that it takes a browser that a person signed in, on
    /// a page of this app. Such a browser may allow any command already, so it needs no further code.
    fn commit(&self, info: TokenInfo, make: bool, body: &Value) -> Reply {
        let Ok(p) = serde_json::from_value::<CommitParams>(body.clone()) else { return Reply::error("400 Bad Request", "name a session and its files") };
        let client = client_of(info);
        let done = match make {
            true => self.engine.commit(&client, &p).map(|d| json!(d)),
            false => self.engine.commit_preview(&client, &p).map(|d| json!(d)),
        };
        match done {
            Ok(d) => Reply::json("200 OK", d),
            Err(e) => refused(&e),
        }
    }

    /// Push and open a pull request, or see its checks (REV-11, REV-14). Only here, as with a commit.
    fn share(&self, info: TokenInfo, path: &str, body: &Value) -> Reply {
        let client = client_of(info);
        let bad = || Reply::error("400 Bad Request", "name a session, and what to do with it");
        let done = match path {
            "/session/push" | "/session/push/preview" => {
                let Ok(p) = serde_json::from_value::<PushParams>(body.clone()) else { return bad() };
                if path == "/session/push" { self.engine.push(&client, &p).map(|d| json!(d)) } else { self.engine.push_preview(&client, &p).map(|d| json!(d)) }
            }
            "/session/checks/send" => {
                let Ok(p) = serde_json::from_value::<ChecksSendParams>(body.clone()) else { return bad() };
                tokio::runtime::Handle::current().block_on(self.engine.send_checks(&client, p)).map(|d| json!(d))
            }
            _ => {
                let Some(id) = body["session_id"].as_str() else { return bad() };
                self.engine.pull_checks(&client, &SessionId(id.into())).map(|d| json!(d))
            }
        };
        match done {
            Ok(d) => Reply::json("200 OK", d),
            Err(e) => refused(&e),
        }
    }

    /// Look at, install, set or remove a plugin (PLG-20), after a code from this computer, as with a setting.
    /// What is installed is exactly what was shown. Secrets are typed at the computer, like all keys.
    fn plugins(&self, me: Device, body: &Value) -> Reply {
        if !self.issuer.may_change_settings(&me) {
            return Reply::json("403 Forbidden", json!({ "error": "this browser needs a code from the computer that runs Stewpot first", "code_needed": true }));
        }
        let Ok(ask) = serde_json::from_value::<PluginAsk>(body.clone()) else { return Reply::error("400 Bad Request", "say what to do with which plugin") };
        let (e, by) = (&self.engine, Some(me.id.as_str()));
        let from = |path: &str, at: &Option<String>, folder: &Option<String>| {
            // An empty field is one that nobody filled in.
            let given = |t: &'_ Option<String>| t.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(String::from);
            match PluginFrom::parse(path.trim(), given(at).as_deref(), given(folder).as_deref())? {
                PluginFrom::Folder(p) => match p.strip_prefix("~").map_or(p.clone(), |rest| e.config().home.join(rest)) {
                    p if p.is_absolute() => Ok(PluginFrom::Folder(p)),
                    _ => Err(PluginError("give the whole path of the folder, from / or ~/, the address of a repository, or NAME@CATALOGUE".into())),
                },
                other => Ok(other),
            }
        };
        let done = match &ask {
            PluginAsk::Look { path, at, folder } => from(path, at, folder).and_then(|f| e.plugin_compare_from(&f)).map(|c| json!(c)),
            PluginAsk::Install { path, at, folder, shown, new_publisher, older } => from(path, at, folder).and_then(|f| e.plugin_install_from(by, &f, shown, Accepted { new_publisher: *new_publisher, older: *older })).map(|r| json!({ "name": r.name })),
            PluginAsk::Update { name } => e.plugin_updates(Some(name)).map(|all| json!(all.first())),
            PluginAsk::Catalogues => e.plugin_catalogues().map(|all| json!({ "catalogues": all })),
            PluginAsk::Catalogue { name } => e.plugin_catalogue(name).map(|all| json!({ "plugins": all })),
            PluginAsk::SetCatalogue { name, address, at } => {
                let to = address.as_ref().map(|a| CatalogueToml { repository: a.trim().into(), at: at.as_deref().map(str::trim).filter(|a| !a.is_empty()).map(String::from) });
                e.plugin_catalogue_change(name, to.as_ref()).map(|n| json!({ "plugins": n }))
            }
            PluginAsk::Turn { name, on } => e.plugin_set_enabled_by(by, name, *on).map(|_| json!({})),
            PluginAsk::Remove { name } => e.plugin_uninstall_by(by, name).map(|()| json!({})),
            PluginAsk::Set { name, setting, value } => {
                let secret = || e.plugin_infos().is_ok_and(|all| all.iter().filter(|p| p.name == *name).flat_map(|p| &p.settings).any(|s| s.name == *setting && s.kind == PluginSettingKind::Secret));
                if value.is_some() && secret() {
                    return Reply::error("400 Bad Request", &format!("a secret is given on the computer: stewpot plugin set {name} {setting}"));
                }
                e.plugin_configure(by, name, setting, value.clone()).map(|p| json!(p))
            }
        };
        match done {
            Ok(v) => Reply::json("200 OK", v),
            Err(e) => Reply::error("400 Bad Request", &e.to_string()),
        }
    }

    /// Change one setting. The browser's own token never may: a person typed a code from this computer
    /// some minutes ago, and for that the right to administer is there for this one call.
    fn settings(&self, me: Device, body: &Value) -> Reply {
        if !self.issuer.may_change_settings(&me) {
            return Reply::json("403 Forbidden", json!({ "error": "this browser needs a code from the computer that runs Stewpot first", "code_needed": true }));
        }
        let Ok(change) = serde_json::from_value::<Change>(body.clone()) else { return Reply::error("400 Bad Request", "name a setting, its value and the version that was shown") };
        let client = ClientCtx {
            client_id: me.id,
            owner: me.owner,
            scopes: vec![Scope::Administer],
            sessions: None,
            agent: None,
            capabilities: Default::default(),
            outbound: tokio::sync::mpsc::unbounded_channel().0,
        };
        match self.engine.change_setting(&client, &change) {
            Ok(()) => Reply::json("200 OK", json!({})),
            Err(Refused::Confirm(lost)) => Reply::json("409 Conflict", json!({ "error": "this needs a clear yes", "confirm": lost })),
            Err(e) => {
                let status = match &e {
                    Refused::Forbidden(_) => "403 Forbidden",
                    Refused::Changed => "409 Conflict",
                    Refused::File(e) if e.kind() != std::io::ErrorKind::InvalidData && e.kind() != std::io::ErrorKind::Unsupported => "500 Internal Server Error",
                    _ => "400 Bad Request",
                };
                Reply::error(status, &e.to_string())
            }
        }
    }

    /// Turn Web Push on or off for the device that asks, and for no other.
    fn push(&self, me: &Device, on: bool, body: &Value) -> Reply {
        let Some(push) = &self.push else { return Reply::error("404 Not Found", "this service does not reach closed browsers") };
        if !on {
            return match push.remove(&me.owner, &me.id) {
                Ok(_) => Reply::json("200 OK", json!({})),
                Err(e) => Reply::error("500 Internal Server Error", &e),
            };
        }
        let text = |k: &str| body[k].as_str().unwrap_or_default().to_string();
        let Ok(kinds) = serde_json::from_value(body["kinds"].clone()) else { return Reply::error("400 Bad Request", "unknown kind of notification") };
        let asked = PushRequest { endpoint: text("endpoint"), p256dh: text("p256dh"), auth: text("auth"), kinds, names: body["names"] == true };
        let Ok(_one) = self.subscribing.try_lock() else { return Reply::error("429 Too Many Requests", "another device is being set up; try again in a moment") };
        // This runs on a thread for work that blocks.
        match tokio::runtime::Handle::current().block_on(push.subscribe(&me.owner, &me.id, asked)) {
            Ok(()) => {
                tracing::info!(device = %me.id, "browser gets notifications by Web Push");
                Reply::json("200 OK", json!({}))
            }
            Err(e) => Reply::error("400 Bad Request", &e),
        }
    }

    /// No inline script or style, nothing from elsewhere, no framing, and no way to turn text
    /// into HTML in browsers that know trusted types. The one policy they may make names the worker.
    fn policy(&self) -> String {
        // Policies cannot name IPv6 addresses; current browsers count the socket as 'self' anyway.
        let named = self.origins.iter().filter(|o| !o.contains('['));
        let sockets: Vec<String> = named.map(|o| o.replacen("http", "ws", 1)).collect();
        format!(
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' blob:; connect-src 'self' {}; \
             manifest-src 'self'; worker-src 'self'; frame-src 'self'; \
             base-uri 'none'; form-action 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'; trusted-types stewpot-worker",
            sockets.join(" ")
        )
    }
}

async fn handle<S>(app: Arc<App>, mut stream: S) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let Ok(Ok(Some((head, mut rest)))) = tokio::time::timeout(READ_TIMEOUT, read_head(&mut stream)).await else { return Ok(()) };
    let Some(r) = Request::parse(&head) else {
        return send(&app, &mut stream, Reply::error("400 Bad Request", "bad request")).await;
    };
    // First of all, so that a name pointed at this address by someone else gets nothing.
    if app.origin(&r).is_none() {
        if r.method == "GET" && r.path == "/" && app.elsewhere(&r) {
            let to = Reply { location: Some(format!("{}/", app.origins[0])), ..Reply::error("307 Temporary Redirect", "this is not the address of this service") };
            return send(&app, &mut stream, to).await;
        }
        return send(&app, &mut stream, Reply::error("403 Forbidden", "this is not the address of this service")).await;
    }
    if r.path == "/ws" {
        if !app.own_page(&r) {
            return send(&app, &mut stream, Reply::error("403 Forbidden", "forbidden")).await;
        }
        let checker = app.clone();
        let (r, device) = tokio::task::spawn_blocking(move || {
            let d = checker.signed_in(&r);
            (r, d)
        })
        .await
        .map_err(std::io::Error::other)?;
        let info = match device {
            Ok((info, _)) => info,
            Err(e) => return send(&app, &mut stream, Reply::failed(&e)).await,
        };
        if r.method != "GET" || r.header("upgrade").is_none_or(|u| !u.eq_ignore_ascii_case("websocket")) {
            return send(&app, &mut stream, Reply::error("426 Upgrade Required", "open a WebSocket")).await;
        }
        // The library reads the request again.
        open_socket(app, [head, rest].concat(), stream, info).await;
        return Ok(());
    }
    let length = r.header("content-length").map_or(Some(0), |l| l.parse::<usize>().ok());
    let most = if r.path.starts_with("/session/commit") || r.path.starts_with("/session/push") { MAX_COMMIT } else { MAX_BODY };
    let Some(length) = length.filter(|l| *l <= most) else {
        return send(&app, &mut stream, Reply::error("413 Content Too Large", "too large")).await;
    };
    let body = async {
        while rest.len() < length {
            let mut chunk = [0; 1024];
            match stream.read(&mut chunk).await? {
                0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                n => rest.extend_from_slice(&chunk[..n]),
            }
        }
        rest.truncate(length);
        Ok::<_, std::io::Error>(rest)
    };
    let Ok(body) = tokio::time::timeout(READ_TIMEOUT, body).await else { return Ok(()) };
    let body = body?;
    let worker = app.clone();
    let reply = tokio::task::spawn_blocking(move || worker.reply(&r, &body)).await.map_err(std::io::Error::other)?;
    send(&app, &mut stream, reply).await
}

async fn open_socket<S>(app: Arc<App>, seen: Vec<u8>, stream: S, info: TokenInfo)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (read, write) = tokio::io::split(stream);
    let whole = tokio::io::join(std::io::Cursor::new(seen).chain(read), write);
    use tokio_tungstenite::tungstenite::handshake::server::{Request as Asked, Response as Answer};
    // A browser that offers names wants one of them back. The one with the signature is not repeated.
    #[allow(clippy::result_large_err)]
    let choose = |r: &Asked, mut a: Answer| {
        if r.headers().get_all("sec-websocket-protocol").iter().any(|v| v.to_str().is_ok_and(|v| v.split(',').any(|p| p.trim() == "stewpot.v1"))) {
            a.headers_mut().insert("sec-websocket-protocol", tokio_tungstenite::tungstenite::http::HeaderValue::from_static("stewpot.v1"));
        }
        Ok(a)
    };
    let accepted = tokio_tungstenite::accept_hdr_async_with_config(whole, choose, Some(socket_limits(&app.conn)));
    if let Ok(Ok(ws)) = tokio::time::timeout(READ_TIMEOUT, accepted).await {
        let auth = AuthMode::Token { issuer: app.issuer.clone(), preauth: Some(info) };
        serve_accepted(app.engine.clone(), ws, auth, app.conn.clone()).await;
    }
}

/// The request head, and what arrived after it.
pub(crate) async fn read_head<S: AsyncRead + Unpin>(stream: &mut S) -> std::io::Result<Option<(Vec<u8>, Vec<u8>)>> {
    let mut buf = Vec::new();
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(end + 4);
            return Ok(Some((buf, rest)));
        }
        let mut chunk = [0; 2048];
        let n = stream.read(&mut chunk).await?;
        if n == 0 || buf.len() + n > MAX_HEAD {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

async fn send<S: AsyncWrite + Unpin>(app: &App, stream: &mut S, r: Reply) -> std::io::Result<()> {
    let cookie = r.cookie.map(|c| format!("set-cookie: {c}\r\n")).or(r.location.map(|l| format!("location: {l}\r\n"))).unwrap_or_default();
    let head = format!(
        "HTTP/1.1 {}\r\ncontent-type: {}\r\ncontent-length: {}\r\n{cookie}content-security-policy: {}\r\n\
         x-content-type-options: nosniff\r\nx-frame-options: {}\r\nreferrer-policy: no-referrer\r\nx-robots-tag: noindex\r\n\
         cross-origin-opener-policy: same-origin\r\ncross-origin-resource-policy: same-origin\r\n\
         permissions-policy: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n",
        r.status,
        r.media_type,
        r.body.len(),
        if r.framed { FRAMED.into() } else { app.policy() },
        if r.framed { "SAMEORIGIN" } else { "DENY" },
        r.permissions,
    );
    let write = async {
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(&r.body).await?;
        stream.shutdown().await
    };
    tokio::time::timeout(WRITE_TIMEOUT, write).await.unwrap_or(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_have_one_spelling() {
        assert_eq!(web_origin("HTTPS://Pot.example.com:443/").as_deref(), Some("https://pot.example.com"));
        assert_eq!(web_origin("http://[::1]:80").as_deref(), Some("http://[::1]"));
        assert_eq!(web_origin("http://127.0.0.1:7400").as_deref(), Some("http://127.0.0.1:7400"));
        for bad in ["", "null", "pot.example.com", "ftp://x", "https://", "https://a/b", "https://a@b", "https://a?b", "http://:80", "https://a b"] {
            assert_eq!(web_origin(bad), None, "{bad}");
        }
        assert!(is_loopback("http://localhost:1") && is_loopback("http://[::1]") && is_loopback("http://127.0.0.1"));
        assert!(!is_loopback("http://localhost.evil.com:1") && !is_loopback("http://127.0.0.1.evil.com"));
    }

    #[test]
    fn what_a_page_signs_counts_for_ten_minutes() {
        assert!(still_counts("1000", 1000) && still_counts("1000", 1600));
        assert!(!still_counts("1000", 1601) && !still_counts("1000", 999) && !still_counts("x", 1000) && !still_counts("-9223372036854775808", 1000));
    }

    #[test]
    fn unclear_requests_are_refused() {
        let ok = "GET /a?b HTTP/1.1\r\nHost: x\r\nCookie: a=b\r\n\r\n";
        assert_eq!(Request::parse(ok.as_bytes()).unwrap().path, "/a");
        for bad in [
            "GET / HTTP/1.0\r\nHost: x\r\n\r\n",
            "GET http://evil/ HTTP/1.1\r\nHost: x\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: x\r\nhost: y\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: x\r\nOrigin: a\r\nOrigin: b\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: x\r\nHost : y\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: x\nOrigin: y\r\n\r\n",
            "POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n",
        ] {
            assert!(Request::parse(bad.as_bytes()).is_none(), "{bad}");
        }
    }
}

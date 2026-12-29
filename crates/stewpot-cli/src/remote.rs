//! A Stewpot on another computer (CLD-45), over the same WebSocket the web app uses.
//!
//! The link repairs itself (CLD-8, CLD-19). Events go on after the last one seen, so none is lost
//! or shown twice. A call whose answer was lost is sent again only when that cannot do anything
//! twice: it changes nothing, sets something to a value, or carries an idempotency key.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use stewpot_auth::RemoteLogin;
use stewpot_protocol::{method_info, ErrorCode, Notification, RpcError, Scope};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tokio_rustls::rustls::{self, pki_types};
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::http::{HeaderValue, Request};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::WebSocketStream;

const DIAL: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_secs(10);
/// Without a sign of life for this long, the link is dead even if nothing said so.
const SILENCE: Duration = Duration::from_secs(30);
const SLOWEST_RETRY: Duration = Duration::from_secs(10);
/// How long after a new connection a request may still be on its way back into a restarted service.
const REOPENING: Duration = Duration::from_secs(15);
/// The whole log of a session comes in one message.
const MAX_MESSAGE: usize = 256 << 20;

/// Method of the notifications the link itself sends: `state` is `lost`, `back`, `error` or `closed`.
pub const LINK: &str = "link";

/// Part of the message that a sign-in is not valid any more.
pub const SIGNED_OUT: &str = "this computer is not signed in to";

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
type Socket = WebSocketStream<Box<dyn Stream>>;

/// Where a remote is, taken apart.
struct Address {
    tls: bool,
    host: String,
    port: u16,
    /// Host and port as the URL has them.
    authority: String,
}

impl Address {
    fn parse(url: &str) -> Result<Address> {
        let bad = || anyhow!("{url} is not an address like https://pot.example.com or wss://pot.example.com:7341");
        // The same strict reading the web app uses for its own address.
        let origin = stewpot_server::web_origin(&url.replacen("ws", "http", usize::from(url.starts_with("ws")))).ok_or_else(bad)?;
        let (scheme, authority) = origin.split_once("://").ok_or_else(bad)?;
        let tls = scheme == "https";
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) if !p.contains(']') => (h, p.parse().map_err(|_| bad())?),
            _ => (authority, if tls { 443 } else { 80 }),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']').to_string();
        if !tls && !matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") {
            bail!("{url} is not encrypted, so others on the way could take over your sign-in. Use https:// or wss://, or forward the port with ssh and use 127.0.0.1");
        }
        Ok(Address { tls, host, port, authority: authority.into() })
    }

    async fn dial(&self, ca: Option<&str>) -> Result<Box<dyn Stream>> {
        let away = || format!("cannot reach {}", self.authority);
        let network = stewpot_core::reach::network();
        network.name(&self.host)?;
        let found: Vec<_> = tokio::net::lookup_host((self.host.as_str(), self.port)).await.with_context(away)?.collect();
        // The connection goes to these addresses and no others.
        for a in &found {
            network.address(&self.host, a.ip())?;
        }
        let tcp = TcpStream::connect(&found[..]).await.with_context(away)?;
        let _ = tcp.set_nodelay(true);
        if !self.tls {
            // `localhost` can be made to point elsewhere.
            if !tcp.peer_addr()?.ip().is_loopback() {
                bail!("{} is on another computer, and the connection is not encrypted", self.authority);
            }
            return Ok(Box::new(tcp));
        }
        let name = pki_types::ServerName::try_from(self.host.clone()).context("the address has no usable host name")?;
        let s = tokio_rustls::TlsConnector::from(tls(ca)?).connect(name, tcp).await;
        Ok(Box::new(s.with_context(|| format!("cannot make a safe connection to {}", self.authority))?))
    }
}

/// Certificates are always checked: against the public authorities, or only against `ca`.
#[allow(deprecated)] // As in the server: ring has no post-quantum key exchange, and builds everywhere.
fn tls(ca: Option<&str>) -> Result<Arc<rustls::ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    match ca {
        None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
        Some(pem) => {
            use pki_types::pem::PemObject;
            for c in pki_types::CertificateDer::pem_slice_iter(pem.as_bytes()) {
                roots.add(c.map_err(|e| anyhow!("the certificate file: {e}"))?)?;
            }
            if roots.is_empty() {
                bail!("the certificate file holds no certificate");
            }
        }
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let c = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions()?;
    Ok(Arc::new(c.with_root_certificates(roots).with_no_client_auth()))
}

/// `POST` to the web app. Returns the status and the first cookie set.
async fn post(url: &str, ca: Option<&str>, path: &str, cookie: Option<&str>, body: &Value) -> Result<(u16, Option<String>)> {
    let a = Address::parse(url)?;
    let work = async {
        let mut s = a.dial(ca).await?;
        let body = body.to_string();
        let cookie = cookie.map(|c| format!("Cookie: {c}\r\n")).unwrap_or_default();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\nOrigin: {url}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{cookie}Connection: close\r\n\r\n",
            a.authority,
            body.len()
        );
        s.write_all((head + &body).as_bytes()).await?;
        s.flush().await?;
        let mut got = vec![];
        let mut chunk = [0; 2048];
        // The head says it all.
        while !got.windows(4).any(|w| w == b"\r\n\r\n") && got.len() < 64 * 1024 {
            match s.read(&mut chunk).await? {
                0 => break,
                n => got.extend_from_slice(&chunk[..n]),
            }
        }
        let text = String::from_utf8_lossy(&got).into_owned();
        let status = text.split(' ').nth(1).and_then(|s| s.parse().ok()).with_context(|| format!("{} does not answer like a web server", a.authority))?;
        let head = text.split("\r\n\r\n").next().unwrap_or_default();
        let cookie = head.lines().filter_map(|l| l.split_once(':')).find(|(n, _)| n.eq_ignore_ascii_case("set-cookie"));
        Ok((status, cookie.map(|(_, v)| v.split(';').next().unwrap_or_default().trim().to_string())))
    };
    tokio::time::timeout(DIAL * 2, work).await.map_err(|_| anyhow!("{} does not answer", a.authority))?
}

/// Sign this computer in with a one-time code from `stewpot web login`.
pub async fn sign_in(url: &str, ca: Option<String>, code: &str, device: &str) -> Result<RemoteLogin> {
    let (status, cookie) = post(url, ca.as_deref(), "/auth/sign-in", None, &json!({"code": code, "device": device})).await?;
    match (status, cookie.as_deref().and_then(|c| c.split_once('='))) {
        (200, Some((name, value))) => Ok(RemoteLogin { url: url.into(), cookie: Some(name.into()), credential: value.into(), folder: None, ca }),
        (401, _) => bail!("this code has expired or was already used. Make a new one there with `stewpot web login`"),
        (403, _) => bail!("the service there does not go by this address. Use the one it was started with (--web-url)"),
        (300..=399, _) => bail!("{url} sends visitors to another address. Use that one"),
        _ => bail!("{url} does not look like Stewpot's web app (it answered {status}). For `--ws`, use a wss:// address and a token"),
    }
}

/// Sign this computer out there. False when the service did not confirm it.
pub async fn sign_out(l: &RemoteLogin) -> bool {
    let Some(name) = &l.cookie else { return false };
    let cookie = format!("{name}={}", l.credential);
    // 401: it was signed out already.
    matches!(post(&l.url, l.ca.as_deref(), "/auth/sign-out", Some(&cookie), &json!({})).await, Ok((200 | 401, _)))
}

/// Why a connection could not be made.
enum Fail {
    /// Trying again may help.
    Now(String),
    /// It will not.
    Ever(String),
}

struct Sub {
    /// The last stored event passed on.
    last: u64,
    id: Option<String>,
    /// Earlier subscriptions to the same session on this connection.
    old: HashSet<String>,
}

type Answer = oneshot::Sender<Result<Value, RpcError>>;

enum Phase {
    Up { tx: mpsc::UnboundedSender<String>, since: Instant, first: bool },
    Down,
    Dead(String),
}

struct State {
    phase: Phase,
    next_id: u64,
    /// Open calls; with the session, for a subscription.
    waiting: HashMap<u64, (Option<String>, Answer)>,
    subs: HashMap<String, Sub>,
    /// Turns that are in the log for sure.
    begun: VecDeque<String>,
    /// Methods for which the service there takes an idempotency key.
    keyed: HashSet<String>,
}

struct Inner {
    name: String,
    login: RemoteLogin,
    /// How long a call waits for a lost link, and how long the link is looked for. `None`: always.
    patience: Option<Duration>,
    give_up: Option<Duration>,
    out: mpsc::UnboundedSender<Notification>,
    state: Mutex<State>,
    /// Changes whenever `phase` or `begun` does.
    changed: watch::Sender<()>,
}

/// A connection that looks after itself.
#[derive(Clone)]
pub struct Remote(Arc<Inner>);

/// Calls that may be sent twice: they change nothing, or a second one finds the work done.
fn repeatable(method: &str) -> bool {
    method_info(method).is_some_and(|m| m.scope == Some(Scope::ReadEvents))
        || matches!(
            method,
            "session/resume" | "session/close" | "session/set_model" | "session/set_reviewer" | "session/set_limits" | "turn/interrupt" | "approval/respond" | "question/respond" | "mode/set"
                | "schedule/update" | "agent/set_lead" | "agent/set_limits" | "agent/update" | "agent/pause" | "agent/resume" | "agent/stop" | "agent/pause_all" | "artifact/unpublish" | "review/uncomment" | "inbox/seen" | "dictation/get"
        )
}

fn unknown_outcome() -> RpcError {
    RpcError::new(ErrorCode::Unavailable, "the connection dropped before the answer came, so this may or may not have happened. Check before you repeat it")
}

impl Remote {
    /// Connect. Notifications, also those of the link itself, go to `out`.
    pub async fn open(name: &str, login: RemoteLogin, patience: Option<Duration>, give_up: Option<Duration>, out: mpsc::UnboundedSender<Notification>) -> Result<Remote> {
        let state = State { phase: Phase::Down, next_id: 1, waiting: HashMap::new(), subs: HashMap::new(), begun: VecDeque::new(), keyed: HashSet::new() };
        let inner = Arc::new(Inner { name: name.into(), login, patience, give_up, out, state: Mutex::new(state), changed: watch::channel(()).0 });
        let socket = match inner.connect().await {
            Ok(s) => s,
            Err(Fail::Now(e) | Fail::Ever(e)) => bail!(e),
        };
        let rx = inner.up(true);
        tokio::spawn(inner.clone().keep(socket, rx));
        Ok(Remote(inner))
    }

    pub fn name(&self) -> &str {
        &self.0.name
    }

    pub fn folder(&self) -> Option<&str> {
        self.0.login.folder.as_deref()
    }

    pub fn connected(&self) -> bool {
        matches!(self.0.lock().phase, Phase::Up { .. })
    }

    /// Call a method, through lost links and restarts of the service.
    pub async fn call(&self, method: &str, mut params: Value) -> Result<Value, RpcError> {
        let me = &self.0;
        let own = matches!(method, "turn/send" | "session/create");
        let until = me.patience.map(|p| Instant::now() + p);
        let mut sent = false;
        loop {
            me.wait_up(until, sent).await?;
            // An older service does not know the key, and would do it twice.
            let keyed = own || me.lock().keyed.contains(method);
            if sent && !keyed && !repeatable(method) {
                return Err(unknown_outcome());
            }
            if keyed && params["idempotency_key"].is_null() {
                params["idempotency_key"] = json!(uuid::Uuid::now_v7().to_string());
            }
            let Some(answer) = me.send(method, &params) else { continue };
            sent = true;
            match answer.await {
                Ok(Ok(v)) => {
                    // Accepted is not begun: a service that dies in between forgets the turn. Then it
                    // is sent again, with the same key.
                    if method == "turn/send" && !me.begun(&params["session_id"], &v["turn_id"], until).await {
                        continue;
                    }
                    return Ok(v);
                }
                Ok(Err(e)) => match e.kind() {
                    // Not taken on at all.
                    ErrorCode::RateLimited => tokio::time::sleep(Duration::from_millis(e.data.retry_after_ms.unwrap_or(500).clamp(50, 5000))).await,
                    ErrorCode::Unavailable if method == "turn/send" && until.is_none_or(|u| Instant::now() < u) => tokio::time::sleep(Duration::from_millis(500)).await,
                    // A restarted service asks again after a moment, under the same ID.
                    ErrorCode::NotFound if method.ends_with("/respond") && me.reopening() => tokio::time::sleep(Duration::from_millis(300)).await,
                    _ => return Err(e),
                },
                Err(_) if method == "events/subscribe" => {
                    // The link renews subscriptions itself.
                    me.wait_up(until, true).await?;
                    return Ok(json!({}));
                }
                Err(_) if keyed || repeatable(method) => {}
                Err(_) => return Err(unknown_outcome()),
            }
        }
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn tell(&self, state: &str, text: &str) {
        let _ = self.out.send(Notification { jsonrpc: "2.0".into(), method: LINK.into(), params: json!({"state": state, "text": text}) });
    }

    fn reopening(&self) -> bool {
        matches!(self.lock().phase, Phase::Up { since, first: false, .. } if since.elapsed() < REOPENING)
    }

    async fn wait_up(&self, until: Option<Instant>, sent: bool) -> Result<(), RpcError> {
        let mut changed = self.changed.subscribe();
        loop {
            match &self.lock().phase {
                Phase::Up { .. } => return Ok(()),
                Phase::Dead(why) => return Err(RpcError::new(ErrorCode::Unavailable, why.clone())),
                Phase::Down => {}
            }
            let late = async {
                match until {
                    Some(u) => tokio::time::sleep_until(u).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = changed.changed() => {}
                _ = late => return Err(if sent { unknown_outcome() } else {
                    RpcError::new(ErrorCode::Unavailable, format!("not connected to {}, so nothing was sent", self.name))
                }),
            }
        }
    }

    /// Hand a request to the connection. `None` when there is none.
    fn send(&self, method: &str, params: &Value) -> Option<oneshot::Receiver<Result<Value, RpcError>>> {
        let mut st = self.lock();
        let Phase::Up { tx, .. } = &st.phase else { return None };
        let id = st.next_id;
        tx.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()).ok()?;
        st.next_id += 1;
        let mut session = None;
        if method == "events/subscribe" {
            session = params["session_id"].as_str().map(str::to_string);
            let last = params["from_seq"].as_u64().unwrap_or(1).saturating_sub(1);
            let sub = st.subs.entry(params["session_id"].as_str().unwrap_or_default().into()).or_insert(Sub { last, id: None, old: HashSet::new() });
            sub.last = last;
            let before = sub.id.take();
            sub.old.extend(before);
        }
        let (answer, rx) = oneshot::channel();
        st.waiting.insert(id, (session, answer));
        Some(rx)
    }

    /// Wait until a turn is in the log. False when the link was lost first.
    async fn begun(&self, session: &Value, turn: &Value, until: Option<Instant>) -> bool {
        let mut changed = self.changed.subscribe();
        let until = until.unwrap_or_else(|| Instant::now() + Duration::from_secs(60));
        loop {
            {
                let st = self.lock();
                let followed = st.subs.contains_key(session.as_str().unwrap_or_default());
                if !followed || st.begun.iter().any(|t| Some(t.as_str()) == turn.as_str()) {
                    return true;
                }
                if !matches!(st.phase, Phase::Up { .. }) {
                    return false;
                }
            }
            // A hook may take its time over the prompt.
            if tokio::time::timeout_at(until, changed.changed()).await.is_err() {
                return true;
            }
        }
    }

    async fn connect(&self) -> Result<Socket, Fail> {
        let l = &self.login;
        let work = async {
            let a = Address::parse(&l.url).map_err(|e| Fail::Ever(e.to_string()))?;
            let stream = a.dial(l.ca.as_deref()).await.map_err(|e| Fail::Now(format!("{e:#}")))?;
            let secret = |v: String| HeaderValue::from_str(&v).map_err(|_| Fail::Ever("the stored sign-in is damaged; run `stewpot connect` again".into()));
            let path = if l.cookie.is_some() { "/ws" } else { "/" };
            let r = Request::builder()
                .uri(format!("{}://{}{path}", if a.tls { "wss" } else { "ws" }, a.authority))
                .header("Host", &a.authority)
                .header("Connection", "Upgrade")
                .header("Upgrade", "websocket")
                .header("Sec-WebSocket-Version", "13")
                .header("Sec-WebSocket-Key", generate_key());
            let r = match &l.cookie {
                Some(name) => r.header("Origin", &l.url).header("Cookie", secret(format!("{name}={}", l.credential))?),
                None => r.header("Authorization", secret(format!("Bearer {}", l.credential))?),
            };
            let r = r.body(()).map_err(|e| Fail::Ever(e.to_string()))?;
            let limits = WebSocketConfig { max_message_size: Some(MAX_MESSAGE), max_frame_size: Some(MAX_MESSAGE), ..Default::default() };
            let (mut ws, _) = tokio_tungstenite::client_async_with_config(r, stream, Some(limits)).await.map_err(|e| match e {
                WsError::Http(r) if r.status() == 401 => self.signed_out(),
                WsError::Http(r) => Fail::Now(format!("{} answered {}", a.authority, r.status())),
                e => Fail::Now(format!("{}: {e}", a.authority)),
            })?;
            let hello = json!({
                "protocol_version": stewpot_protocol::PROTOCOL_VERSION,
                "client": {"name": "stewpot-cli", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"approvals": true},
            });
            let lost = |e: WsError| Fail::Now(format!("{}: {e}", a.authority));
            ws.send(Message::Text(json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": hello}).to_string())).await.map_err(lost)?;
            while let Some(m) = ws.next().await {
                let Message::Text(t) = m.map_err(lost)? else { continue };
                let v: Value = serde_json::from_str(&t).unwrap_or_default();
                if v["id"] != 0 {
                    continue;
                }
                if v["error"].is_null() {
                    self.lock().keyed = serde_json::from_value(v["result"]["keyed_methods"].clone()).unwrap_or_default();
                    return Ok(ws);
                }
                let why = format!("{}: {}", a.authority, v["error"]["message"].as_str().unwrap_or_default());
                return Err(match v["error"]["data"]["code"].as_str() {
                    Some("unauthenticated") => self.signed_out(),
                    Some("version_mismatch") => Fail::Ever(why),
                    _ => Fail::Now(why),
                });
            }
            Err(Fail::Now(format!("{} hung up", a.authority)))
        };
        tokio::time::timeout(DIAL * 2, work).await.unwrap_or_else(|_| Err(Fail::Now(format!("{} does not answer", self.login.url))))
    }

    fn signed_out(&self) -> Fail {
        Fail::Ever(format!("{SIGNED_OUT} {} any more. Sign in again: stewpot connect {}", self.name, self.login.url))
    }

    /// The link works: let calls through and go on with every subscription.
    fn up(self: &Arc<Self>, first: bool) -> mpsc::UnboundedReceiver<String> {
        let (tx, rx) = mpsc::unbounded_channel();
        let sessions: Vec<String> = {
            let mut st = self.lock();
            st.phase = Phase::Up { tx, since: Instant::now(), first };
            for s in st.subs.values_mut() {
                (s.id, s.old) = (None, HashSet::new());
            }
            st.subs.keys().cloned().collect()
        };
        for s in sessions {
            tokio::spawn(self.clone().renew(s));
        }
        self.changed.send_replace(());
        rx
    }

    async fn renew(self: Arc<Self>, session: String) {
        for _ in 0..15 {
            let Some(last) = self.lock().subs.get(&session).map(|s| s.last) else { return };
            let Some(answer) = self.send("events/subscribe", &json!({"session_id": session, "from_seq": last + 1})) else { return };
            match answer.await {
                Ok(Ok(_)) | Err(_) => return,
                Ok(Err(e)) if matches!(e.kind(), ErrorCode::NotFound | ErrorCode::Forbidden) => return self.tell("error", &format!("cannot follow the session any more: {}", e.message)),
                // It may still be opening after a restart.
                Ok(Err(_)) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
        self.tell("error", "cannot follow the session any more: the service there does not open it");
    }

    /// Run the link, and make a new one whenever it is lost.
    async fn keep(self: Arc<Self>, mut socket: Socket, mut rx: mpsc::UnboundedReceiver<String>) {
        loop {
            self.pump(socket, rx).await;
            {
                let mut st = self.lock();
                st.phase = Phase::Down;
                // Dropping the senders tells the callers.
                st.waiting.clear();
            }
            self.changed.send_replace(());
            self.tell("lost", &format!("Connection to {} lost. Trying again…", self.name));
            let start = Instant::now();
            let mut pause = Duration::from_millis(250);
            socket = loop {
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(SLOWEST_RETRY);
                let why = match self.connect().await {
                    Ok(s) => break s,
                    Err(Fail::Ever(why)) => why,
                    Err(Fail::Now(why)) if self.give_up.is_some_and(|g| start.elapsed() > g) => format!("gave up on {}: {why}", self.name),
                    Err(Fail::Now(why)) => {
                        tracing::debug!("{why}");
                        continue;
                    }
                };
                self.lock().phase = Phase::Dead(why.clone());
                self.changed.send_replace(());
                self.tell("closed", &why);
                return;
            };
            rx = self.up(false);
            self.tell("back", &format!("Connected to {} again.", self.name));
        }
    }

    /// Carry messages both ways until the link is lost.
    async fn pump(&self, mut ws: Socket, mut rx: mpsc::UnboundedReceiver<String>) {
        let mut heard = Instant::now();
        let mut ping = tokio::time::interval(PING_EVERY);
        loop {
            let out = tokio::select! {
                m = ws.next() => {
                    heard = Instant::now();
                    match m {
                        Some(Ok(Message::Text(t))) => self.take(&t),
                        Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                        Some(Ok(_)) => {}
                    }
                    continue;
                }
                Some(t) = rx.recv() => Message::Text(t),
                _ = ping.tick() => {
                    if heard.elapsed() > SILENCE {
                        return;
                    }
                    Message::Ping(vec![])
                }
            };
            if !matches!(tokio::time::timeout(SILENCE, ws.send(out)).await, Ok(Ok(()))) {
                return;
            }
        }
    }

    fn take(&self, text: &str) {
        let Ok(mut v) = serde_json::from_str::<Value>(text) else { return };
        if v["method"] == "event" {
            let p = &v["params"];
            let e = &p["event"];
            let mut st = self.lock();
            let Some(sub) = st.subs.get_mut(e["session_id"].as_str().unwrap_or_default()) else { return };
            let (seq, passing) = (e["seq"].as_u64().unwrap_or(0), e["ephemeral"] == true);
            if sub.old.contains(p["subscription"].as_str().unwrap_or_default()) || !passing && seq <= sub.last {
                return;
            }
            sub.id = p["subscription"].as_str().map(str::to_string);
            if !passing {
                sub.last = seq;
            }
            let begun = (e["type"] == "turn.started").then(|| e["turn_id"].as_str().map(str::to_string)).flatten();
            if let Some(t) = &begun {
                st.begun.push_back(t.clone());
                if st.begun.len() > 64 {
                    st.begun.pop_front();
                }
            }
            drop(st);
            let _ = self.out.send(Notification { jsonrpc: "2.0".into(), method: "event".into(), params: v["params"].take() });
            if begun.is_some() {
                self.changed.send_replace(());
            }
            return;
        }
        let Some(id) = v["id"].as_u64() else { return };
        let mut st = self.lock();
        let result = match v.get_mut("error").map(Value::take) {
            Some(e) if !e.is_null() => Err(serde_json::from_value(e).unwrap_or_else(|_| RpcError::internal("an error this version does not know"))),
            _ => Ok(v["result"].take()),
        };
        if let Some((session, answer)) = st.waiting.remove(&id) {
            if let (Some(sub), Ok(r)) = (session.and_then(|s| st.subs.get_mut(&s)), &result) {
                sub.id = r["subscription"].as_str().map(str::to_string);
            }
            let _ = answer.send(result);
        }
    }
}

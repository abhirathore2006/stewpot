//! A WebSocket connection that makes itself anew when it is lost (CLD-8, CLD-19).
//!
//! Events go on after the last one seen. A call whose answer was lost is sent again only when that cannot do
//! anything twice: it changes nothing, sets something to a value, or carries an idempotency key.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use stewpot_protocol::{decode_event, method_info, ErrorCode, Event, EventKind, InitializeResult, RpcError, Scope};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tokio_rustls::rustls::{self, pki_types};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::WebSocketStream;

use crate::client::Router;
use crate::error::{decode_rpc_error, Error};

const ANSWER: Duration = Duration::from_secs(20);
const PING_EVERY: Duration = Duration::from_secs(10);
/// Without a sign of life for this long, the connection is dead even if nothing said so.
const SILENCE: Duration = Duration::from_secs(30);

/// Send, but not for ever: nothing is read meanwhile, so nobody would notice that the other side is gone.
async fn sent(socket: &mut Socket, m: Message) -> bool {
    matches!(tokio::time::timeout(SILENCE, socket.send(m)).await, Ok(Ok(())))
}

const SLOWEST_RETRY: Duration = Duration::from_secs(10);
/// How long after a new connection a session may still be on its way back into a restarted service.
const REOPENING: Duration = Duration::from_secs(15);
const BEGUN: Duration = Duration::from_secs(60);
/// The whole log of a session comes in one message.
const MAX_MESSAGE: usize = 256 << 20;
/// Most events kept for a subscription whose answer has not come yet.
const EARLY: usize = 4096;

/// What happens to a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// It was lost, and is being made again.
    Lost,
    /// It is there again, and events go on where they stopped.
    Back,
}

/// Told when the connection is lost and when it is back.
pub type LinkHandler = Arc<dyn Fn(LinkState) + Send + Sync>;

/// Options for [`Client::connect_ws_with`](crate::Client::connect_ws_with).
#[derive(Clone)]
pub struct WsOptions {
    /// Connect again when the connection is lost. On by default.
    pub reconnect: bool,
    /// How long to try before every call fails. Ten minutes by default.
    pub give_up: Duration,
    /// PEM certificates to trust instead of the public authorities, for a server with its own.
    pub ca: Option<String>,
    /// Told when the connection is lost and when it is back.
    pub on_link: Option<LinkHandler>,
}

impl Default for WsOptions {
    fn default() -> Self {
        WsOptions { reconnect: true, give_up: Duration::from_secs(600), ca: None, on_link: None }
    }
}

impl std::fmt::Debug for WsOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsOptions").field("reconnect", &self.reconnect).field("give_up", &self.give_up).finish_non_exhaustive()
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
type Socket = WebSocketStream<Box<dyn Stream>>;

/// Why a connection could not be made.
enum Fail {
    /// Trying again may help.
    Now(Error),
    /// It will not.
    Ever(Error),
}

/// Why there will be no connection any more.
enum End {
    Closed,
    Refused(RpcError),
    Away(String),
}

impl End {
    fn error(&self) -> Error {
        match self {
            End::Closed => Error::Closed,
            End::Refused(e) => Error::Rpc(e.clone()),
            End::Away(e) => Error::Transport(format!("the server could not be reached again: {e}")),
        }
    }
}

enum Phase {
    Up { tx: mpsc::UnboundedSender<String>, since: Instant, first: bool },
    Down,
    Dead(End),
}

/// A subscription, over as many connections as it takes.
struct Follow {
    session: Value,
    /// The last stored event passed on.
    last: u64,
}

type Answer = oneshot::Sender<Result<Value, RpcError>>;

struct State {
    phase: Phase,
    next_id: u64,
    /// Open calls; for a subscription with its name here.
    waiting: HashMap<u64, (Option<String>, Answer)>,
    follows: HashMap<String, Follow>,
    /// The names of the subscriptions, by those of the current connection.
    names: HashMap<String, String>,
    early: HashMap<String, VecDeque<Event>>,
    /// Turns that are in the log for sure.
    begun: VecDeque<String>,
    /// Methods for which the service there takes an idempotency key.
    keyed: HashSet<String>,
}

pub(crate) struct Link {
    url: String,
    token: String,
    hello: Value,
    opts: WsOptions,
    router: Arc<Mutex<Router>>,
    state: Mutex<State>,
    /// Changes whenever `phase` or `begun` does.
    changed: watch::Sender<()>,
}

/// Calls that may be sent twice: they change nothing, or a second one finds the work done. `agent/update` is none of
/// them: each makes a version, and the second could undo what somebody else changed in between.
fn repeatable(method: &str) -> bool {
    method_info(method).is_some_and(|m| m.scope == Some(Scope::ReadEvents))
        || matches!(
            method,
            "session/resume" | "session/close" | "session/set_model" | "session/set_reviewer" | "turn/interrupt" | "approval/respond" | "question/respond" | "mode/set" | "tool/register" | "tool/result"
                | "hook/register" | "hook/unregister" | "hook/result" | "program/serve" | "inbox/seen"
                | "agent/set_lead" | "agent/set_limits" | "agent/pause" | "agent/resume" | "agent/stop" | "agent/pause_all" | "artifact/unpublish"
        )
}

fn unknown_outcome() -> Error {
    Error::Transport("the connection dropped before the answer came, so this may or may not have happened. Check before you repeat it".into())
}

impl Link {
    /// Connect. A server that cannot be reached the first time is an error at once. The future keeps the
    /// connection, and has to run for as long as it is needed.
    pub(crate) async fn open(url: &str, token: &str, hello: Value, opts: WsOptions, router: Arc<Mutex<Router>>) -> Result<(Arc<Link>, InitializeResult, impl std::future::Future<Output = ()>), Error> {
        let state = State {
            phase: Phase::Down,
            next_id: 1,
            waiting: HashMap::new(),
            follows: HashMap::new(),
            names: HashMap::new(),
            early: HashMap::new(),
            begun: VecDeque::new(),
            keyed: HashSet::new(),
        };
        let link = Arc::new(Link { url: url.into(), token: token.into(), hello, opts, router, state: Mutex::new(state), changed: watch::channel(()).0 });
        let (socket, info) = link.connect().await.map_err(|(Fail::Now(e) | Fail::Ever(e))| e)?;
        let rx = link.up(&info, true);
        Ok((link.clone(), info, link.keep(socket, rx)))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn tell(&self, s: LinkState) {
        if let Some(f) = &self.opts.on_link {
            f(s);
        }
    }

    /// Whether events may be about things that were settled while nobody was connected.
    pub(crate) fn reopening(&self) -> bool {
        matches!(self.lock().phase, Phase::Up { since, first: false, .. } if since.elapsed() < REOPENING)
    }

    /// Whether the server can be reached now.
    pub(crate) fn connected(&self) -> bool {
        self.since().is_some()
    }

    pub(crate) fn since(&self) -> Option<Instant> {
        match self.lock().phase {
            Phase::Up { since, .. } => Some(since),
            _ => None,
        }
    }

    pub(crate) fn forget(&self, name: &str) {
        self.lock().follows.remove(name);
    }

    /// Call a method, through lost connections and restarts of the service.
    pub(crate) async fn request(&self, method: &str, mut params: Value) -> Result<Value, Error> {
        if method == "events/subscribe" {
            return self.subscribe(&params).await;
        }
        let until = Instant::now() + self.opts.give_up;
        let again_later = || Instant::now() < until;
        let mut sent = false;
        loop {
            self.wait_up(until, sent).await?;
            // An older service does not know the key, and would do it twice.
            let keyed = matches!(method, "turn/send" | "session/create") || self.lock().keyed.contains(method);
            let again = self.opts.reconnect && (keyed || repeatable(method));
            if let Some(p) = params.as_object_mut().filter(|_| keyed && self.opts.reconnect) {
                if p.get("idempotency_key").is_none_or(|k| k.is_null()) {
                    p.insert("idempotency_key".into(), json!(uuid::Uuid::now_v7().to_string()));
                }
            }
            let Some(answer) = self.send(method, &params, None) else { continue };
            sent = true;
            match answer.await {
                Ok(Ok(v)) => {
                    // Accepted is not begun: a service that dies in between forgets the turn. Then it is sent
                    // again, with the same key.
                    if method == "turn/send" && self.opts.reconnect && !self.has_begun(&params["session_id"], &v["turn_id"]).await {
                        continue;
                    }
                    return Ok(v);
                }
                Ok(Err(e)) if again_later() => match e.kind() {
                    // Not taken on at all.
                    ErrorCode::RateLimited => tokio::time::sleep(Duration::from_millis(e.data.retry_after_ms.unwrap_or(500).clamp(50, 5000))).await,
                    // The service is stopping, and will be back.
                    ErrorCode::Unavailable if method == "turn/send" && self.opts.reconnect => tokio::time::sleep(Duration::from_millis(500)).await,
                    // A restarted service asks again after a moment, under the same ID.
                    ErrorCode::NotFound if method.ends_with("/respond") && self.reopening() => tokio::time::sleep(Duration::from_millis(300)).await,
                    _ => return Err(Error::Rpc(e)),
                },
                Ok(Err(e)) => return Err(Error::Rpc(e)),
                Err(_) if again => {}
                Err(_) if !self.opts.reconnect => return Err(Error::Closed),
                Err(_) => return Err(unknown_outcome()),
            }
        }
    }

    async fn wait_up(&self, until: Instant, sent: bool) -> Result<(), Error> {
        let mut changed = self.changed.subscribe();
        loop {
            match &self.lock().phase {
                Phase::Up { .. } => return Ok(()),
                Phase::Dead(end) => return Err(end.error()),
                Phase::Down => {}
            }
            if tokio::time::timeout_at(until, changed.changed()).await.is_err() {
                return Err(if sent { unknown_outcome() } else { Error::Transport("not connected, so nothing was sent".into()) });
            }
        }
    }

    /// Hand a call to the connection. `None` when there is none.
    fn send(&self, method: &str, params: &Value, follow: Option<String>) -> Option<oneshot::Receiver<Result<Value, RpcError>>> {
        let mut s = self.lock();
        let id = s.next_id;
        let Phase::Up { tx, .. } = &s.phase else { return None };
        tx.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()).ok()?;
        let (otx, orx) = oneshot::channel();
        s.next_id += 1;
        s.waiting.insert(id, (follow, otx));
        Some(orx)
    }

    async fn subscribe(&self, params: &Value) -> Result<Value, Error> {
        self.wait_up(Instant::now() + self.opts.give_up, false).await?;
        let from = params["from_seq"].as_u64().unwrap_or(1);
        let name = {
            let mut s = self.lock();
            s.next_id += 1;
            let name = format!("link-{}", s.next_id);
            s.follows.insert(name.clone(), Follow { session: params["session_id"].clone(), last: from.saturating_sub(1) });
            name
        };
        // Without an answer, the next connection renews it.
        if let Some(Err(e)) = self.follow(&name).await {
            self.forget(&name);
            return Err(Error::Rpc(e));
        }
        Ok(json!({"subscription": name}))
    }

    /// Ask for the events after the last one. `None` when the connection was lost.
    async fn follow(&self, name: &str) -> Option<Result<Value, RpcError>> {
        let params = self.lock().follows.get(name).map(|f| json!({"session_id": f.session, "from_seq": f.last + 1}))?;
        self.send("events/subscribe", &params, Some(name.into()))?.await.ok()
    }

    /// Go on with a subscription over a new connection.
    async fn renew(self: Arc<Self>, name: String) {
        for _ in 0..15 {
            match self.follow(&name).await {
                None | Some(Ok(_)) => return,
                Some(Err(e)) if matches!(e.kind(), ErrorCode::NotFound | ErrorCode::Forbidden) => break,
                // It may still be opening after a restart.
                Some(Err(_)) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
        self.forget(&name);
        self.router.lock().unwrap().unregister(&name);
    }

    /// Wait until a turn is in the log. False when the connection was lost first.
    async fn has_begun(&self, session: &Value, turn: &Value) -> bool {
        let Some(turn) = turn.as_str() else { return true };
        // A hook may take its time over the prompt.
        let until = Instant::now() + BEGUN;
        let mut changed = self.changed.subscribe();
        loop {
            {
                let s = self.lock();
                if s.begun.iter().any(|t| t == turn) || !s.follows.values().any(|f| f.session == *session) || matches!(s.phase, Phase::Dead(_)) {
                    return true;
                }
                if matches!(s.phase, Phase::Down) {
                    return false;
                }
            }
            if tokio::time::timeout_at(until, changed.changed()).await.is_err() {
                return true;
            }
        }
    }

    // ---------------------------------------------------------------- the connection

    async fn connect(&self) -> Result<(Socket, InitializeResult), Fail> {
        tokio::time::timeout(ANSWER, async {
            let mut socket = dial(&self.url, &self.token, self.opts.ca.as_deref()).await?;
            let info = self.first(&mut socket, "initialize", &self.hello).await?;
            // What was asked over the last connection is over. Sessions that go on want these at once.
            let parts = {
                let r = self.router.lock().unwrap();
                r.stop_parts();
                r.parts()
            };
            if let Some(p) = parts {
                self.first(&mut socket, "program/serve", &p.listed()).await?;
            }
            Ok((socket, serde_json::from_value(info).map_err(|e| Fail::Ever(e.into()))?))
        })
        .await
        .unwrap_or_else(|_| Err(Fail::Now(Error::Transport("the server does not answer".into()))))
    }

    /// A call before all others.
    async fn first(&self, socket: &mut Socket, method: &str, params: &Value) -> Result<Value, Fail> {
        let lost = |e: WsError| Fail::Now(Error::Transport(e.to_string()));
        socket.send(Message::Text(json!({"jsonrpc": "2.0", "id": 0, "method": method, "params": params}).to_string())).await.map_err(lost)?;
        loop {
            let m = socket.next().await.ok_or(Fail::Now(Error::Closed))?.map_err(lost)?;
            let Message::Text(t) = m else { continue };
            let mut v: Value = serde_json::from_str(&t).unwrap_or_default();
            if v["id"] != 0 {
                self.for_parts(v);
                continue;
            }
            if !v["error"].is_null() {
                let e = decode_rpc_error(&v["error"]);
                let ever = matches!(e.kind(), ErrorCode::Unauthenticated | ErrorCode::VersionMismatch);
                return Err(if ever { Fail::Ever(Error::Rpc(e)) } else { Fail::Now(Error::Rpc(e)) });
            }
            return Ok(v["result"].take());
        }
    }

    /// Something for what this program serves, if it is that.
    fn for_parts(&self, m: Value) {
        if m["method"].as_str().is_some_and(|m| m.starts_with("program.")) {
            self.router.lock().unwrap().ask_parts(m);
        }
    }

    fn up(&self, info: &InitializeResult, first: bool) -> mpsc::UnboundedReceiver<String> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut s = self.lock();
        s.keyed = info.keyed_methods.iter().cloned().collect();
        s.phase = Phase::Up { tx, since: Instant::now(), first };
        drop(s);
        self.changed.send_replace(());
        rx
    }

    fn down(&self, end: Option<End>) {
        let mut s = self.lock();
        let dead = end.is_some();
        s.phase = end.map_or(Phase::Down, Phase::Dead);
        // Dropping the senders wakes the callers.
        s.waiting.clear();
        s.names.clear();
        s.early.clear();
        drop(s);
        if dead {
            self.router.lock().unwrap().close();
        }
        self.changed.send_replace(());
    }

    async fn keep(self: Arc<Self>, mut socket: Socket, mut rx: mpsc::UnboundedReceiver<String>) {
        loop {
            self.serve(&mut socket, &mut rx).await;
            if !self.opts.reconnect {
                return self.down(Some(End::Closed));
            }
            self.down(None);
            self.tell(LinkState::Lost);
            let (start, mut pause) = (Instant::now(), Duration::from_millis(250));
            loop {
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(SLOWEST_RETRY);
                match self.connect().await {
                    Ok((s, info)) => {
                        socket = s;
                        rx = self.up(&info, false);
                        break;
                    }
                    Err(Fail::Ever(Error::Rpc(e))) => return self.down(Some(End::Refused(e))),
                    Err(Fail::Ever(e)) => return self.down(Some(End::Away(e.to_string()))),
                    Err(Fail::Now(e)) if start.elapsed() > self.opts.give_up => return self.down(Some(End::Away(e.to_string()))),
                    Err(Fail::Now(_)) => {}
                }
            }
            let names: Vec<String> = self.lock().follows.keys().cloned().collect();
            for n in names {
                tokio::spawn(self.clone().renew(n));
            }
            self.tell(LinkState::Back);
        }
    }

    /// Until the connection is lost.
    async fn serve(&self, socket: &mut Socket, rx: &mut mpsc::UnboundedReceiver<String>) {
        let mut ping = tokio::time::interval(PING_EVERY);
        let mut heard = Instant::now();
        loop {
            tokio::select! {
                line = rx.recv() => {
                    let Some(line) = line else { return };
                    if !sent(socket, Message::Text(line)).await {
                        return;
                    }
                }
                m = socket.next() => {
                    heard = Instant::now();
                    match m {
                        Some(Ok(Message::Text(t))) => self.incoming(&t),
                        Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                        Some(Ok(_)) => {}
                    }
                }
                _ = ping.tick() => {
                    if heard.elapsed() > SILENCE || !sent(socket, Message::Ping(vec![])).await {
                        return;
                    }
                }
            }
        }
    }

    fn incoming(&self, text: &str) {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            tracing::warn!("ignoring unparseable message from core");
            return;
        };
        if v["method"] == "event" {
            let Some(id) = v["params"]["subscription"].as_str() else { return };
            match decode_event(v["params"]["event"].clone()) {
                Ok(Some(e)) => {
                    let mut s = self.lock();
                    match s.names.get(id).cloned() {
                        Some(name) => self.pass(&mut s, &name, e),
                        None => {
                            let q = s.early.entry(id.into()).or_default();
                            if q.len() < EARLY {
                                q.push_back(e);
                            }
                        }
                    }
                }
                Ok(None) => tracing::debug!("skipping event of unknown type"),
                Err(e) => tracing::warn!("skipping malformed event: {e}"),
            }
            return;
        }
        let Some(id) = v["id"].as_u64() else { return self.for_parts(v) };
        let mut s = self.lock();
        let Some((follow, answer)) = s.waiting.remove(&id) else { return };
        let result = if v["error"].is_null() { Ok(v["result"].clone()) } else { Err(decode_rpc_error(&v["error"])) };
        if let (Some(name), Ok(r)) = (follow, &result) {
            let id = r["subscription"].as_str().unwrap_or_default().to_string();
            for e in s.early.remove(&id).unwrap_or_default() {
                self.pass(&mut s, &name, e);
            }
            s.names.insert(id, name);
        }
        drop(s);
        let _ = answer.send(result);
    }

    /// Give an event to its stream, unless it was there before.
    fn pass(&self, s: &mut State, name: &str, e: Event) {
        let Some(f) = s.follows.get_mut(name) else { return };
        if !e.ephemeral {
            if e.seq <= f.last {
                return;
            }
            f.last = e.seq;
        }
        if let (EventKind::TurnStarted { .. }, Some(turn)) = (&e.kind, &e.turn_id) {
            s.begun.push_back(turn.clone());
            if s.begun.len() > 64 {
                s.begun.pop_front();
            }
            self.changed.send_replace(());
        }
        self.router.lock().unwrap().deliver(name, e);
    }
}

fn no_address(url: &str) -> Error {
    Error::Rpc(RpcError::invalid_params(format!("{url} is not an address like wss://pot.example.com:7341")))
}

/// Connect, with the token only going to a server on this computer or over an encrypted connection.
async fn dial(url: &str, token: &str, ca: Option<&str>) -> Result<Socket, Fail> {
    let mut req = url.into_client_request().map_err(|_| Fail::Ever(no_address(url)))?;
    let auth = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| Fail::Ever(Error::Rpc(RpcError::invalid_params("the token has characters that no token has"))))?;
    req.headers_mut().insert("Authorization", auth);
    let tls = match req.uri().scheme_str() {
        Some("wss") => true,
        Some("ws") => false,
        _ => return Err(Fail::Ever(no_address(url))),
    };
    let host = req.uri().host().ok_or_else(|| Fail::Ever(no_address(url)))?.trim_matches(['[', ']']).to_string();
    let port = req.uri().port_u16().unwrap_or(if tls { 443 } else { 80 });
    let open = || Fail::Ever(Error::Rpc(RpcError::invalid_params(format!(
        "{url} is not encrypted, so others on the way could take the token. Use wss://, or forward the port with ssh and use 127.0.0.1"
    ))));
    if !tls && !matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") {
        return Err(open());
    }
    let away = |e: std::io::Error| Fail::Now(Error::Transport(format!("cannot reach {host}:{port}: {e}")));
    let tcp = TcpStream::connect((host.as_str(), port)).await.map_err(away)?;
    let _ = tcp.set_nodelay(true);
    let stream: Box<dyn Stream> = if tls {
        let name = pki_types::ServerName::try_from(host.clone()).map_err(|_| Fail::Ever(no_address(url)))?;
        let config = trust(ca).map_err(|e| Fail::Ever(Error::Rpc(RpcError::invalid_params(e))))?;
        Box::new(tokio_rustls::TlsConnector::from(config).connect(name, tcp).await.map_err(away)?)
    } else {
        // `localhost` can be made to point elsewhere.
        if !tcp.peer_addr().map_err(away)?.ip().is_loopback() {
            return Err(open());
        }
        Box::new(tcp)
    };
    #[allow(deprecated)] // The setting is only there for older code, and has to be given.
    let limits = WebSocketConfig { max_message_size: Some(MAX_MESSAGE), max_frame_size: Some(MAX_MESSAGE), ..Default::default() };
    match tokio_tungstenite::client_async_with_config(req, stream, Some(limits)).await {
        Ok((s, _)) => Ok(s),
        Err(WsError::Http(r)) if r.status() == 401 => Err(Fail::Ever(Error::Rpc(RpcError::new(ErrorCode::Unauthenticated, "the server does not accept the token")))),
        Err(e) => Err(Fail::Now(Error::Transport(e.to_string()))),
    }
}

/// Certificates are always checked: against the public authorities, or only against `ca`.
#[allow(deprecated)] // As in the server: ring has no post-quantum key exchange, and builds everywhere.
fn trust(ca: Option<&str>) -> Result<Arc<rustls::ClientConfig>, String> {
    use pki_types::pem::PemObject;
    let mut roots = rustls::RootCertStore::empty();
    match ca {
        None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
        Some(pem) => {
            for c in pki_types::CertificateDer::pem_slice_iter(pem.as_bytes()) {
                roots.add(c.map_err(|e| format!("the certificate: {e}"))?).map_err(|e| format!("the certificate: {e}"))?;
            }
            if roots.is_empty() {
                return Err("there is no certificate in `ca`".into());
            }
        }
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let c = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().map_err(|e| e.to_string())?;
    Ok(Arc::new(c.with_root_certificates(roots).with_no_client_auth()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn what_makes_something_new_is_not_sent_twice() {
        for m in ["agent/update", "turn/send", "session/create", "memory/add"] {
            assert!(!super::repeatable(m), "{m}");
        }
        assert!(super::repeatable("session/list") && super::repeatable("agent/pause"));
    }
}

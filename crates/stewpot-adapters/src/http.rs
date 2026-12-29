//! The HTTP server shared by the A2A and AG-UI adapters and the MCP server (ADP-9, MCP-20).
//!
//! - Binds `127.0.0.1` by default and refuses a non-loopback address unless TLS
//!   is configured (CSEC-3, CSEC-4).
//! - Every request, except a CORS preflight and (only when the operator allows
//!   it) the A2A agent card, must carry `Authorization: Bearer <token>` verified
//!   by [`TokenIssuer`]: format, signature, expiry and revocation. There is no
//!   unauthenticated mode.
//! - Host and Origin headers are checked on every request (CSEC-5); bodies are
//!   size-limited; requests are rate-limited per token (CSEC-10).
//! - The caller acts with its token's owner, scopes and session binding; the
//!   engine checks each method's scope.

use std::convert::Infallible;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{json, Value};
use stewpot_auth::{check_host_with, check_origin, RateLimiter, TokenInfo, TokenIssuer};
use stewpot_core::{ClientCtx, Engine};
use stewpot_protocol::{Notification, Scope};
use stewpot_server::rustls::ServerConfig as TlsServerConfig;
use stewpot_server::ServeError;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Semaphore};
use tokio_rustls::TlsAcceptor;

use crate::a2a::{self, A2aOptions};
use crate::ag_ui::{self, AgUiOptions};
use crate::common::{new_ctx, SessionDefaults};
use crate::mcp_server::{self, McpServeOptions, McpServer};

/// Default port of the adapter HTTP server.
pub const DEFAULT_ADAPTER_PORT: u16 = 7342;

/// Configuration of the adapter HTTP server.
#[derive(Clone)]
pub struct HttpAdapterConfig {
    /// Address to bind. Default `127.0.0.1:7342`.
    pub bind: SocketAddr,
    /// TLS configuration. Required for any non-loopback bind.
    pub tls: Option<Arc<TlsServerConfig>>,
    /// Browser origins allowed to call (`scheme://host[:port]`). Requests without
    /// an Origin header (non-browser clients) are always allowed.
    pub allowed_origins: Vec<String>,
    /// Extra host names accepted in the Host header.
    pub allowed_hosts: Vec<String>,
    /// Public base URL (`https://agent.example.com`) for the agent card; derived
    /// from the bound address when absent.
    pub public_url: Option<String>,
    /// Settings for sessions the adapters create. `workspace` is required.
    pub session: SessionDefaults,
    /// Mount the A2A adapter.
    pub a2a: Option<A2aOptions>,
    /// Mount the AG-UI adapter.
    pub ag_ui: Option<AgUiOptions>,
    /// Mount Stewpot as an MCP server. It has its own settings for sessions.
    pub mcp: Option<McpServeOptions>,
    /// Largest request body in bytes.
    pub max_body_bytes: usize,
    /// Concurrent connections; further ones are dropped.
    pub max_connections: usize,
    /// Per-token rate limit burst.
    pub rate_burst: u32,
    /// Per-token sustained requests per second.
    pub rate_per_sec: f64,
    /// Time allowed for TLS handshakes and request headers.
    pub header_timeout: Duration,
}

impl Default for HttpAdapterConfig {
    fn default() -> Self {
        HttpAdapterConfig {
            bind: SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_ADAPTER_PORT)),
            tls: None,
            allowed_origins: vec![],
            allowed_hosts: vec![],
            public_url: None,
            session: SessionDefaults::default(),
            a2a: None,
            ag_ui: None,
            mcp: None,
            max_body_bytes: 1024 * 1024,
            max_connections: 64,
            rate_burst: 60,
            rate_per_sec: 20.0,
            header_timeout: Duration::from_secs(10),
        }
    }
}

impl std::fmt::Debug for HttpAdapterConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpAdapterConfig")
            .field("bind", &self.bind)
            .field("tls", &self.tls.is_some())
            .field("a2a", &self.a2a)
            .field("ag_ui", &self.ag_ui)
            .field("mcp", &self.mcp)
            .finish_non_exhaustive()
    }
}

pub(crate) type Body = UnsyncBoxBody<Bytes, Infallible>;
pub(crate) type Resp = Response<Body>;

/// Shared state of a running server.
pub(crate) struct HttpState {
    pub engine: Engine,
    pub issuer: Arc<TokenIssuer>,
    pub cfg: HttpAdapterConfig,
    pub base_url: String,
    pub local_addr: SocketAddr,
    limiter: RateLimiter,
    pub a2a: a2a::A2aState,
    pub ag_ui: ag_ui::AgUiState,
    mcp: Option<McpServer>,
}

/// The token of a caller who goes on receiving after the request was checked.
#[derive(Clone)]
pub(crate) struct Access {
    issuer: Arc<TokenIssuer>,
    token: TokenInfo,
}

impl Access {
    /// Neither revoked nor expired.
    pub fn live(&self) -> bool {
        self.issuer.check_live(&self.token).is_ok()
    }

    /// Returns soon after the token is revoked or expires.
    pub async fn ended(&self) {
        while self.live() {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

impl HttpState {
    /// For what is sent to this caller later.
    pub fn access(&self, token: &TokenInfo) -> Access {
        Access { issuer: self.issuer.clone(), token: token.clone() }
    }

    /// A client context acting with the token's identity.
    pub fn ctx(&self, token: &TokenInfo) -> (ClientCtx, mpsc::UnboundedReceiver<Notification>) {
        let (ctx, rx) = new_ctx(token.owner.clone(), token.scopes.clone(), token.sessions.clone(), token.agent.clone());
        (self.engine.bound(&ctx).into_owned(), rx)
    }
}

/// A bound, not yet running, adapter server.
pub struct AdapterHttpServer {
    listener: TcpListener,
    state: Arc<HttpState>,
    tls: Option<TlsAcceptor>,
    conns: Arc<Semaphore>,
}

impl AdapterHttpServer {
    /// Bind. Refuses a non-loopback address unless `cfg.tls` is set.
    pub async fn bind(engine: Engine, issuer: Arc<TokenIssuer>, cfg: HttpAdapterConfig) -> Result<Self, ServeError> {
        if !cfg.bind.ip().is_loopback() && cfg.tls.is_none() {
            return Err(ServeError::NonLoopbackWithoutTls(cfg.bind));
        }
        let listener = TcpListener::bind(cfg.bind).await?;
        let local_addr = listener.local_addr()?;
        let scheme = if cfg.tls.is_some() { "https" } else { "http" };
        let base_url = cfg
            .public_url
            .clone()
            .map(|u| u.trim_end_matches('/').to_string())
            .unwrap_or_else(|| format!("{scheme}://{local_addr}"));
        let tls = cfg.tls.clone().map(TlsAcceptor::from);
        let conns = Arc::new(Semaphore::new(cfg.max_connections.max(1)));
        let state = Arc::new(HttpState {
            engine,
            issuer,
            limiter: RateLimiter::new(cfg.rate_burst.max(1), cfg.rate_per_sec),
            a2a: a2a::A2aState::default(),
            ag_ui: ag_ui::AgUiState::default(),
            mcp: cfg.mcp.clone().map(McpServer::new),
            cfg,
            base_url,
            local_addr,
        });
        Ok(AdapterHttpServer { listener, state, tls, conns })
    }

    /// The bound address (useful with port 0).
    pub fn local_addr(&self) -> SocketAddr {
        self.state.local_addr
    }

    /// The base URL clients use.
    pub fn base_url(&self) -> &str {
        &self.state.base_url
    }

    /// Serve until the process ends.
    pub async fn serve(self) {
        self.serve_until(std::future::pending()).await
    }

    /// Serve until `shutdown` completes.
    pub async fn serve_until(self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        loop {
            let (stream, _peer) = tokio::select! {
                _ = &mut shutdown => break,
                r = self.listener.accept() => match r {
                    Ok(x) => x,
                    Err(e) => {
                        tracing::warn!(error = %e, "accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                },
            };
            let Ok(permit) = self.conns.clone().try_acquire_owned() else {
                drop(stream);
                continue;
            };
            let state = self.state.clone();
            let tls = self.tls.clone();
            tokio::spawn(async move {
                let _permit = permit;
                match tls {
                    Some(acceptor) => {
                        match tokio::time::timeout(state.cfg.header_timeout, acceptor.accept(stream)).await {
                            Ok(Ok(s)) => serve_conn(s, state).await,
                            _ => tracing::debug!("TLS handshake failed"),
                        }
                    }
                    None => serve_conn(stream, state).await,
                }
            });
        }
    }
}

/// Bind and serve the A2A adapter (plus AG-UI if `cfg.ag_ui` is set).
pub async fn serve_a2a(engine: Engine, issuer: Arc<TokenIssuer>, mut cfg: HttpAdapterConfig) -> Result<(), ServeError> {
    if cfg.a2a.is_none() {
        cfg.a2a = Some(A2aOptions::default());
    }
    AdapterHttpServer::bind(engine, issuer, cfg).await?.serve().await;
    Ok(())
}

/// Bind and serve the AG-UI adapter (plus A2A if `cfg.a2a` is set).
pub async fn serve_ag_ui(engine: Engine, issuer: Arc<TokenIssuer>, mut cfg: HttpAdapterConfig) -> Result<(), ServeError> {
    if cfg.ag_ui.is_none() {
        cfg.ag_ui = Some(AgUiOptions::default());
    }
    AdapterHttpServer::bind(engine, issuer, cfg).await?.serve().await;
    Ok(())
}

async fn serve_conn<S>(io: S, state: Arc<HttpState>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let st = state.clone();
    let svc = hyper::service::service_fn(move |req| {
        let st = st.clone();
        async move { Ok::<_, Infallible>(handle(st, req).await) }
    });
    let r = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(state.cfg.header_timeout)
        .serve_connection(TokioIo::new(io), svc)
        .await;
    if let Err(e) = r {
        tracing::debug!(error = %e, "HTTP connection ended with an error");
    }
}

pub(crate) fn json_response(status: u16, v: &Value) -> Resp {
    let mut r = Response::new(Full::new(Bytes::from(v.to_string())).boxed_unsync());
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    r
}

/// The agent card, which others keep for a while and then ask whether it is still the same. With a token it is for one of them.
fn card(v: &Value, had: Option<&str>, public: bool) -> Resp {
    let tag = format!("\"{}\"", &stewpot_core::ids::sha256_hex(v.to_string().as_bytes())[..32]);
    let same = had.is_some_and(|h| h.split(',').any(|h| h.trim().trim_start_matches("W/") == tag));
    let mut r = json_response(200, v);
    if same {
        // hyper sends no body with this.
        *r.status_mut() = StatusCode::NOT_MODIFIED;
        r.headers_mut().remove(header::CONTENT_TYPE);
    }
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(if public { "public, max-age=300" } else { "private, max-age=300" }));
    r.headers_mut().extend(HeaderValue::from_str(&tag).ok().map(|t| (header::ETAG, t)));
    r
}

pub(crate) fn error_response(status: u16, message: &str) -> Resp {
    json_response(status, &json!({"error": message}))
}

/// A server-sent events response fed by `rx`. Each item is one complete frame.
pub(crate) fn sse_response(rx: mpsc::Receiver<Bytes>, access: Access) -> Resp {
    let stream = futures::stream::unfold((rx, access), |(mut rx, access)| async move {
        let next = tokio::select! {
            biased;
            _ = access.ended() => None,
            b = rx.recv() => b.filter(|_| access.live()),
        };
        next.map(|b| (Ok::<_, Infallible>(Frame::data(b)), (rx, access)))
    });
    let mut r = Response::new(StreamBody::new(stream).boxed_unsync());
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

/// One SSE frame carrying a JSON value.
pub(crate) fn sse_frame(v: &Value) -> Bytes {
    Bytes::from(format!("data: {v}\n\n"))
}

fn header_str(req: &Request<Incoming>, name: header::HeaderName) -> Option<&str> {
    req.headers().get(name).and_then(|v| v.to_str().ok())
}

fn bearer(req: &Request<Incoming>) -> Option<&str> {
    let v = header_str(req, header::AUTHORIZATION)?.trim();
    let (scheme, token) = v.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

fn unauthorized(msg: &str) -> Resp {
    let mut r = error_response(401, msg);
    r.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    r
}

async fn handle(state: Arc<HttpState>, req: Request<Incoming>) -> Resp {
    // CSEC-5: Host (DNS rebinding) and Origin (cross-site) checks.
    if check_host_with(header_str(&req, header::HOST), state.local_addr, &state.cfg.allowed_hosts).is_err() {
        return error_response(403, "host not allowed");
    }
    let origin = header_str(&req, header::ORIGIN).map(String::from);
    if check_origin(origin.as_deref(), &state.cfg.allowed_origins).is_err() {
        return error_response(403, "origin not allowed");
    }
    let mut resp = route(&state, req).await;
    if let Some(o) = origin.and_then(|o| HeaderValue::from_str(&o).ok()) {
        let h = resp.headers_mut();
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, o);
        h.insert(header::VARY, HeaderValue::from_static("Origin"));
    }
    resp
}

async fn route(state: &Arc<HttpState>, req: Request<Incoming>) -> Resp {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    if method == Method::OPTIONS {
        let mut r = Response::new(Full::new(Bytes::new()).boxed_unsync());
        *r.status_mut() = StatusCode::NO_CONTENT;
        let h = r.headers_mut();
        h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST, OPTIONS"));
        h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("authorization, content-type, accept"));
        h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
        return r;
    }

    enum Target {
        Card,
        A2a,
        AgUiRun,
        AgUiApproval,
        Mcp,
    }
    let a2a = state.cfg.a2a.as_ref();
    let agui = state.cfg.ag_ui.as_ref();
    let mcp = state.mcp.as_ref();
    let target = match (&method, path.as_str()) {
        (&Method::GET, a2a::AGENT_CARD_PATH | a2a::LEGACY_AGENT_CARD_PATH) if a2a.is_some() => Target::Card,
        (&Method::POST, p) if a2a.is_some_and(|o| o.path == p) => Target::A2a,
        (&Method::POST, p) if agui.is_some_and(|o| o.path == p) => Target::AgUiRun,
        (&Method::POST, p) if agui.is_some_and(|o| format!("{}/approval", o.path) == p) => Target::AgUiApproval,
        (&Method::POST, p) if mcp.is_some_and(|m| m.options().path == p) => Target::Mcp,
        // Streams of older revisions, and their sessions, which this server does not have.
        (_, p) if mcp.is_some_and(|m| m.options().path == p) => return error_response(405, "only POST is served here"),
        _ => return error_response(404, "not found"),
    };

    let public_card = matches!(target, Target::Card) && a2a.is_some_and(|o| o.public_agent_card);
    let token = if public_card {
        None
    } else {
        let Some(t) = bearer(&req) else { return unauthorized("missing bearer token") };
        match state.issuer.verify(t) {
            Ok(info) => Some(info),
            Err(e) => {
                tracing::debug!(error = %e, "adapter request with an invalid token");
                return unauthorized("invalid token");
            }
        }
    };
    if let Some(t) = &token {
        if state.limiter.check(&t.id).is_err() {
            // Clients of these protocols read an error of JSON-RPC, and take a text for a broken server.
            let mut r = match target {
                Target::A2a | Target::Mcp => json_response(429, &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32000, "message": "too many requests; try again in a second"}})),
                _ => error_response(429, "rate limit exceeded"),
            };
            r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            return r;
        }
    }
    if matches!(target, Target::Card) {
        return card(&a2a::agent_card(state), header_str(&req, header::IF_NONE_MATCH), public_card);
    }
    let Some(token) = token else { return unauthorized("missing bearer token") };
    let a2a_version = req.headers().get("a2a-version").and_then(|v| v.to_str().ok()).map(String::from);
    let text = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok()).map(String::from);
    let mcp_headers = mcp_server::HttpHeaders { version: text("mcp-protocol-version"), method: text("mcp-method"), name: text("mcp-name") };
    // What is not a number counts as deep.
    let depth = req.headers().get(mcp_server::DEPTH_HEADER).map_or(0, |v| v.to_str().ok().and_then(|v| v.trim().parse().ok()).unwrap_or(usize::MAX / 2));
    let body = match Limited::new(req.into_body(), state.cfg.max_body_bytes).collect().await {
        Ok(b) => b.to_bytes(),
        Err(_) => return error_response(413, "request body too large or unreadable"),
    };
    match target {
        Target::A2a => a2a::handle_rpc(state, &token, a2a_version.as_deref(), depth, &body).await,
        Target::AgUiRun => ag_ui::handle_run(state, &token, &body).await,
        Target::AgUiApproval => ag_ui::handle_approval(state, &token, &body).await,
        Target::Mcp => handle_mcp(state, &token, &mcp_headers, depth, &body).await,
        Target::Card => error_response(404, "not found"),
    }
}

async fn handle_mcp(state: &HttpState, token: &TokenInfo, headers: &mcp_server::HttpHeaders, depth: usize, body: &[u8]) -> Resp {
    let Some(server) = &state.mcp else { return error_response(404, "not found") };
    let scopes = mcp_server::scopes_of(&token.scopes);
    let mut cut = token.clone();
    cut.scopes = scopes.clone();
    // The operator chose the mode of new sessions; a token still needs the scope for a looser one.
    if server.options().mode.is_some() && stewpot_protocol::grants(&token.scopes, Scope::ChangeMode) {
        cut.scopes.push(Scope::ChangeMode);
    }
    let (ctx, _rx) = state.ctx(&cut);
    let calls = mcp_server::EngineCalls(state.engine.clone(), ctx);
    match server.answer_http(&mcp_server::Caller { calls: &calls, scopes: &scopes, depth }, headers, body).await {
        Some(r) => json_response(r.status, &r.body),
        None => {
            let mut r = Response::new(Full::new(Bytes::new()).boxed_unsync());
            *r.status_mut() = StatusCode::ACCEPTED;
            r
        }
    }
}

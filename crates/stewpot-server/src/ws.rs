//! The WebSocket transport (PROTO-2, PROTO-12, CSEC-2 to CSEC-5).
//!
//! - Binds `127.0.0.1` by default and refuses a non-loopback address unless a TLS
//!   configuration is given (CSEC-3, CSEC-4).
//! - There is no unauthenticated mode: a [`TokenIssuer`] is required, and a
//!   connection without a verified token can only call `initialize` with one.
//! - The upgrade request's Host and Origin headers are checked (CSEC-5); a failure
//!   is answered with 403 before any WebSocket traffic.
//! - A token can be presented as `Authorization: Bearer <token>`, as the
//!   subprotocol `stewpot.bearer.<token>` (browsers cannot set headers; offer
//!   `stewpot.v1` alongside it, which the server selects, so the token is never
//!   echoed back), or in `initialize` params as `token`. An invalid token at the
//!   upgrade is answered with 401.

use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, StreamExt};
use stewpot_auth::{check_host_with, check_origin, TokenInfo, TokenIssuer};
use stewpot_core::Engine;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio_rustls::rustls::ServerConfig as TlsServerConfig;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse, Request as HttpRequest, Response as HttpResponse,
};
use tokio_tungstenite::tungstenite::http::{header, HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::conn::{run_connection_with, AuthMode, ConnConfig, FrameReader, FrameWriter, Inbound};

/// Default WebSocket port.
pub const DEFAULT_WS_PORT: u16 = 7341;
/// Subprotocol the server selects when offered.
pub const SUBPROTOCOL: &str = "stewpot.v1";
/// Prefix of the subprotocol that carries a bearer token.
pub const BEARER_SUBPROTOCOL_PREFIX: &str = "stewpot.bearer.";

/// WebSocket server configuration.
#[derive(Clone)]
pub struct WsConfig {
    /// Address to bind. Default `127.0.0.1:7341`.
    pub bind: SocketAddr,
    /// TLS configuration. Required for any non-loopback bind (CSEC-4).
    pub tls: Option<Arc<TlsServerConfig>>,
    /// Browser origins allowed to connect (`scheme://host[:port]`). Requests with no
    /// Origin header (non-browser clients) are always allowed.
    pub allowed_origins: Vec<String>,
    /// Extra host names accepted in the Host header, besides the loopback names
    /// (loopback binds) or the bound IP literal.
    pub allowed_hosts: Vec<String>,
    /// Per-connection limits.
    pub conn: ConnConfig,
    /// Concurrent connections; further ones are dropped.
    pub max_connections: usize,
    /// Time allowed for the TLS and WebSocket handshakes.
    pub handshake_timeout: Duration,
}

impl Default for WsConfig {
    fn default() -> Self {
        WsConfig {
            bind: SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_WS_PORT)),
            tls: None,
            allowed_origins: vec![],
            allowed_hosts: vec![],
            conn: ConnConfig::default(),
            max_connections: 64,
            handshake_timeout: Duration::from_secs(10),
        }
    }
}

impl std::fmt::Debug for WsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsConfig")
            .field("bind", &self.bind)
            .field("tls", &self.tls.is_some())
            .field("allowed_origins", &self.allowed_origins)
            .field("allowed_hosts", &self.allowed_hosts)
            .field("max_connections", &self.max_connections)
            .finish_non_exhaustive()
    }
}

/// Errors starting a server.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The web app's address cannot be used.
    #[error("{0}")]
    WebUrl(String),
    /// A non-loopback address without TLS (CSEC-4).
    #[error("refusing to bind non-loopback address {0} without TLS")]
    NonLoopbackWithoutTls(SocketAddr),
    /// Binding failed.
    #[error("bind failed: {0}")]
    Io(#[from] io::Error),
}

/// A bound, not yet running, WebSocket server.
pub struct WsServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    engine: Engine,
    issuer: Arc<TokenIssuer>,
    cfg: Arc<WsConfig>,
    tls: Option<TlsAcceptor>,
}

impl WsServer {
    /// Bind. Refuses a non-loopback address unless `cfg.tls` is set.
    pub async fn bind(
        engine: Engine,
        issuer: Arc<TokenIssuer>,
        cfg: WsConfig,
    ) -> Result<Self, ServeError> {
        if !cfg.bind.ip().is_loopback() && cfg.tls.is_none() {
            return Err(ServeError::NonLoopbackWithoutTls(cfg.bind));
        }
        let listener = TcpListener::bind(cfg.bind).await?;
        let local_addr = listener.local_addr()?;
        let tls = cfg.tls.clone().map(TlsAcceptor::from);
        Ok(WsServer {
            listener,
            local_addr,
            engine,
            issuer,
            cfg: Arc::new(cfg),
            tls,
        })
    }

    /// The bound address (useful with port 0).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Accept connections forever.
    pub async fn run(self) {
        self.run_until(std::future::pending()).await
    }

    /// Accept connections until `shutdown` completes. Open connections continue.
    pub async fn run_until(self, shutdown: impl Future<Output = ()>) {
        let slots = Arc::new(Semaphore::new(self.cfg.max_connections.max(1)));
        tracing::info!(addr = %self.local_addr, tls = self.tls.is_some(), "WebSocket server listening");
        tokio::pin!(shutdown);
        loop {
            let (stream, peer) = tokio::select! {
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
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                tracing::warn!(%peer, "connection limit reached; dropping connection");
                continue;
            };
            let engine = self.engine.clone();
            let issuer = self.issuer.clone();
            let cfg = self.cfg.clone();
            let tls = self.tls.clone();
            let bound = self.local_addr;
            tokio::spawn(async move {
                handle_tcp(stream, peer, bound, engine, issuer, cfg, tls).await;
                drop(permit);
            });
        }
    }
}

/// Bind and serve WebSocket clients forever.
pub async fn serve_ws(
    engine: Engine,
    issuer: Arc<TokenIssuer>,
    cfg: WsConfig,
) -> Result<(), ServeError> {
    WsServer::bind(engine, issuer, cfg).await?.run().await;
    Ok(())
}

async fn handle_tcp(
    stream: TcpStream,
    peer: SocketAddr,
    bound: SocketAddr,
    engine: Engine,
    issuer: Arc<TokenIssuer>,
    cfg: Arc<WsConfig>,
    tls: Option<TlsAcceptor>,
) {
    let _ = stream.set_nodelay(true);
    match tls {
        Some(acceptor) => {
            match tokio::time::timeout(cfg.handshake_timeout, acceptor.accept(stream)).await {
                Ok(Ok(s)) => handle_stream(s, peer, bound, engine, issuer, cfg).await,
                _ => tracing::debug!(%peer, "TLS handshake failed"),
            }
        }
        None => handle_stream(stream, peer, bound, engine, issuer, cfg).await,
    }
}

fn reject(status: StatusCode, msg: &str) -> ErrorResponse {
    let mut r = ErrorResponse::new(Some(msg.to_string()));
    *r.status_mut() = status;
    r
}

/// Extract a bearer token from the upgrade request, and whether `stewpot.v1` was offered.
fn token_from_request(req: &HttpRequest) -> Result<(Option<String>, bool), ErrorResponse> {
    let mut token = None;
    let mut auth_headers = req.headers().get_all(header::AUTHORIZATION).iter();
    if let Some(v) = auth_headers.next() {
        if auth_headers.next().is_some() {
            return Err(reject(
                StatusCode::BAD_REQUEST,
                "multiple Authorization headers",
            ));
        }
        let v = v
            .to_str()
            .map_err(|_| reject(StatusCode::UNAUTHORIZED, "unauthorized"))?;
        let (scheme, t) = v
            .trim()
            .split_once(' ')
            .ok_or_else(|| reject(StatusCode::UNAUTHORIZED, "unauthorized"))?;
        if !scheme.eq_ignore_ascii_case("bearer") {
            return Err(reject(StatusCode::UNAUTHORIZED, "unauthorized"));
        }
        token = Some(t.trim().to_string());
    }
    let mut offered_v1 = false;
    for v in req.headers().get_all(header::SEC_WEBSOCKET_PROTOCOL) {
        let v = v
            .to_str()
            .map_err(|_| reject(StatusCode::BAD_REQUEST, "bad subprotocol"))?;
        for p in v.split(',').map(str::trim) {
            if p == SUBPROTOCOL {
                offered_v1 = true;
            } else if let Some(t) = p.strip_prefix(BEARER_SUBPROTOCOL_PREFIX) {
                if token.is_none() {
                    token = Some(t.to_string());
                }
            }
        }
    }
    Ok((token, offered_v1))
}

async fn handle_stream<S>(
    stream: S,
    peer: SocketAddr,
    bound: SocketAddr,
    engine: Engine,
    issuer: Arc<TokenIssuer>,
    cfg: Arc<WsConfig>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut preauth: Option<TokenInfo> = None;
    let callback =
        |req: &HttpRequest, mut resp: HttpResponse| -> Result<HttpResponse, ErrorResponse> {
            let mut hosts = req.headers().get_all(header::HOST).iter();
            let host = hosts.next().and_then(|v| v.to_str().ok());
            if hosts.next().is_some() || check_host_with(host, bound, &cfg.allowed_hosts).is_err() {
                return Err(reject(StatusCode::FORBIDDEN, "forbidden"));
            }
            let mut origins = req.headers().get_all(header::ORIGIN).iter();
            let origin = match origins.next() {
                Some(v) => Some(
                    v.to_str()
                        .map_err(|_| reject(StatusCode::FORBIDDEN, "forbidden"))?,
                ),
                None => None,
            };
            if origins.next().is_some() || check_origin(origin, &cfg.allowed_origins).is_err() {
                return Err(reject(StatusCode::FORBIDDEN, "forbidden"));
            }
            let (token, offered_v1) = token_from_request(req)?;
            if let Some(t) = token {
                match issuer.verify(&t) {
                    Ok(info) => preauth = Some(info),
                    Err(e) if e.is_credential_error() => {
                        return Err(reject(StatusCode::UNAUTHORIZED, "unauthorized"))
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "token verification unavailable");
                        return Err(reject(StatusCode::INTERNAL_SERVER_ERROR, "internal error"));
                    }
                }
            }
            if offered_v1 {
                resp.headers_mut().insert(
                    header::SEC_WEBSOCKET_PROTOCOL,
                    HeaderValue::from_static(SUBPROTOCOL),
                );
            }
            Ok(resp)
        };
    let limits = Some(socket_limits(&cfg.conn));
    let handshake = tokio_tungstenite::accept_hdr_async_with_config(stream, callback, limits);
    let ws = match tokio::time::timeout(cfg.handshake_timeout, handshake).await {
        Ok(Ok(ws)) => ws,
        Ok(Err(e)) => {
            tracing::debug!(%peer, error = %e, "WebSocket upgrade refused");
            return;
        }
        Err(_) => {
            tracing::debug!(%peer, "WebSocket handshake timed out");
            return;
        }
    };
    let auth = AuthMode::Token { issuer, preauth };
    serve_accepted(engine, ws, auth, cfg.conn.clone()).await;
}

pub(crate) fn socket_limits(conn: &ConnConfig) -> WebSocketConfig {
    let mut c = WebSocketConfig::default();
    // Slightly above the protocol limit so borderline frames get a JSON-RPC error
    // from the connection loop instead of a dropped connection.
    let max = conn.limits.max_bytes.saturating_add(64 * 1024);
    c.max_message_size = Some(max);
    c.max_frame_size = Some(max);
    c
}

/// Run the connection loop on an accepted WebSocket.
pub(crate) async fn serve_accepted<S>(
    engine: Engine,
    ws: WebSocketStream<S>,
    auth: AuthMode,
    conn: ConnConfig,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (sink, stream) = ws.split();
    let ended = Arc::new(AtomicBool::new(false));
    let watch = match &auth {
        AuthMode::Token {
            issuer,
            preauth: Some(info),
        } => Some(Watch {
            issuer: issuer.clone(),
            info: info.clone(),
            tick: tokio::time::interval(WATCH_EVERY),
            ended: ended.clone(),
        }),
        _ => None,
    };
    let reader = WsReader {
        inner: stream,
        watch,
    };
    run_connection_with(engine, reader, WsWriter { inner: sink, ended }, auth, conn).await;
}

const WATCH_EVERY: Duration = Duration::from_secs(1);

/// Ends a connection soon after its token is revoked or expires, also when the client only
/// listens and sends nothing.
struct Watch {
    issuer: Arc<TokenIssuer>,
    info: TokenInfo,
    tick: tokio::time::Interval,
    ended: Arc<AtomicBool>,
}

/// Receiving half of a WebSocket connection.
pub struct WsReader<S> {
    inner: SplitStream<WebSocketStream<S>>,
    watch: Option<Watch>,
}

#[async_trait]
impl<S: AsyncRead + AsyncWrite + Unpin + Send> FrameReader for WsReader<S> {
    async fn next_frame(&mut self) -> Option<Inbound> {
        loop {
            let next = match &mut self.watch {
                None => self.inner.next().await,
                Some(w) => tokio::select! {
                    m = self.inner.next() => m,
                    _ = w.tick.tick() => {
                        if w.issuer.check_live(&w.info).is_err() {
                            w.ended.store(true, Ordering::SeqCst);
                            return None;
                        }
                        continue;
                    }
                },
            };
            match next? {
                Ok(Message::Text(t)) => return Some(Inbound::Text(t)),
                Ok(Message::Binary(b)) => {
                    return Some(match String::from_utf8(b) {
                        Ok(s) => Inbound::Text(s),
                        Err(_) => Inbound::NotUtf8,
                    })
                }
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => continue,
                Ok(Message::Close(_)) | Err(_) => return None,
            }
        }
    }
}

/// Sending half of a WebSocket connection.
pub struct WsWriter<S> {
    inner: SplitSink<WebSocketStream<S>, Message>,
    ended: Arc<AtomicBool>,
}

#[async_trait]
impl<S: AsyncRead + AsyncWrite + Unpin + Send> FrameWriter for WsWriter<S> {
    async fn send_frame(&mut self, text: String) -> io::Result<()> {
        if self.ended.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.inner
            .send(Message::Text(text))
            .await
            .map_err(io::Error::other)
    }

    async fn close(&mut self) -> io::Result<()> {
        self.inner.close().await.map_err(io::Error::other)
    }
}

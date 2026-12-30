//! The transport-independent connection loop.
//!
//! Each inbound frame goes through: size/depth limits and parsing
//! ([`parse_request`]) → per-connection rate limit → authentication state (only
//! `initialize` before the client is authenticated) → [`Engine::handle`], which
//! checks the method's scope → response. Requests run concurrently, so a long call
//! does not block `approval/respond`. Engine notifications are interleaved with
//! responses on the same writer.

use std::io;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use futures::FutureExt;
use serde_json::Value;
use stewpot_auth::{AuthError, TokenBucket, TokenInfo, TokenIssuer};
use stewpot_core::{ClientCtx, Engine};
use stewpot_protocol::limits::{json_depth, parse_request, Limits};
use stewpot_protocol::{
    ErrorCode, InitializeParams, Notification, Request, RequestId, Response, RpcError, Scope,
    SessionId,
};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// Requests that may wait for a place while later ones are read, and how large one of them may be. Any other holds up the
/// reading, so that a client cannot fill the memory.
const WAITING: usize = 256;
const SMALL: usize = 64 * 1024;
/// How often it is looked whether the token of a connection still counts, also when the client only listens.
const WATCH_EVERY: Duration = Duration::from_secs(1);
/// Events that may wait for a client before it gets the history of another session.
const BACKLOG: usize = 10_000;

/// One inbound frame as delivered by a transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inbound {
    /// A complete text frame (one line for stdio, one message for WebSocket).
    Text(String),
    /// A frame larger than the size limit. Its content was discarded unread.
    TooLarge,
    /// A frame that is not valid UTF-8.
    NotUtf8,
}

/// The receiving half of a transport.
#[async_trait]
pub trait FrameReader: Send {
    /// The next frame, or `None` when the peer closed the connection or the
    /// transport failed.
    async fn next_frame(&mut self) -> Option<Inbound>;
}

/// The sending half of a transport.
#[async_trait]
pub trait FrameWriter: Send {
    /// Send one text frame.
    async fn send_frame(&mut self, text: String) -> io::Result<()>;
    /// Close the transport after the last frame.
    async fn close(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Newline-delimited frames over any byte stream. Lines longer than the limit are
/// discarded as they arrive, never buffered whole.
pub struct LineReader<R> {
    inner: BufReader<R>,
    max_bytes: usize,
}

impl<R: AsyncRead + Unpin + Send> LineReader<R> {
    /// Read lines of at most `max_bytes` bytes from `inner`.
    pub fn new(inner: R, max_bytes: usize) -> Self {
        LineReader {
            inner: BufReader::new(inner),
            max_bytes,
        }
    }
}

#[async_trait]
impl<R: AsyncRead + Unpin + Send> FrameReader for LineReader<R> {
    async fn next_frame(&mut self) -> Option<Inbound> {
        let mut line: Vec<u8> = Vec::new();
        let mut too_large = false;
        loop {
            let (consumed, done) = {
                let avail = match self.inner.fill_buf().await {
                    Ok(b) => b,
                    Err(_) => return None,
                };
                if avail.is_empty() {
                    // EOF: deliver a final unterminated line, if any.
                    if line.is_empty() && !too_large {
                        return None;
                    }
                    (0, true)
                } else {
                    let (chunk, consumed, done) = match avail.iter().position(|b| *b == b'\n') {
                        Some(pos) => (&avail[..pos], pos + 1, true),
                        None => (avail, avail.len(), false),
                    };
                    if !too_large {
                        if line.len() + chunk.len() > self.max_bytes {
                            too_large = true;
                            line = Vec::new();
                        } else {
                            line.extend_from_slice(chunk);
                        }
                    }
                    (consumed, done)
                }
            };
            self.inner.consume(consumed);
            if !done {
                continue;
            }
            if too_large {
                return Some(Inbound::TooLarge);
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.iter().all(|b| b.is_ascii_whitespace()) {
                if consumed == 0 {
                    return None;
                }
                line.clear();
                continue;
            }
            return Some(match String::from_utf8(line) {
                Ok(s) => Inbound::Text(s),
                Err(_) => Inbound::NotUtf8,
            });
        }
    }
}

/// Newline-delimited frames to any byte sink.
pub struct LineWriter<W> {
    inner: W,
}

impl<W: AsyncWrite + Unpin + Send> LineWriter<W> {
    /// Write lines to `inner`.
    pub fn new(inner: W) -> Self {
        LineWriter { inner }
    }
}

#[async_trait]
impl<W: AsyncWrite + Unpin + Send> FrameWriter for LineWriter<W> {
    async fn send_frame(&mut self, mut text: String) -> io::Result<()> {
        text.push('\n');
        self.inner.write_all(text.as_bytes()).await?;
        self.inner.flush().await
    }

    async fn close(&mut self) -> io::Result<()> {
        self.inner.shutdown().await
    }
}

/// Who a pre-trusted client is.
#[derive(Clone, Debug)]
pub struct Identity {
    /// Owner.
    pub owner: String,
    /// Scopes.
    pub scopes: Vec<Scope>,
    /// Session binding; `None` means every session of the owner.
    pub sessions: Option<Vec<SessionId>>,
    /// Named agent it is bound to, if any.
    pub agent: Option<String>,
}

/// How a connection authenticates.
#[derive(Clone, Debug)]
pub enum AuthMode {
    /// The transport itself authenticates the peer (stdio: the spawning process,
    /// CSEC-2). The client still has to call `initialize` first.
    Trusted(Identity),
    /// Bearer tokens. `preauth` holds the claims of a token already verified at the
    /// transport level (the WebSocket upgrade); otherwise `initialize` must carry
    /// `params.token`.
    Token {
        /// Verifies tokens and checks revocation.
        issuer: Arc<TokenIssuer>,
        /// A token verified before the connection loop started.
        preauth: Option<TokenInfo>,
    },
}

/// Per-connection limits.
#[derive(Clone, Debug)]
pub struct ConnConfig {
    /// Message size and nesting limits.
    pub limits: Limits,
    /// Burst size of the per-connection rate limit.
    pub rate_burst: u32,
    /// Sustained requests per second.
    pub rate_per_sec: f64,
    /// Requests handled at once; further frames wait (backpressure).
    pub max_in_flight: usize,
    /// Failed `initialize` authentications before the connection is closed.
    pub max_auth_failures: u32,
    /// How long in-flight requests may finish after the peer stops sending.
    pub drain_timeout: Duration,
    /// How long a client that needs a token may take to sign in.
    pub sign_in_timeout: Duration,
    /// How long such a client may take to accept one message. What waits for it fills the memory.
    pub write_timeout: Duration,
}

impl Default for ConnConfig {
    fn default() -> Self {
        ConnConfig {
            limits: Limits::default(),
            rate_burst: 200,
            rate_per_sec: 100.0,
            max_in_flight: 64,
            max_auth_failures: 3,
            drain_timeout: Duration::from_secs(30),
            sign_in_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(60),
        }
    }
}

/// A new client connection ID: `c_<uuid v7>`.
pub fn new_client_id() -> String {
    format!("c_{}", uuid::Uuid::now_v7())
}

enum State {
    Unauthenticated {
        failures: u32,
    },
    Ready {
        ctx: Arc<ClientCtx>,
        token: Option<TokenInfo>,
    },
}

/// Run a connection with default limits until the peer disconnects.
pub async fn run_connection<R, W>(engine: Engine, reader: R, writer: W, auth: AuthMode)
where
    R: FrameReader,
    W: FrameWriter + 'static,
{
    run_connection_with(engine, reader, writer, auth, ConnConfig::default()).await
}

/// Serve newline-delimited JSON-RPC on a byte stream pair (stdio, pipes, tests).
pub async fn run_lines<R, W>(engine: Engine, reader: R, writer: W, auth: AuthMode, cfg: ConnConfig)
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let max = cfg.limits.max_bytes;
    run_connection_with(
        engine,
        LineReader::new(reader, max),
        LineWriter::new(writer),
        auth,
        cfg,
    )
    .await
}

/// Run a connection until the peer disconnects, then call [`Engine::disconnect`].
pub async fn run_connection_with<R, W>(
    engine: Engine,
    mut reader: R,
    writer: W,
    auth: AuthMode,
    cfg: ConnConfig,
) where
    R: FrameReader,
    W: FrameWriter + 'static,
{
    let client_id = new_client_id();
    let (out_tx, out_rx) = mpsc::channel::<String>(256);
    let (notif_tx, notif_rx) = mpsc::unbounded_channel::<Notification>();
    let notif_rx = Arc::new(Mutex::new(notif_rx));
    let stop = CancellationToken::new();
    // A program that started this one may be held in a debugger, and is no stranger.
    let patience = matches!(auth, AuthMode::Token { .. }).then_some(cfg.write_timeout);
    let writer_task = tokio::spawn(write_loop(writer, out_rx, notif_rx.clone(), stop.clone(), patience));
    let replays = Arc::new(tokio::sync::Mutex::new(()));
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + WATCH_EVERY, WATCH_EVERY);
    let sign_in_by = tokio::time::Instant::now() + cfg.sign_in_timeout;

    let mut state = State::Unauthenticated { failures: 0 };
    let mut bucket = TokenBucket::new(cfg.rate_burst, cfg.rate_per_sec);
    let in_flight = Arc::new(Semaphore::new(cfg.max_in_flight.max(1)));
    let mut tasks: JoinSet<()> = JoinSet::new();
    tracing::debug!(client_id, "connection opened");

    loop {
        let frame = {
            // Never dropped half way, as part of a line may be read.
            let mut next = std::pin::pin!(reader.next_frame());
            loop {
                let late = matches!((&state, &auth), (State::Unauthenticated { .. }, AuthMode::Token { .. }));
                tokio::select! {
                    f = &mut next => break f,
                    _ = stop.cancelled() => break None,
                    _ = tokio::time::sleep_until(sign_in_by), if late => {
                        tracing::info!(client_id, "closing connection: nobody signed in");
                        break None;
                    }
                    _ = tick.tick() => {
                        let info = match (&state, &auth) {
                            (State::Ready { token, .. }, _) => token.as_ref(),
                            (_, AuthMode::Token { preauth, .. }) => preauth.as_ref(),
                            _ => None,
                        };
                        if let (Some(info), AuthMode::Token { issuer, .. }) = (info, &auth) {
                            if issuer.check_live(info).is_err() {
                                tracing::info!(client_id, "closing connection: token no longer valid");
                                stop.cancel();
                                break None;
                            }
                        }
                    }
                }
            }
        };
        let Some(frame) = frame else { break };
        while tasks.try_join_next().is_some() {}
        let text = match frame {
            Inbound::Text(t) => t,
            Inbound::TooLarge => {
                if bucket.try_take().is_ok()
                    && !send(
                        &out_tx,
                        Response::err(
                            None,
                            RpcError::new(ErrorCode::InvalidRequest, "message too large"),
                        ),
                    )
                    .await
                {
                    break;
                }
                continue;
            }
            Inbound::NotUtf8 => {
                if bucket.try_take().is_ok()
                    && !send(
                        &out_tx,
                        Response::err(
                            None,
                            RpcError::new(ErrorCode::ParseError, "message is not UTF-8"),
                        ),
                    )
                    .await
                {
                    break;
                }
                continue;
            }
        };
        let req = match parse_request(&text, &cfg.limits) {
            Ok(r) => r,
            Err(e) => {
                if bucket.try_take().is_ok()
                    && !send(&out_tx, Response::err(salvage_id(&text, &cfg.limits), e)).await
                {
                    break;
                }
                continue;
            }
        };
        // What a program was asked for: Stewpot waits for it, perhaps in one of the requests of this very client. A model
        // that is fast sends hundreds of pieces. Read here, they also stay in order.
        let answers = matches!(req.method.as_str(), "program/answer" | "program/stream")
            && matches!(&state, State::Ready { ctx, .. } if ctx.has(Scope::Administer));
        let small = text.len() <= SMALL;
        drop(text);
        if let Err(wait) = if answers { Ok(()) } else { bucket.try_take() } {
            if let Some(id) = req.id {
                let mut e = RpcError::new(ErrorCode::RateLimited, "rate limit exceeded");
                e.data.retry_after_ms =
                    Some(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX).max(1));
                if !send(&out_tx, Response::err(Some(id), e)).await {
                    break;
                }
            }
            continue;
        }

        match &mut state {
            State::Unauthenticated { failures } => {
                if req.method != "initialize" {
                    if let Some(id) = req.id {
                        let e = RpcError::new(ErrorCode::Unauthenticated, "call initialize first");
                        if !send(&out_tx, Response::err(Some(id), e)).await {
                            break;
                        }
                    }
                    continue;
                }
                let Some(id) = req.id.clone() else { continue };
                match initialize(&engine, &auth, &client_id, &notif_tx, req) {
                    Ok((ctx, token, result)) => {
                        tracing::info!(client_id, owner = %ctx.owner, "client authenticated");
                        state = State::Ready { ctx, token };
                        if !send(&out_tx, Response::ok(Some(id), result)).await {
                            break;
                        }
                    }
                    Err(e) => {
                        let fatal = if e.kind() == ErrorCode::Unauthenticated {
                            *failures += 1;
                            tracing::warn!(
                                client_id,
                                failures = *failures,
                                "authentication failed"
                            );
                            *failures >= cfg.max_auth_failures
                        } else {
                            false
                        };
                        if !send(&out_tx, Response::err(Some(id), e)).await || fatal {
                            break;
                        }
                    }
                }
            }
            State::Ready { ctx, token } => {
                if req.method == "initialize" {
                    if let Some(id) = req.id {
                        if !send(
                            &out_tx,
                            Response::err(Some(id), RpcError::conflict("already initialized")),
                        )
                        .await
                        {
                            break;
                        }
                    }
                    continue;
                }
                if let (Some(info), AuthMode::Token { issuer, .. }) = (token.as_ref(), &auth) {
                    if let Err(e) = issuer.check_live(info) {
                        tracing::info!(client_id, reason = %e, "closing connection: token no longer valid");
                        if let Some(id) = req.id {
                            send(&out_tx, Response::err(Some(id), e.to_rpc())).await;
                        }
                        break;
                    }
                }
                if answers {
                    let result = engine.handle(ctx, &req.method, req.params).await;
                    if let Some(id) = req.id {
                        let resp = match result {
                            Ok(v) => Response::ok(Some(id), v),
                            Err(e) => Response::err(Some(id), e),
                        };
                        if !send(&out_tx, resp).await {
                            break;
                        }
                    }
                    continue;
                }
                // Some may wait for their place without holding up what comes after them.
                let permit = if small && tasks.len() < cfg.max_in_flight + WAITING {
                    None
                } else {
                    // The sign-in can end meanwhile, and what the client follows goes on.
                    let place = in_flight.clone().acquire_owned();
                    let mut place = std::pin::pin!(place);
                    let got = loop {
                        tokio::select! {
                            p = &mut place => break p.ok(),
                            _ = stop.cancelled() => break None,
                            _ = tick.tick() => if let (Some(info), AuthMode::Token { issuer, .. }) = (token.as_ref(), &auth) {
                                if issuer.check_live(info).is_err() {
                                    stop.cancel();
                                }
                            },
                        }
                    };
                    let Some(p) = got else { break };
                    Some(p)
                };
                let places = in_flight.clone();
                let engine = engine.clone();
                let ctx = ctx.clone();
                let out_tx = out_tx.clone();
                let (replays, waiting) = (replays.clone(), notif_rx.clone());
                tasks.spawn(async move {
                    let permit = match permit {
                        Some(p) => Ok(p),
                        None => places.acquire_owned().await,
                    };
                    let Request {
                        id, method, params, ..
                    } = req;
                    // Each copies the whole history of a session, so one after the other, and as fast as the client reads.
                    let _one = if method == "events/subscribe" { Some(replays.lock().await) } else { None };
                    if _one.is_some() {
                        has_read(&waiting, BACKLOG).await;
                    }
                    let result = AssertUnwindSafe(engine.handle(&ctx, &method, params))
                        .catch_unwind()
                        .await;
                    let result = result.unwrap_or_else(|_| {
                        tracing::error!(method, "method handler panicked");
                        Err(RpcError::internal("internal error"))
                    });
                    if let Some(id) = id {
                        let resp = match result {
                            Ok(v) => Response::ok(Some(id), v),
                            Err(e) => Response::err(Some(id), e),
                        };
                        send(&out_tx, resp).await;
                    }
                    drop(permit);
                });
            }
        }
    }

    // The peer stopped sending, so it answers nothing more.
    engine.answers_no_more(&client_id);
    // Let in-flight requests finish, then clean up.
    if tokio::time::timeout(cfg.drain_timeout, async {
        while tasks.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        tasks.abort_all();
    }
    engine.disconnect(&client_id);
    drop(state);
    drop(notif_tx);
    drop(out_tx);
    let _ = writer_task.await;
    tracing::debug!(client_id, "connection closed");
}

/// Authenticate an `initialize` request and build the client's context.
fn initialize(
    engine: &Engine,
    auth: &AuthMode,
    client_id: &str,
    notif_tx: &mpsc::UnboundedSender<Notification>,
    req: Request,
) -> Result<(Arc<ClientCtx>, Option<TokenInfo>, Value), RpcError> {
    let params: InitializeParams = serde_json::from_value(req.params)
        .map_err(|_| RpcError::invalid_params("invalid initialize parameters"))?;
    let (identity, token) = match auth {
        AuthMode::Trusted(id) => (id.clone(), None),
        AuthMode::Token { issuer, preauth } => {
            let info = match (preauth, params.token.as_deref()) {
                (Some(info), _) => {
                    issuer.check_live(info).map_err(|e| e.to_rpc())?;
                    info.clone()
                }
                (None, Some(t)) => issuer.verify(t).map_err(|e: AuthError| e.to_rpc())?,
                (None, None) => {
                    return Err(RpcError::new(
                        ErrorCode::Unauthenticated,
                        "a bearer token is required",
                    ))
                }
            };
            let id = Identity {
                owner: info.owner.clone(),
                scopes: info.scopes.clone(),
                sessions: info.sessions.clone(),
                agent: info.agent.clone(),
            };
            (id, Some(info))
        }
    };
    let ctx = ClientCtx {
        client_id: client_id.to_string(),
        owner: identity.owner,
        scopes: identity.scopes,
        sessions: identity.sessions,
        agent: identity.agent,
        capabilities: params.capabilities.clone(),
        outbound: notif_tx.clone(),
    };
    let result = engine.initialize(&ctx, &params)?;
    let value = serde_json::to_value(result).map_err(|_| RpcError::internal("internal error"))?;
    Ok((Arc::new(ctx), token, value))
}

/// Recover the request ID of a frame that parsed as JSON but was not a valid
/// request, so the error can be correlated. Only for frames within limits.
fn salvage_id(text: &str, limits: &Limits) -> Option<RequestId> {
    if text.len() > limits.max_bytes || json_depth(text) > limits.max_depth {
        return None;
    }
    let v: Value = serde_json::from_str(text).ok()?;
    serde_json::from_value(v.get("id")?.clone()).ok()
}

/// As much may wait for a client that reads slowly. A history alone can be long.
const MAX_WAITING: usize = 200_000;

/// Queue a response. Returns false when the writer is gone.
async fn send(out: &mpsc::Sender<String>, resp: Response) -> bool {
    match serde_json::to_string(&resp) {
        Ok(s) => out.send(s).await.is_ok(),
        Err(_) => true,
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wait until the client has read all but `most` of what waits for it. Whoever does not read is cut off meanwhile, and
/// this with it.
async fn has_read(waiting: &Mutex<mpsc::UnboundedReceiver<Notification>>, most: usize) {
    while lock(waiting).len() > most {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Ends, and has the connection end, when the client is gone, too slow, or not wanted any more.
async fn write_loop<W: FrameWriter>(
    mut writer: W,
    mut out_rx: mpsc::Receiver<String>,
    notif_rx: Arc<Mutex<mpsc::UnboundedReceiver<Notification>>>,
    stop: CancellationToken,
    patience: Option<Duration>,
) {
    let mut notif_open = true;
    loop {
        let frame = tokio::select! {
            _ = stop.cancelled() => break,
            r = out_rx.recv() => match r {
                Some(s) => s,
                None => break,
            },
            n = std::future::poll_fn(|cx| lock(&notif_rx).poll_recv(cx)), if notif_open => match n {
                Some(n) => match serde_json::to_string(&n) {
                    Ok(s) => s,
                    Err(_) => continue,
                },
                None => {
                    notif_open = false;
                    continue;
                }
            },
        };
        if patience.is_some() && lock(&notif_rx).len() > MAX_WAITING {
            tracing::info!("closing connection: the client reads too slowly");
            break;
        }
        let late = tokio::time::sleep(patience.unwrap_or_default());
        tokio::select! {
            r = writer.send_frame(frame) => if r.is_err() { break },
            _ = stop.cancelled() => break,
            _ = late, if patience.is_some() => {
                tracing::info!("closing connection: the client does not read");
                break;
            }
        }
    }
    stop.cancel();
    let _ = tokio::time::timeout(patience.unwrap_or(Duration::MAX).min(Duration::from_secs(5)), writer.close()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn frames(input: &[u8], max: usize) -> Vec<Inbound> {
        let mut r = LineReader::new(input, max);
        let mut out = vec![];
        while let Some(f) = r.next_frame().await {
            out.push(f);
        }
        out
    }

    #[tokio::test]
    async fn line_reader_splits_and_limits() {
        let f = frames(b"abc\r\n\n  \nde\nxxxxxxxxxxxx\nok\n\xff\xfe\ntail", 8).await;
        assert_eq!(
            f,
            vec![
                Inbound::Text("abc".into()),
                Inbound::Text("de".into()),
                Inbound::TooLarge,
                Inbound::Text("ok".into()),
                Inbound::NotUtf8,
                Inbound::Text("tail".into()),
            ]
        );
        assert_eq!(frames(b"", 8).await, vec![]);
        assert_eq!(frames(b"\n\n", 8).await, vec![]);
        assert_eq!(frames(b"123456789", 8).await, vec![Inbound::TooLarge]);
        assert_eq!(
            frames(b"12345678", 8).await,
            vec![Inbound::Text("12345678".into())]
        );
    }

    #[test]
    fn salvages_ids_only_when_safe() {
        let l = Limits::default();
        assert_eq!(
            salvage_id(r#"{"id":7,"method":3}"#, &l),
            Some(RequestId::Num(7))
        );
        assert_eq!(
            salvage_id(r#"{"id":"x"}"#, &l),
            Some(RequestId::Str("x".into()))
        );
        assert_eq!(salvage_id(r#"{"id":{"a":1}}"#, &l), None);
        assert_eq!(salvage_id("nope", &l), None);
        let tiny = Limits {
            max_bytes: 4,
            max_depth: 64,
        };
        assert_eq!(salvage_id(r#"{"id":7}"#, &tiny), None);
    }

    struct VecWriter(Arc<std::sync::Mutex<Vec<String>>>);

    #[async_trait]
    impl FrameWriter for VecWriter {
        async fn send_frame(&mut self, text: String) -> io::Result<()> {
            self.0.lock().unwrap().push(text);
            Ok(())
        }
    }

    #[tokio::test]
    async fn writer_interleaves_notifications_and_responses() {
        let frames = Arc::new(std::sync::Mutex::new(vec![]));
        let (out_tx, out_rx) = mpsc::channel(8);
        let (n_tx, n_rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(write_loop(VecWriter(frames.clone()), out_rx, Arc::new(Mutex::new(n_rx)), CancellationToken::new(), None));
        let note = Notification {
            jsonrpc: "2.0".into(),
            method: "event".into(),
            params: serde_json::json!({"x": 1}),
        };
        n_tx.send(note.clone()).unwrap();
        tokio::task::yield_now().await;
        assert!(send(&out_tx, Response::ok(Some(RequestId::Num(1)), Value::Null)).await);
        n_tx.send(note).unwrap();
        // Notification senders outliving the connection do not keep the writer alive.
        drop(out_tx);
        task.await.unwrap();
        let frames = frames.lock().unwrap();
        assert!(frames.iter().any(|f| f.contains(r#""method":"event""#)));
        assert!(frames.iter().any(|f| f.contains(r#""id":1"#)));
        drop(n_tx);
    }

    #[tokio::test]
    async fn who_reads_far_too_slowly_is_cut_off() {
        for (n, patience, cut) in [(MAX_WAITING + 2, Some(Duration::from_secs(60)), true), (MAX_WAITING, Some(Duration::from_secs(60)), false), (MAX_WAITING + 2, None, false)] {
            let frames = Arc::new(std::sync::Mutex::new(vec![]));
            let (_out, out_rx) = mpsc::channel(8);
            let (tx, rx) = mpsc::unbounded_channel();
            for _ in 0..n {
                tx.send(Notification { jsonrpc: "2.0".into(), method: "event".into(), params: Value::Null }).unwrap();
            }
            let stop = CancellationToken::new();
            let task = tokio::spawn(write_loop(VecWriter(frames.clone()), out_rx, Arc::new(Mutex::new(rx)), stop.clone(), patience));
            while !cut && frames.lock().unwrap().len() < n {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            if !cut {
                stop.cancel();
            }
            tokio::time::timeout(Duration::from_secs(20), task).await.expect("it ends").unwrap();
            assert_eq!(frames.lock().unwrap().len(), if cut { 0 } else { n });
        }
    }

    #[tokio::test]
    async fn a_history_waits_until_the_client_has_read_the_last_one() {
        let (tx, rx) = mpsc::unbounded_channel();
        let rx = Mutex::new(rx);
        for _ in 0..3 {
            tx.send(Notification { jsonrpc: "2.0".into(), method: "event".into(), params: Value::Null }).unwrap();
        }
        has_read(&rx, 3).await;
        assert!(tokio::time::timeout(Duration::from_millis(100), has_read(&rx, 2)).await.is_err());
        lock(&rx).try_recv().unwrap();
        has_read(&rx, 2).await;
    }

    #[test]
    fn client_ids_are_uuid_v7() {
        let id = new_client_id();
        let uuid = uuid::Uuid::parse_str(id.strip_prefix("c_").unwrap()).unwrap();
        assert_eq!(uuid.get_version_num(), 7);
    }
}

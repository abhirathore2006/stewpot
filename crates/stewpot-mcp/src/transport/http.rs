//! Streamable HTTP transport: every message is a POST to one endpoint. A request is
//! answered either with `application/json` or with a `text/event-stream` carrying
//! the response (and possibly server notifications or requests before it).
//!
//! The handshake revisions use an `Mcp-Session-Id` header assigned by the server at
//! `initialize`; it is echoed on every later request and a 404 means the session
//! expired. After negotiation every request carries `MCP-Protocol-Version`.
//! Redirects are not followed, so requests never leave the declared host.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::Value;
use tokio::sync::watch;

use super::progress::Told;
use super::{CloseReason, Transport};
use crate::error::McpError;
use crate::headers::{self, ParamHeader};
use crate::jsonrpc::{self, Incoming, MAX_MESSAGE_BYTES};
use crate::revision::STATELESS_REVISION;
use crate::sign_in::{self, SignIns};
use stewpot_core::confine::Signed;

const SESSION_HEADER: &str = "mcp-session-id";
const VERSION_HEADER: &str = "mcp-protocol-version";
/// Headers a server's configuration cannot set.
const OWN_HEADERS: [&str; 11] = [
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "upgrade",
    "te",
    "trailer",
    SESSION_HEADER,
    VERSION_HEADER,
    "mcp-method",
    "mcp-name",
];

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A Streamable HTTP connection.
pub(crate) struct HttpTransport {
    server: String,
    /// Not used when the configuration has an `Authorization` header of its own.
    sign_ins: Option<SignIns>,
    /// A key of a plugin.
    signed: Option<Signed>,
    /// Secrets that were sent, to hide them in what comes back.
    sent: Mutex<Vec<String>>,
    http: reqwest::Client,
    url: String,
    /// Sent with every request.
    given: HeaderMap,
    session_id: Mutex<Option<String>>,
    protocol_version: Mutex<Option<String>>,
    /// By tool, the parameters that are repeated in headers.
    params: Mutex<HashMap<String, Vec<ParamHeader>>>,
    closed_tx: watch::Sender<Option<CloseReason>>,
    told: Told,
}

impl HttpTransport {
    /// A transport for `url` that also sends `headers`, and the user's token for it if there is one.
    pub(crate) fn new(server: &str, url: &str, headers: &BTreeMap<String, String>, sign_ins: Option<SignIns>, signed: Option<Signed>) -> Result<Self, McpError> {
        let parsed = reqwest::Url::parse(url).map_err(|e| McpError::InvalidSpec(format!("bad url {url}: {e}")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(McpError::InvalidSpec(format!("url scheme must be http or https: {url}")));
        }
        let mut given = HeaderMap::new();
        for (k, v) in headers {
            let bad = || McpError::InvalidSpec(format!("header {k} cannot be sent"));
            let name = HeaderName::from_bytes(k.as_bytes()).map_err(|_| bad())?;
            // Those about the connection and the body belong to HTTP, those of a session to MCP.
            if !OWN_HEADERS.contains(&name.as_str()) && !name.as_str().starts_with("mcp-param-") {
                given.insert(name, HeaderValue::from_bytes(v.as_bytes()).map_err(|_| bad())?);
            }
        }
        let mut http = stewpot_net::follow(reqwest::Client::builder().connect_timeout(Duration::from_secs(10))).redirect(reqwest::redirect::Policy::none());
        if stewpot_net::is_loopback(&parsed) {
            // A proxy would get what is meant for this computer, tokens included.
            http = http.no_proxy();
        }
        let http = http
            .build()
            .map_err(|e| McpError::Transport(e.to_string()))?;
        let (closed_tx, _) = watch::channel(None);
        Ok(HttpTransport {
            server: server.to_string(),
            sign_ins: sign_ins.filter(|_| !given.contains_key(AUTHORIZATION) && signed.as_ref().is_none_or(|s| !s.header().eq_ignore_ascii_case("authorization"))),
            signed,
            sent: Mutex::default(),
            http,
            url: url.to_string(),
            given,
            session_id: Mutex::new(None),
            protocol_version: Mutex::new(None),
            params: Mutex::default(),
            closed_tx,
            told: Told::default(),
        })
    }

    fn headers(&self) -> HeaderMap {
        let mut h = self.given.clone();
        h.insert(ACCEPT, HeaderValue::from_static("application/json, text/event-stream"));
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(sid) = lock(&self.session_id).as_deref() {
            if let Ok(v) = HeaderValue::from_str(sid) {
                h.insert(SESSION_HEADER, v);
            }
        }
        if let Some(ver) = lock(&self.protocol_version).as_deref() {
            if let Ok(v) = HeaderValue::from_str(ver) {
                h.insert(VERSION_HEADER, v);
            }
        }
        h
    }

    /// Whether 2026-07-28 is spoken: one request, one answer, no sessions.
    fn stateless(&self) -> bool {
        lock(&self.protocol_version).as_deref() == Some(STATELESS_REVISION)
    }

    fn mark_closed(&self, intentional: bool, message: &str) {
        self.closed_tx.send_if_modified(|c| {
            if c.is_none() {
                *c = Some(CloseReason { intentional, message: message.into() });
                true
            } else {
                false
            }
        });
    }

    fn sign_in(&self, why: impl Into<String>) -> McpError {
        McpError::SignIn { server: self.server.clone(), why: why.into() }
    }

    /// Add the user's token, and return it if there is one.
    async fn authorize(&self, headers: &mut HeaderMap, refused: Option<&str>) -> Result<Option<String>, McpError> {
        if let Some((s, v)) = self.signed.as_ref().and_then(|s| Some((s, s.value()?))) {
            let bad = |_| McpError::InvalidSpec(format!("the key for {} cannot be sent", s.header()));
            let name = HeaderName::from_bytes(s.header().as_bytes()).map_err(|e| bad(e.to_string()))?;
            let mut value = HeaderValue::from_str(&v.header).map_err(|e| bad(e.to_string()))?;
            value.set_sensitive(true);
            headers.insert(name, value);
            self.remember(v.hide.into_iter().chain([v.header]));
        }
        let Some(s) = &self.sign_ins else { return Ok(None) };
        let token = s.token(&self.url, refused).await.map_err(|why| self.sign_in(why))?;
        if let Some(t) = &token {
            let mut v = HeaderValue::from_str(&format!("Bearer {t}")).map_err(|_| self.sign_in("the token cannot be sent"))?;
            v.set_sensitive(true);
            headers.insert(AUTHORIZATION, v);
            self.remember([t.clone()]);
        }
        Ok(token)
    }

    fn remember(&self, secrets: impl IntoIterator<Item = String>) {
        let mut sent = lock(&self.sent);
        for s in secrets {
            if !s.is_empty() && !sent.contains(&s) {
                sent.push(s);
            }
        }
        // One can be a part of another, so the longest goes first.
        sent.sort_by_key(|s| std::cmp::Reverse(s.len()));
    }

    /// What the server sent, without what is ours.
    fn hide(&self, text: String) -> String {
        lock(&self.sent).iter().fold(text, |text, t| cover(text, t))
    }

    /// JSON from the server, without what is ours, however it was spelled.
    fn parse(&self, text: &str) -> serde_json::Result<Value> {
        fn all(t: &HttpTransport, v: &mut Value) {
            match v {
                Value::String(s) => *s = t.hide(std::mem::take(s)),
                Value::Array(a) => a.iter_mut().for_each(|v| all(t, v)),
                Value::Object(o) => {
                    *o = std::mem::take(o).into_iter().map(|(k, mut v)| { all(t, &mut v); (t.hide(k), v) }).collect();
                }
                Value::Number(n) => {
                    let (had, now) = (n.to_string(), t.hide(n.to_string()));
                    if had != now {
                        *v = Value::String(now);
                    }
                }
                _ => {}
            }
        }
        let mut v = serde_json::from_str(text)?;
        if !lock(&self.sent).is_empty() {
            all(self, &mut v);
        }
        Ok(v)
    }

    /// Send, with a new token if the server turns the first one down.
    async fn send(&self, mut headers: HeaderMap, msg: &Value) -> Result<reqwest::Response, McpError> {
        let mut refused: Option<String> = None;
        loop {
            let token = self.authorize(&mut headers, refused.as_deref()).await?;
            let resp = stewpot_net::send(self.http.post(&self.url).headers(headers.clone()).json(msg)).await.map_err(|e| match e {
                stewpot_net::Failed::Refused(r) => McpError::Transport(r.why),
                stewpot_net::Failed::Http(e) => McpError::Transport(e.without_url().to_string()),
            })?;
            let Some(sign_ins) = &self.sign_ins else { return Ok(resp) };
            match resp.status().as_u16() {
                401 if token.is_some() && refused.is_none() => refused = token,
                401 => return Err(self.sign_in(if token.is_some() { "the server does not accept the sign-in any more" } else { "the server needs a sign-in" })),
                403 if token.is_some() => {
                    let c = sign_in::challenge(resp.headers()).unwrap_or_default();
                    if c.get("error").map(String::as_str) != Some("insufficient_scope") {
                        return Ok(resp);
                    }
                    let more = c.get("scope").map(String::as_str).unwrap_or_default();
                    sign_ins.missing(&self.url, more).await.map_err(|why| self.sign_in(why))?;
                    return Err(self.sign_in("the sign-in does not allow this; signing in again asks for the missing permission"));
                }
                _ => return Ok(resp),
            }
        }
    }

    /// POST one message and check the status.
    async fn post(&self, msg: &Value) -> Result<reqwest::Response, McpError> {
        if let Some(r) = self.closed_tx.borrow().as_ref() {
            return Err(McpError::Closed(r.message.clone()));
        }
        let had_session = lock(&self.session_id).is_some();
        let mut headers = self.headers();
        if self.stateless() {
            let tool = msg.pointer("/params/name").and_then(Value::as_str).filter(|_| msg["method"] == "tools/call");
            let params = tool.and_then(|t| lock(&self.params).get(t).cloned()).unwrap_or_default();
            headers::add(&mut headers, msg, &params);
        }
        let resp = self.send(headers, msg).await?;
        if let Some(sid) = resp.headers().get(SESSION_HEADER).and_then(|v| v.to_str().ok()).filter(|_| !self.stateless()) {
            // Session IDs must be visible ASCII; anything else is ignored.
            if !sid.is_empty() && sid.len() <= 1024 && sid.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
                let mut cur = lock(&self.session_id);
                if cur.is_none() {
                    *cur = Some(sid.to_string());
                }
            }
        }
        let status = resp.status();
        if status.as_u16() == 404 && had_session {
            self.mark_closed(false, "HTTP session expired");
            return Err(McpError::Closed("HTTP session expired".into()));
        }
        if !status.is_success() {
            let body = read_capped(resp, 64 * 1024, true).await.unwrap_or_default();
            let body = String::from_utf8_lossy(&body).into_owned();
            // 2026-07-28 sends its errors with 400 or 404, and the error says more than the status.
            if let Ok(v) = self.parse(&body) {
                if v.pointer("/error/code").is_some_and(Value::is_i64) {
                    jsonrpc::into_result(v)?;
                }
            }
            return Err(McpError::Http {
                status: status.as_u16(),
                body: jsonrpc::truncate(self.hide(body).trim(), 500),
            });
        }
        Ok(resp)
    }

    /// Answer a request the server sent inside a reply stream.
    async fn answer(&self, id: &Value, method: &str) {
        if self.stateless() {
            tracing::debug!("ignored the request {method}: servers of this revision may not send any");
            return;
        }
        let reply = jsonrpc::reply_to_server_request(id, method);
        if let Err(e) = self.post(&reply).await {
            tracing::debug!("could not answer MCP server request {method}: {e}");
        }
    }

    /// Look through messages for the response to `id`, answering server requests.
    async fn scan(&self, v: Value, id: u64) -> Option<Value> {
        for m in jsonrpc::unbatch(v) {
            match jsonrpc::classify(m) {
                Incoming::Response { id: rid, body } if rid == id => return Some(body),
                Incoming::Request { id: rid, method } => self.answer(&rid, &method).await,
                Incoming::Notification { method, params } => self.told.notified(&method, &params),
                _ => {}
            }
        }
        None
    }
}

/// Read a body up to `cap` bytes. With `cut`, longer bodies are cut; otherwise an error.
async fn read_capped(resp: reqwest::Response, cap: usize, cut: bool) -> Result<Vec<u8>, McpError> {
    let mut out = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| McpError::Transport(e.to_string()))?;
        if out.len() + chunk.len() > cap {
            if cut {
                out.extend_from_slice(&chunk[..cap - out.len()]);
                return Ok(out);
            }
            return Err(McpError::Protocol(format!("response larger than {cap} bytes")));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// An incremental `text/event-stream` parser that yields each event's data.
#[derive(Default)]
pub(crate) struct SseParser {
    buf: Vec<u8>,
    data: Vec<String>,
    data_len: usize,
}

impl SseParser {
    /// Feed bytes; return the data of every event they complete.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, McpError> {
        self.buf.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line);
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(self.data.join("\n"));
                    self.data.clear();
                    self.data_len = 0;
                }
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            let (field, value) = match line.split_once(':') {
                Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
                None => (line.as_ref(), ""),
            };
            if field == "data" {
                // An empty one takes room too.
                self.data_len += value.len() + std::mem::size_of::<String>();
                if self.data_len > MAX_MESSAGE_BYTES {
                    return Err(McpError::Protocol("event larger than the message limit".into()));
                }
                self.data.push(value.to_string());
            }
        }
        if self.buf.len() > MAX_MESSAGE_BYTES {
            return Err(McpError::Protocol("event stream line larger than the message limit".into()));
        }
        Ok(events)
    }
}

#[async_trait]
impl Transport for HttpTransport {
    fn told(&self) -> &Told {
        &self.told
    }

    async fn request(&self, id: u64, msg: Value) -> Result<Value, McpError> {
        let resp = self.post(&msg).await?;
        let ct = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ct.starts_with("text/event-stream") {
            let mut parser = SseParser::default();
            let mut stream = resp.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| McpError::Transport(e.to_string()))?;
                for data in parser.push(&chunk)? {
                    let Ok(v) = self.parse(&data) else {
                        tracing::debug!("MCP server sent a non-JSON event");
                        continue;
                    };
                    if let Some(body) = self.scan(v, id).await {
                        return Ok(body);
                    }
                }
            }
            Err(McpError::Protocol("event stream ended without a response".into()))
        } else {
            let body = read_capped(resp, MAX_MESSAGE_BYTES, false).await?;
            let v = self.parse(&String::from_utf8_lossy(&body))
                .map_err(|e| McpError::Protocol(format!("response is not JSON: {e}")))?;
            self.scan(v, id)
                .await
                .ok_or_else(|| McpError::Protocol("reply did not contain a response to the request".into()))
        }
    }

    async fn notify(&self, msg: Value) -> Result<(), McpError> {
        self.post(&msg).await.map(|_| ())
    }

    fn closed(&self) -> watch::Receiver<Option<CloseReason>> {
        self.closed_tx.subscribe()
    }

    fn set_protocol_version(&self, version: Option<&str>) {
        *lock(&self.protocol_version) = version.map(str::to_string);
    }

    /// Closing the answer's stream cancels, since 2026-07-28.
    fn tells_cancelled(&self) -> bool {
        !self.stateless()
    }

    fn learn_tool(&self, name: &str, input_schema: &Value) -> bool {
        if !self.stateless() {
            return true;
        }
        match headers::of_schema(input_schema) {
            Ok(p) => {
                lock(&self.params).insert(name.to_string(), p);
                true
            }
            Err(why) => {
                tracing::warn!(tool = name, "left out an MCP tool: {why}");
                false
            }
        }
    }

    async fn shutdown(&self) {
        let sid = lock(&self.session_id).clone();
        if sid.is_some() && self.closed_tx.borrow().is_none() {
            // Best effort: tell the server the session is over.
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                let mut headers = self.headers();
                let _ = self.authorize(&mut headers, None).await;
                let _ = stewpot_net::send(self.http.delete(&self.url).headers(headers)).await;
            })
            .await;
        }
        self.mark_closed(true, "shut down");
    }
}

/// `text` without `secret`, also where the text is JSON inside a text, which can write a character as `\/` or `\u002B`.
/// How many backslashes there are says nothing there, so those of the secret and of the text do not count.
fn cover(text: String, secret: &str) -> String {
    /// More of them in a row are no JSON in JSON, and looking through them for each character would take for ever.
    const MOST: usize = 64;
    let text = if text.contains(secret) { text.replace(secret, "[REDACTED]") } else { text };
    let plain: Vec<char> = secret.chars().filter(|c| *c != '\\').collect();
    if !text.contains('\\') || plain.is_empty() {
        return text;
    }
    /// The first character that is no backslash, and where the text goes on after it.
    fn one(s: &str) -> Option<(char, usize)> {
        let (mut at, mut bars) = (0, 0);
        while at < MOST {
            let c = s[at..].chars().next()?;
            let code = s[at..].strip_prefix('u').filter(|_| bars > 0).and_then(|r| r.get(..4)).and_then(|h| char::from_u32(u32::from_str_radix(h, 16).ok()?));
            match code {
                Some('\\') => (at, bars) = (at + 5, 0),
                Some(c) => return Some((c, at + 5)),
                None if c == '\\' => (at, bars) = (at + 1, bars + 1),
                None => return Some((c, at + c.len_utf8())),
            }
        }
        None
    }
    let ends = |s: &str| plain.iter().try_fold(0, |at, want| one(&s[at..]).filter(|(c, _)| c == want).map(|(_, n)| at + n));
    let (mut out, mut at) = (String::with_capacity(text.len()), 0);
    while let Some(c) = text[at..].chars().next() {
        let next = match ends(&text[at..]) {
            Some(n) => {
                out.push_str("[REDACTED]");
                at + n
            }
            None => {
                out.push(c);
                at + c.len_utf8()
            }
        };
        at = next;
    }
    out
}

#[cfg(test)]
mod covered {
    use super::cover;

    #[test]
    fn a_key_is_found_however_json_spells_it() {
        for s in ["ab+cd/ef", "ab+cd\\/ef", "ab\\u002Bcd/ef", "ab\\u002bcd\\u002Fef", "ab\\\\u002bcd\\\\/ef", "\\u0061b+cd/ef"] {
            assert_eq!(cover(format!("x {s} y\\n"), "ab+cd/ef"), "x [REDACTED] y\\n", "{s}");
        }
        for s in ["ab+cd/e \\n é", "ab cd \\u00", "\\\\", "u002B \\"] {
            assert_eq!(cover(s.into(), "ab+cd/ef"), s);
        }
        // One with a backslash of its own.
        for s in ["ab\\cd", "ab\\\\cd", "ab\\u005ccd", "ab\\\\u005Ccd", "ab\\u005c\\u005ccd"] {
            assert_eq!(cover(format!("x {s} y"), "ab\\cd"), "x [REDACTED] y", "{s}");
        }
        // Megabytes of them do not hold anybody up.
        let began = std::time::Instant::now();
        for s in ["\\".repeat(1 << 19), "\\u005c".repeat(80_000)] {
            assert_eq!(cover(s.clone(), "ab\\cd"), s);
        }
        assert!(began.elapsed().as_secs() < 10, "{:?}", began.elapsed());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_parser_handles_split_and_multiline_events() {
        let mut p = SseParser::default();
        assert!(p.push(b"event: message\r\ndata: {\"a\":").unwrap().is_empty());
        let ev = p.push(b"1}\r\n\r\n: comment\n\ndata: x\ndata:y\n\n").unwrap();
        assert_eq!(ev, vec!["{\"a\":1}".to_string(), "x\ny".to_string()]);
        // Events without data and id-only events produce nothing.
        assert!(p.push(b"id: 5\n\n").unwrap().is_empty());
    }

    #[test]
    fn an_event_of_empty_lines_has_an_end() {
        let mut p = SseParser::default();
        let line = b"data:\n".repeat(10_000);
        assert!((0..1000).any(|_| p.push(&line).is_err()));
    }

    #[test]
    fn rejects_bad_urls() {
        assert!(HttpTransport::new("s", "file:///etc/passwd", &BTreeMap::new(), None, None).is_err());
        assert!(HttpTransport::new("s", "not a url", &BTreeMap::new(), None, None).is_err());
        let given = [("AcCePt", "text/plain"), ("Mcp-Session-Id", "mine"), ("Host", "elsewhere"), ("Mcp-Name", "x"), ("Mcp-Param-A", "x"), ("X-Tenant", "a")];
        let t = HttpTransport::new("s", "http://127.0.0.1:1/mcp", &given.map(|(k, v)| (k.to_string(), v.to_string())).into(), None, None).unwrap();
        let sent = t.headers();
        assert_eq!((sent[ACCEPT].to_str().unwrap(), sent["x-tenant"].to_str().unwrap()), ("application/json, text/event-stream", "a"));
        assert!(sent.get(SESSION_HEADER).is_none() && sent.get("host").is_none() && sent.keys().all(|k| !k.as_str().starts_with("mcp-")));
    }
}

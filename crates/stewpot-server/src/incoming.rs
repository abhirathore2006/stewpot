//! The address other services send webhooks to (CLD-11), apart from the web app and the API.
//!
//! One path, `POST /hook/<id>`, and one check: the signature over the bytes of the body, before
//! anything reads them. Standard Webhooks (`v1`) and GitHub (`X-Hub-Signature-256`) are known.
//! An unknown webhook and a wrong signature get the same answer. An event is saved before the
//! sender hears that it arrived; what happens with it is `stewpot_core::webhooks`.
//!
//! Specs: <https://github.com/standard-webhooks/standard-webhooks/blob/main/spec/standard-webhooks.md>,
//! <https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries>

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use hmac::Mac;
use stewpot_core::webhooks::{IncomingWebhook, WebhookKeys, WebhookNotTaken, WebhookSource, WebhookTaken};
use stewpot_core::Engine;
use time::OffsetDateTime;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_rustls::{rustls, TlsAcceptor};

use crate::web::{read_head, Request};
use crate::webhook::mac;
use crate::ws::ServeError;

/// Where `--webhooks` listens when it names no address.
pub const DEFAULT_WEBHOOK_PORT: u16 = 7344;

const MAX_BODY: usize = 1024 * 1024;
/// For the whole request. GitHub waits ten seconds for its answer.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONNECTIONS: usize = 64;
/// How far a timestamp may be off, as in the libraries of Standard Webhooks.
const TOLERANCE: i64 = 5 * 60;
/// Most signatures looked at in one request.
const MAX_SIGNATURES: usize = 10;
const MAX_ID: usize = 200;

/// A bound listener for incoming webhooks.
pub struct IncomingServer {
    listener: TcpListener,
    addr: SocketAddr,
    tls: Option<TlsAcceptor>,
    engine: Engine,
}

impl IncomingServer {
    /// Bind. Refuses an address other machines can reach without TLS, unless a proxy that has it
    /// is in front.
    pub async fn bind(engine: Engine, addr: SocketAddr, tls: Option<Arc<rustls::ServerConfig>>, behind_proxy: bool) -> Result<Self, ServeError> {
        if !addr.ip().is_loopback() && tls.is_none() && !behind_proxy {
            return Err(ServeError::NonLoopbackWithoutTls(addr));
        }
        let listener = TcpListener::bind(addr).await?;
        Ok(IncomingServer { addr: listener.local_addr()?, listener, tls: tls.map(TlsAcceptor::from), engine })
    }

    /// The bound address.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Take events forever.
    pub async fn run(self) {
        let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        loop {
            let Ok((stream, _)) = self.listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
            let (engine, tls) = (self.engine.clone(), self.tls.clone());
            tokio::spawn(async move {
                match tls {
                    Some(t) => {
                        if let Ok(Ok(s)) = tokio::time::timeout(READ_TIMEOUT, t.accept(stream)).await {
                            handle(s, engine).await;
                        }
                    }
                    None => handle(stream, engine).await,
                }
                drop(slot);
            });
        }
    }
}

struct Answer {
    status: &'static str,
    body: &'static str,
    retry: Option<Duration>,
}

fn answer(status: &'static str, body: &'static str) -> Answer {
    Answer { status, body, retry: None }
}

async fn handle<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, engine: Engine) {
    let got = tokio::time::timeout(READ_TIMEOUT, request(&mut stream)).await;
    let a = match got {
        Ok(Ok(Ok((r, body)))) => {
            // Files are read and written.
            let taken = tokio::task::spawn_blocking(move || take(&engine, &r, body)).await;
            taken.unwrap_or_else(|_| answer("500 Internal Server Error", "try again"))
        }
        Ok(Ok(Err(a))) => a,
        _ => return,
    };
    let retry = a.retry.map(|d| format!("retry-after: {}\r\n", d.as_secs().max(1))).unwrap_or_default();
    let text = format!(
        "HTTP/1.1 {}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\n{retry}x-content-type-options: nosniff\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{}",
        a.status,
        a.body.len(),
        a.body
    );
    let send = async {
        stream.write_all(text.as_bytes()).await?;
        stream.shutdown().await
    };
    let _ = tokio::time::timeout(WRITE_TIMEOUT, send).await;
}

/// The head and the bytes of the body, or why there is no point in reading them.
async fn request<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S) -> std::io::Result<Result<(Request, Vec<u8>), Answer>> {
    let bad = || Ok(Err(answer("400 Bad Request", "bad request")));
    let Some((head, mut body)) = read_head(stream).await? else { return bad() };
    let Some(r) = Request::parse(&head) else { return bad() };
    // A header that came twice could be read one way here and another way by a proxy.
    if ["webhook-id", "webhook-timestamp", "webhook-signature", "x-hub-signature-256", "x-github-delivery", "x-github-event"].iter().any(|n| r.count(n) > 1) {
        return bad();
    }
    if r.method != "POST" {
        return Ok(Err(answer("405 Method Not Allowed", "use POST")));
    }
    let Some(length) = r.header("content-length").and_then(|l| l.parse::<usize>().ok()) else {
        return Ok(Err(answer("411 Length Required", "say how long the body is")));
    };
    if length > MAX_BODY {
        return Ok(Err(answer("413 Content Too Large", "too large")));
    }
    if body.len() < length && r.header("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
    }
    let mut chunk = [0; 16 * 1024];
    while body.len() < length {
        match stream.read(&mut chunk).await? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(length);
    Ok(Ok((r, body)))
}

fn take(engine: &Engine, r: &Request, body: Vec<u8>) -> Answer {
    let refused = || answer("401 Unauthorized", "not accepted");
    let id = r.path.strip_prefix("/hook/").filter(|i| i.len() == 32 && i.bytes().all(|b| b.is_ascii_hexdigit()));
    let known = id.and_then(|id| engine.webhook_keys(id));
    // The same work for a webhook that is not there.
    let keys = known.as_ref().map_or(WebhookKeys { source: WebhookSource::Github, secrets: vec!["none".into()] }, |k| WebhookKeys { source: k.source, secrets: k.secrets.clone() });
    let checked = check(&keys, r, &body, OffsetDateTime::now_utc().unix_timestamp());
    let (Some(id), Some(_)) = (id, known) else { return refused() };
    let (delivery, event) = match checked {
        Ok(ok) => ok,
        Err(why) => {
            engine.webhook_refused(id, why);
            return refused();
        }
    };
    match engine.webhook_take(id, IncomingWebhook { delivery, event, body }) {
        Ok(WebhookTaken::Saved) => answer("202 Accepted", "accepted"),
        Ok(WebhookTaken::Repeat) => answer("200 OK", "already here"),
        Err(WebhookNotTaken::Unknown) => refused(),
        Err(WebhookNotTaken::TooMany(d)) => {
            engine.webhook_refused(id, "too many events");
            Answer { retry: Some(d), ..answer("429 Too Many Requests", "too many events") }
        }
        Err(WebhookNotTaken::Unavailable) => Answer { retry: Some(Duration::from_secs(30)), ..answer("503 Service Unavailable", "try again") },
    }
}

/// Check the signature. Gives the sender's ID for the event, and GitHub's name for its kind.
fn check(keys: &WebhookKeys, r: &Request, body: &[u8], now: i64) -> Result<(String, Option<String>), &'static str> {
    // IDs and names are shown to the user and the model.
    let plain = |v: &str| !v.is_empty() && v.len() <= MAX_ID && v.bytes().all(|b| b.is_ascii_graphic());
    match keys.source {
        WebhookSource::Standard => {
            let id = r.header("webhook-id").ok_or("webhook-id is missing")?;
            // A dot would let the ID, the time and the body be divided in another way.
            if !plain(id) || id.contains('.') {
                return Err("webhook-id is not usable");
            }
            let at = r.header("webhook-timestamp").ok_or("webhook-timestamp is missing")?;
            // As it was signed: digits only.
            let time: i64 = at.parse().ok().filter(|t: &i64| t.to_string() == at).ok_or("webhook-timestamp is not a time")?;
            let signatures = r.header("webhook-signature").ok_or("webhook-signature is missing")?;
            let given: Vec<Vec<u8>> =
                signatures.split(' ').filter_map(|s| s.strip_prefix("v1,")).take(MAX_SIGNATURES).filter_map(|s| STANDARD.decode(s).ok()).collect();
            let mut fits = false;
            for m in keys.secrets.iter().filter_map(|s| mac(s, id, time, body)) {
                for g in &given {
                    fits |= m.clone().verify_slice(g).is_ok();
                }
            }
            if !fits {
                return Err("the signature does not fit");
            }
            // Said after the signature, so that the list names a clock problem only for the real sender.
            if (i128::from(now) - i128::from(time)).abs() > i128::from(TOLERANCE) {
                return Err("it was signed more than five minutes ago or ahead; check both clocks");
            }
            Ok((id.into(), None))
        }
        WebhookSource::Github => {
            let given = r.header("x-hub-signature-256").ok_or("x-hub-signature-256 is missing; set a secret on GitHub")?;
            let given = given.strip_prefix("sha256=").and_then(unhex).ok_or("x-hub-signature-256 is not a signature")?;
            let mut fits = false;
            for s in &keys.secrets {
                let Ok(mut m) = hmac::Hmac::<sha2::Sha256>::new_from_slice(s.as_bytes()) else { continue };
                m.update(body);
                fits |= m.verify_slice(&given).is_ok();
            }
            if !fits {
                return Err("the signature does not fit");
            }
            let id = r.header("x-github-delivery").filter(|v| plain(v)).ok_or("x-github-delivery is missing")?;
            let event = r.header("x-github-event").filter(|v| plain(v)).ok_or("x-github-event is missing")?;
            Ok((id.into(), Some(event.into())))
        }
    }
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..64).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(headers: &[(&str, &str)]) -> Request {
        let lines: String = headers.iter().map(|(n, v)| format!("{n}: {v}\r\n")).collect();
        Request::parse(format!("POST /hook/x HTTP/1.1\r\n{lines}\r\n").as_bytes()).unwrap()
    }

    fn keys(source: WebhookSource, secrets: &[&str]) -> WebhookKeys {
        WebhookKeys { source, secrets: secrets.iter().map(|s| s.to_string()).collect() }
    }

    /// The example in GitHub's documentation.
    #[test]
    fn github_example() {
        let k = keys(WebhookSource::Github, &["It's a Secret to Everybody"]);
        let good = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
        let with = |sig: &str| request(&[("X-Hub-Signature-256", sig), ("X-GitHub-Delivery", "72d3162e-cc78"), ("X-GitHub-Event", "issues")]);
        assert_eq!(check(&k, &with(good), b"Hello, World!", 0), Ok(("72d3162e-cc78".into(), Some("issues".into()))));
        assert!(check(&k, &with(good), b"Hello, World?", 0).is_err());
        assert!(check(&keys(WebhookSource::Github, &["other"]), &with(good), b"Hello, World!", 0).is_err());
        for bad in ["", "sha256=", &good[..70], &good[7..], &good.replace("sha256", "sha1"), &format!("{good}00")] {
            assert!(check(&k, &with(bad), b"Hello, World!", 0).is_err(), "{bad}");
        }
        assert!(check(&k, &request(&[("X-GitHub-Delivery", "1"), ("X-GitHub-Event", "issues")]), b"Hello, World!", 0).is_err());
    }

    /// The example of the reference library.
    #[test]
    fn standard_example() {
        const SECRET: &str = "whsec_C2FVsBQIhrscChlQIMV+b5sSYspob7oD";
        const AT: i64 = 1649367553;
        let body = br#"{"email":"test@example.com","username":"test_user"}"#;
        let (id, good) = ("msg_27UH4WbU6Z5A5EzD8u03UvzRbpk", "v1,tZ1I4/hDygAJgO5TYxiSd6Sd0kDW6hPenDe+bTa3Kkw=");
        let k = keys(WebhookSource::Standard, &[SECRET]);
        let with = |id: &str, at: &str, sig: &str| request(&[("webhook-id", id), ("webhook-timestamp", at), ("webhook-signature", sig)]);
        let at = AT.to_string();
        for now in [AT, AT + 299, AT - 299] {
            assert_eq!(check(&k, &with(id, &at, good), body, now), Ok((id.into(), None)));
        }
        for now in [AT + 301, AT - 301, i64::MAX, i64::MIN] {
            assert!(check(&k, &with(id, &at, good), body, now).unwrap_err().contains("five minutes"));
        }
        // The sender or the receiver changes its secret.
        let other = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
        let two = format!("v1,AAAA v2a,AAAA {good}");
        assert!(check(&k, &with(id, &at, &two), body, AT).is_ok());
        assert!(check(&keys(WebhookSource::Standard, &[other, SECRET]), &with(id, &at, good), body, AT).is_ok());
        assert!(check(&keys(WebhookSource::Standard, &[other]), &with(id, &at, good), body, AT).is_err());
        assert!(check(&keys(WebhookSource::Standard, &[]), &with(id, &at, good), body, AT).is_err());
        for (i, a, s) in [
            ("msg_2", at.as_str(), good),
            (id, "1649367554", good),
            (id, "+1649367553", good),
            (id, "01649367553", good),
            (id, at.as_str(), &good[3..]),
            (id, at.as_str(), &good.replace("v1", "v2a")),
            (id, at.as_str(), "v1,"),
        ] {
            assert!(check(&k, &with(i, a, s), body, AT).is_err(), "{i} {a} {s}");
        }
        assert!(check(&k, &with(id, &at, good), b"{}", AT).is_err());
        assert!(check(&k, &request(&[("webhook-id", id), ("webhook-timestamp", &at)]), body, AT).is_err());
    }

    #[test]
    fn an_id_with_a_dot_is_refused_even_when_signed() {
        let secret = "whsec_C2FVsBQIhrscChlQIMV+b5sSYspob7oD";
        let sig = format!("v1,{}", STANDARD.encode(mac(secret, "a.1", 5, b"{}").unwrap().finalize().into_bytes()));
        let r = request(&[("webhook-id", "a.1"), ("webhook-timestamp", "5"), ("webhook-signature", &sig)]);
        assert_eq!(check(&keys(WebhookSource::Standard, &[secret]), &r, b"{}", 5), Err("webhook-id is not usable"));
    }
}

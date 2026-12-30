//! What is news. The app asks the Stewpot itself, over the same connection as the web app and with
//! the same sign-in, so the page needs no way to reach the app.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_rustls::rustls;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};
use url::Url;

const ANSWER: Duration = Duration::from_secs(20);
/// How long a request waits before it is news, as for the notifications of the service: someone who is
/// looking has answered by then, and a lead agent gets time to decide.
const PATIENCE: u64 = 6;
const LEAD_PATIENCE: u64 = 120;

/// Something to show outside the window.
#[derive(Clone, Debug, PartialEq)]
pub struct Tell {
    pub text: String,
    /// Page of the web app.
    pub page: String,
}

/// An open connection.
pub struct Link {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next: u64,
}

#[allow(deprecated)] // As in the service: ring has no post-quantum key exchange, and builds everywhere.
fn tls() -> Result<Arc<rustls::ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    // Those of the system, which the window trusts as well.
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    let c = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider())).with_safe_default_protocol_versions()?;
    Ok(Arc::new(c.with_root_certificates(roots).with_no_client_auth()))
}

async fn dial(url: &Url) -> Result<(TcpStream, String)> {
    let host = url.host_str().context("no host")?.trim_matches(['[', ']']).to_string();
    let tcp = tokio::time::timeout(ANSWER / 2, TcpStream::connect((host.as_str(), url.port_or_known_default().unwrap_or(443)))).await.map_err(|_| anyhow!("no answer"))??;
    if url.scheme() != "https" && !tcp.peer_addr()?.ip().is_loopback() {
        bail!("it is on another computer, and the connection is not encrypted");
    }
    Ok((tcp, host))
}

/// Whether someone answers there, and safely. The window would only stay empty.
pub async fn check(origin: &str) -> Result<()> {
    let url = Url::parse(origin)?;
    let (tcp, host) = dial(&url).await?;
    if url.scheme() == "https" {
        let name = rustls::pki_types::ServerName::try_from(host)?;
        tokio::time::timeout(ANSWER / 2, tokio_rustls::TlsConnector::from(tls()?).connect(name, tcp)).await.map_err(|_| anyhow!("no answer"))??;
    }
    Ok(())
}

/// Whether the service still takes the cookie of the window. It alone opens nothing.
pub async fn known(origin: &str, cookie: &str) -> Result<bool> {
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    async fn ask<S: AsyncRead + AsyncWrite + Unpin>(mut s: S, head: &str) -> Result<bool> {
        s.write_all(head.as_bytes()).await?;
        let mut got = vec![];
        s.take(4096).read_to_end(&mut got).await?;
        Ok(got.starts_with(b"HTTP/1.1 200 "))
    }
    let url = Url::parse(origin)?;
    let (tcp, host) = dial(&url).await?;
    let at = &origin[origin.find("://").map_or(0, |i| i + 3)..];
    let head = format!("GET /auth/nonce HTTP/1.1\r\nHost: {at}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n");
    let work = async {
        if url.scheme() != "https" {
            return ask(tcp, &head).await;
        }
        ask(tokio_rustls::TlsConnector::from(tls()?).connect(rustls::pki_types::ServerName::try_from(host)?, tcp).await?, &head).await
    };
    tokio::time::timeout(ANSWER, work).await.map_err(|_| anyhow!("no answer in time"))?
}

impl Link {
    /// Connect with the cookie of the window, and with what its page signed.
    pub async fn open(origin: &str, cookie: &str, proof: &str) -> Result<Link> {
        let url = Url::parse(origin)?;
        let (tcp, _) = dial(&url).await?;
        let mut r = format!("{}/ws", origin.replacen("http", "ws", 1)).into_client_request()?;
        r.headers_mut().insert("origin", origin.parse()?);
        r.headers_mut().insert("cookie", cookie.parse()?);
        r.headers_mut().insert("sec-websocket-protocol", format!("stewpot.v1, stewpot.page.{proof}").parse()?);
        let limits = WebSocketConfig { max_message_size: Some(64 << 20), max_frame_size: Some(64 << 20), ..Default::default() };
        let connector = if url.scheme() == "https" { Connector::Rustls(tls()?) } else { Connector::Plain };
        let (socket, _) = tokio_tungstenite::client_async_tls_with_config(r, tcp, Some(limits), Some(connector)).await?;
        let mut link = Link { socket, next: 0 };
        link.call("initialize", json!({"protocol_version": "0.1", "client": {"name": "stewpot-desktop", "version": env!("CARGO_PKG_VERSION")}})).await?;
        Ok(link)
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        let work = async {
            self.socket.send(Message::Text(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string())).await?;
            while let Some(m) = self.socket.next().await {
                let Message::Text(t) = m? else { continue };
                let mut v: Value = serde_json::from_str(&t)?;
                if v["id"] != id {
                    continue;
                }
                return match v.get("error") {
                    Some(e) => Err(anyhow!("{}", e["message"].as_str().unwrap_or("it was refused"))),
                    None => Ok(v["result"].take()),
                };
            }
            bail!("the connection ended")
        };
        tokio::time::timeout(ANSWER, work).await.map_err(|_| anyhow!("no answer in time"))?
    }
}

/// What was there at the last look.
#[derive(Default)]
pub struct Seen {
    /// Sessions, with the number of their last event.
    sessions: HashMap<String, u64>,
    /// Open requests, with when they were first seen, and whether they were told.
    asked: HashMap<String, (u64, bool)>,
    notifications: HashSet<String>,
}

/// Names come from the other side: one line, of a bearable length.
fn plain(s: &str) -> String {
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    s.chars().filter(|c| !hidden(*c)).take(120).collect()
}

fn name(s: &Value) -> String {
    let n = plain(s["agent"].as_str().or(s["name"].as_str()).unwrap_or_default());
    if n.is_empty() { "A session".into() } else { n }
}

fn page(session: &str) -> String {
    // An ID, and nothing that leads elsewhere.
    if session.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && !session.is_empty() { format!("#/session/{session}") } else { "#/team".into() }
}

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map_or(&[], |a| a)
}

/// The answers of one look.
pub struct Now {
    pub sessions: Value,
    pub approvals: Value,
    pub notifications: Value,
}

/// Idle sessions in which something happened since the last look: ID, and the last event known.
pub fn ended(seen: &Seen, now: &Now) -> Vec<(String, u64)> {
    let all = list(&now.sessions, "sessions").iter().filter(|s| s["state"] == "idle" && s["parent"]["kind"] != "subagent");
    all.filter_map(|s| {
        let (id, last) = (s["session_id"].as_str()?, s["last_seq"].as_u64()?);
        let before = seen.sessions.get(id).copied().unwrap_or(0);
        // The end of a turn is among the last events of an idle session.
        (last > before).then(|| (id.to_string(), before.max(last.saturating_sub(50))))
    })
    .collect()
}

/// Compare with the last look. `how` has the reason why the last turn ended, for the sessions of
/// [`ended`]. Returns the news, and how many requests are open.
pub fn news(seen: &mut Option<Seen>, now: &Now, how: &HashMap<String, String>, clock: u64) -> (Vec<Tell>, usize) {
    // What was there when the app came is no news, except a request that still waits.
    let first = seen.is_none();
    let old = seen.take().unwrap_or_default();
    let mut new = Seen::default();
    let mut out = vec![];

    let sessions = list(&now.sessions, "sessions");
    for s in sessions {
        let id = s["session_id"].as_str().unwrap_or_default();
        new.sessions.insert(id.into(), s["last_seq"].as_u64().unwrap_or(0));
        let text = match how.get(id).map(String::as_str) {
            Some("end_turn") => format!("{} has finished", name(s)),
            Some("error") => format!("{} stopped because of an error", name(s)),
            Some("stuck") => format!("{} stopped, because it did not get any further", name(s)),
            Some("budget") => format!("{} stopped at its limit", name(s)),
            _ => continue,
        };
        if !first {
            out.push(Tell { text, page: page(id) });
        }
    }

    // Approvals, and questions, for which the session waits without one.
    let approvals = list(&now.approvals, "approvals");
    let asks: HashSet<&str> = approvals.iter().filter_map(|a| a["session_id"].as_str()).collect();
    let approvals = approvals.iter().map(|a| (a["request_id"].as_str().unwrap_or_default().to_string(), a, a["lead"].is_string(), "needs your permission"));
    let waits = |s: &&Value| s["state"] == "waiting" && !asks.contains(s["session_id"].as_str().unwrap_or_default());
    let questions = sessions.iter().filter(waits).map(|s| (format!("{} {}", s["session_id"], s["last_seq"]), s, false, "has a question for you"));
    for (key, who, lead, what) in approvals.chain(questions) {
        let (since, mut told) = old.asked.get(&key).copied().unwrap_or((clock, false));
        if !told && clock.saturating_sub(since) >= if lead { LEAD_PATIENCE } else { PATIENCE } {
            told = true;
            out.push(Tell { text: format!("{} {what}", name(who)), page: "#/requests".into() });
        }
        new.asked.insert(key, (since, told));
    }

    for n in list(&now.notifications, "notifications") {
        let id = n["id"].as_str().unwrap_or_default().to_string();
        // The others are told above.
        let told_here = matches!(n["notification_type"].as_str(), Some("scheduled_run_failed" | "budget_exceeded" | "test"));
        if !first && told_here && !old.notifications.contains(&id) {
            let page = n["session_id"].as_str().map_or("#/notifications".into(), page);
            // One thing is told once, and the notification says more.
            out.retain(|t: &Tell| t.page != page || page == "#/notifications");
            out.push(Tell { text: plain(n["message"].as_str().unwrap_or_default()), page });
        }
        new.notifications.insert(id);
    }
    let open = new.asked.len();
    *seen = Some(new);
    (out, open)
}

/// Look once.
pub async fn look(link: &mut Link, seen: &mut Option<Seen>, clock: u64) -> Result<(Vec<Tell>, usize)> {
    let now = Now {
        sessions: link.call("session/list", json!({})).await?,
        approvals: link.call("approval/list", json!({})).await?,
        notifications: link.call("notification/list", json!({})).await?,
    };
    let mut how = HashMap::new();
    if let Some(s) = seen {
        for (id, from) in ended(s, &now) {
            // A session can be gone by now.
            let Ok(r) = link.call("events/read", json!({"session_id": id, "from_seq": from + 1})).await else { continue };
            if let Some(e) = list(&r, "events").iter().rev().find(|e| e["type"] == "turn.finished") {
                how.insert(id, e["reason"].as_str().unwrap_or_default().to_string());
            }
        }
    }
    Ok(news(seen, &now, &how, clock))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now(sessions: Value, approvals: Value, notifications: Value) -> Now {
        Now { sessions: json!({"sessions": sessions}), approvals: json!({"approvals": approvals}), notifications: json!({"notifications": notifications}) }
    }
    fn texts(t: Vec<Tell>) -> Vec<String> {
        t.into_iter().map(|t| format!("{} {}", t.text, t.page)).collect()
    }

    #[test]
    fn an_address_that_is_not_safe_or_not_there_is_an_error() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        rt.block_on(async {
            check(&format!("http://127.0.0.1:{port}")).await.unwrap();
            // Speaks no TLS.
            std::thread::spawn(move || for s in l.incoming() { drop(s); });
            assert!(check(&format!("https://127.0.0.1:{port}")).await.is_err());
            assert!(check("http://127.0.0.1:1").await.is_err());
        });
    }

    #[test]
    fn a_finished_turn_is_told_once_and_not_for_subagents() {
        let at = |state: &str, seq: u64| now(json!([{"session_id": "s-1", "agent": "builder", "state": state, "last_seq": seq}, {"session_id": "s-2", "state": state, "last_seq": seq, "parent": {"kind": "subagent"}}]), json!([]), json!([]));
        let mut seen = None;
        let how = HashMap::from([("s-1".to_string(), "end_turn".to_string())]);
        assert!(news(&mut seen, &at("idle", 4), &how, 0).0.is_empty(), "what was there before is no news");
        assert!(ended(seen.as_ref().unwrap(), &at("running", 5)).is_empty());
        news(&mut seen, &at("running", 9), &HashMap::new(), 3);
        assert_eq!(ended(seen.as_ref().unwrap(), &at("idle", 100)), [("s-1".to_string(), 50)]);
        assert_eq!(texts(news(&mut seen, &at("idle", 100), &how, 6).0), ["builder has finished #/session/s-1"]);
        assert!(ended(seen.as_ref().unwrap(), &at("idle", 100)).is_empty());
        for (reason, said) in [("error", 1), ("budget", 1), ("interrupted", 0), ("shutdown", 0), ("paused", 0)] {
            assert_eq!(news(&mut seen, &at("idle", 101), &HashMap::from([("s-1".into(), reason.into())]), 9).0.len(), said, "{reason}");
        }
    }

    #[test]
    fn requests_are_counted_at_once_and_told_after_a_while() {
        let ask = |lead: Value| now(json!([{"session_id": "s-1", "agent": "a", "state": "waiting", "last_seq": 7}]), json!([{"request_id": "r", "session_id": "s-1", "agent": "a", "lead": lead}]), json!([]));
        let mut seen = None;
        assert_eq!(news(&mut seen, &ask(Value::Null), &HashMap::new(), 10), (vec![], 1));
        assert_eq!(texts(news(&mut seen, &ask(Value::Null), &HashMap::new(), 16).0), ["a needs your permission #/requests"]);
        assert_eq!(news(&mut seen, &ask(Value::Null), &HashMap::new(), 30), (vec![], 1));
        let mut seen = None;
        news(&mut seen, &ask(json!("planner")), &HashMap::new(), 0);
        assert!(news(&mut seen, &ask(json!("planner")), &HashMap::new(), 119).0.is_empty());
        assert_eq!(news(&mut seen, &ask(json!("planner")), &HashMap::new(), 120).0.len(), 1);
        let question = now(json!([{"session_id": "s-1", "state": "waiting", "last_seq": 7}]), json!([]), json!([]));
        assert_eq!(news(&mut seen, &question, &HashMap::new(), 200), (vec![], 1));
        assert_eq!(texts(news(&mut seen, &question, &HashMap::new(), 206).0), ["A session has a question for you #/requests"]);
    }

    #[test]
    fn a_failed_schedule_is_told_once_and_names_stay_harmless() {
        let failed = json!({"id": "n1", "notification_type": "scheduled_run_failed", "message": "The run of report\u{202e}\n failed", "session_id": "s-1"});
        let at = |seq: u64, notifications: Value| now(json!([{"session_id": "s-1", "name": "x", "state": "idle", "last_seq": seq}]), json!([]), notifications);
        let mut seen = None;
        news(&mut seen, &at(1, json!([])), &HashMap::new(), 0);
        let both = news(&mut seen, &at(2, json!([failed, {"id": "n2", "notification_type": "permission_prompt", "message": "x"}])), &HashMap::from([("s-1".into(), "error".into())]), 3).0;
        assert_eq!(texts(both), ["The run of report failed #/session/s-1"]);
        assert_eq!(page("../../x"), "#/team");
        assert_eq!(name(&json!({"name": "\u{0007}"})), "A session");
    }
}

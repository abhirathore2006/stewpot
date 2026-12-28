//! Agent2Agent, client side (ADP-5): Stewpot gives work to an agent on another computer.
//!
//! It speaks A2A 1.0 in its JSON-RPC form. What the agent may do here is nothing: it gets the words of
//! its task, and answers.
//!
//! | From the agent                      | Here                                               |
//! |-------------------------------------|----------------------------------------------------|
//! | artifacts, a direct message         | the text of the turn                               |
//! | the message of a working task       | thoughts of the turn                               |
//! | `INPUT_REQUIRED`                    | a question to the user; when nobody can answer, the turn ends with it, and the next message goes to the same task |
//! | `AUTH_REQUIRED`                     | the user is told, and says whether to go on waiting. Nothing is signed in to from here |
//! | files and links                     | named, never fetched                               |
//!
//! It is not trusted. Requests go to the server the user named and nowhere else, redirects are not
//! followed, and what comes back is limited in size, number and time.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::Url;
use serde_json::{json, Value};
use stewpot_core::external_agents::{ExternalAnswer, ExternalDriver, ExternalEnd, ExternalHost, ExternalRemote, ExternalStart, ExternalTalk, DEPTH_HEADER};
use stewpot_core::questions::tidy;
use tokio_util::sync::CancellationToken;

use crate::a2a::{error_code, method, AGENT_CARD_PATH};
use crate::a2a_card::{self, Card, VERSION};
use crate::acp_client::AcpDriver;

const MAX_CARD: usize = 1024 * 1024;
/// Longest answer, and longest event of a stream.
const MAX_BODY: usize = 12 * 1024 * 1024;
/// Events in one turn.
const MAX_EVENTS: u64 = 100_000;
/// Artifacts in one turn, as each is remembered.
const MAX_ARTIFACTS: usize = 1000;
/// Questions in one turn.
const MAX_QUESTIONS: usize = 10;
const MAX_QUESTION: usize = 4000;

/// How long things may take.
#[derive(Clone, Copy, Debug)]
pub struct A2aDriver {
    /// A request that is not streamed. Also how long a stream may be silent before it is opened again.
    pub request: Duration,
    /// How long nothing may change in a task.
    pub silence: Duration,
    /// How long telling it to stop may take.
    pub stop: Duration,
    /// Between two looks at a task that is not streamed. It grows to ten times this.
    pub look: Duration,
    /// How often a connection is tried again without anything new.
    pub tries: u32,
}

impl Default for A2aDriver {
    fn default() -> Self {
        A2aDriver { request: Duration::from_secs(300), silence: Duration::from_secs(1800), stop: Duration::from_secs(5), look: Duration::from_secs(1), tries: 5 }
    }
}

/// Both kinds of external agents: programs over ACP and remote ones over A2A.
#[derive(Default)]
pub struct ExternalAgents {
    /// Programs on this computer.
    pub acp: AcpDriver,
    /// Agents on others.
    pub a2a: A2aDriver,
}

#[async_trait]
impl ExternalDriver for ExternalAgents {
    async fn open(&self, start: ExternalStart) -> Result<Arc<dyn ExternalTalk>, String> {
        self.acp.open(start).await
    }

    fn reach(&self, to: ExternalRemote) -> Result<Arc<dyn ExternalTalk>, String> {
        Ok(Arc::new(Talk { to, times: self.a2a, card: tokio::sync::OnceCell::new(), at: Mutex::default(), open: AtomicBool::new(true), next: AtomicU64::new(1) }))
    }
}

/// Where the conversation is.
#[derive(Clone, Default)]
struct At {
    context: Option<String>,
    /// The task that is not over.
    task: Option<String>,
    /// What marks the question it waits with, so that the same one is not asked twice.
    asked: Option<String>,
}

struct Talk {
    to: ExternalRemote,
    times: A2aDriver,
    card: tokio::sync::OnceCell<Card>,
    at: Mutex<At>,
    open: AtomicBool,
    next: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why a request came to nothing.
#[derive(Debug)]
enum Fault {
    /// Trying again may help.
    Broken(String),
    Final(String),
    /// The agent's own error.
    Said(i64, String),
}

impl From<Fault> for String {
    fn from(f: Fault) -> String {
        match f {
            Fault::Broken(s) | Fault::Final(s) => s,
            Fault::Said(code, s) => format!("it answered with the error {code}: {s}"),
        }
    }
}

/// How a task stands when it goes no further by itself.
#[derive(Debug, PartialEq)]
enum Rest {
    Done,
    Failed(String),
    Canceled,
    Rejected(String),
    /// It waits for words of the user, or (`true`) for a sign-in somewhere else.
    Asks(String, bool),
}

/// What it said in this turn, so that a repeated state is not said twice.
#[derive(Default)]
struct Heard {
    artifacts: HashMap<String, String>,
    current: Option<String>,
    status: Option<String>,
    spoke: bool,
    events: u64,
}

/// Lines of an event stream, put together to events.
#[derive(Default)]
struct Events {
    buf: Vec<u8>,
    /// So much of `buf` has no end of a line.
    looked: usize,
    data: String,
    any: bool,
}

impl Events {
    /// Take bytes, and return the events that are whole.
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, Fault> {
        self.buf.extend_from_slice(bytes);
        let mut out = vec![];
        let mut from = 0;
        while let Some(n) = self.buf[self.looked..].iter().position(|b| *b == b'\n') {
            let end = self.looked + n;
            let line = self.buf[from..end].strip_suffix(b"\r").unwrap_or(&self.buf[from..end]);
            if line.is_empty() {
                if std::mem::take(&mut self.any) {
                    out.push(std::mem::take(&mut self.data));
                }
            } else if let Some(d) = line.strip_prefix(b"data:") {
                if self.any {
                    self.data.push('\n');
                }
                self.any = true;
                self.data.push_str(&String::from_utf8_lossy(d.strip_prefix(b" ").unwrap_or(d)));
            }
            from = end + 1;
            self.looked = from;
        }
        self.buf.drain(..from);
        self.looked = self.buf.len();
        if self.buf.len() + self.data.len() > MAX_BODY {
            return Err(Fault::Final(format!("it sent an event of more than {MAX_BODY} bytes")));
        }
        Ok(out)
    }
}

/// The words in parts. Files are only named.
fn words(parts: &Value) -> String {
    let one = |p: &Value| {
        if let Some(t) = p["text"].as_str() {
            return Some(t.to_string());
        }
        if let Some(d) = p.get("data") {
            return Some(format!("```json\n{d}\n```"));
        }
        let what = match (p["url"].as_str(), p.get("raw")) {
            (Some(u), _) => format!("at {}, not loaded", tidy(u, 500)),
            (None, Some(_)) => "not kept".into(),
            _ => return None,
        };
        Some(format!("(a file{}: {what})", p["filename"].as_str().map(|n| format!(" \"{}\"", tidy(n, 200))).unwrap_or_default()))
    };
    parts.as_array().into_iter().flatten().filter_map(one).collect::<Vec<_>>().join("")
}

impl Heard {
    fn say(&mut self, host: &dyn ExternalHost, text: &str) {
        if !text.is_empty() {
            self.spoke = true;
            host.text(text, false);
        }
    }

    fn artifact(&mut self, host: &dyn ExternalHost, a: &Value, append: bool) -> Result<(), Fault> {
        let id = a["artifactId"].as_str().unwrap_or_default().to_string();
        if !self.artifacts.contains_key(&id) && self.artifacts.len() >= MAX_ARTIFACTS {
            return Err(Fault::Final(format!("it made more than {MAX_ARTIFACTS} artifacts in one turn")));
        }
        let text = words(&a["parts"]);
        let before = self.artifacts.entry(id.clone()).or_default();
        // After a break the whole state comes again, so only what is new is said.
        let (new, fresh) = match text.strip_prefix(before.as_str()) {
            _ if append => (text.clone(), false),
            Some(rest) => (rest.to_string(), before.is_empty()),
            None => (text.clone(), true),
        };
        if append { before.push_str(&text) } else { *before = text }
        if new.is_empty() {
            return Ok(());
        }
        if self.spoke && (fresh || self.current.as_ref() != Some(&id)) {
            host.text("\n\n", false);
        }
        self.current = Some(id);
        self.say(host, &new);
        Ok(())
    }

    /// The state of a task. `asked`: the question that was answered already.
    fn status(&mut self, host: &dyn ExternalHost, s: &Value, asked: Option<&str>) -> Option<Rest> {
        let text = words(&s["message"]["parts"]);
        let mark = mark(s);
        let new = self.status.as_ref() != Some(&mark);
        self.status = Some(mark.clone());
        let or = |other: &str| if text.trim().is_empty() { other.to_string() } else { tidy(&text, MAX_QUESTION) };
        match s["state"].as_str().unwrap_or_default() {
            "TASK_STATE_COMPLETED" => {
                // Its last words are the answer, unless it gave the same as an artifact.
                if !text.trim().is_empty() && !self.artifacts.values().any(|a| a.trim() == text.trim()) {
                    if self.spoke {
                        host.text("\n\n", false);
                    }
                    self.say(host, &text);
                }
                Some(Rest::Done)
            }
            "TASK_STATE_FAILED" => Some(Rest::Failed(or("it did not say why"))),
            "TASK_STATE_CANCELED" => Some(Rest::Canceled),
            "TASK_STATE_REJECTED" => Some(Rest::Rejected(or("it did not say why"))),
            "TASK_STATE_INPUT_REQUIRED" if asked != Some(&mark) => Some(Rest::Asks(or("It wants to know more, but does not say what."), false)),
            "TASK_STATE_AUTH_REQUIRED" if asked != Some(&mark) => Some(Rest::Asks(or("It does not say what for."), true)),
            _ => {
                if new && !text.trim().is_empty() {
                    host.text(&format!("{text}\n"), true);
                }
                None
            }
        }
    }
}

/// Tells one state of a task from another.
fn mark(s: &Value) -> String {
    format!("{} {} {} {}", s["state"], s["timestamp"], s["message"]["messageId"], words(&s["message"]["parts"]).chars().take(200).collect::<String>())
}

/// Read an answer, but not without end.
async fn limited(mut r: reqwest::Response, max: usize) -> Result<Vec<u8>, Fault> {
    let mut out = vec![];
    while let Some(b) = r.chunk().await.map_err(|e| Fault::Broken(stewpot_net::cause(&e)))? {
        out.extend_from_slice(&b);
        if out.len() > max {
            return Err(Fault::Final(format!("its answer is longer than {max} bytes")));
        }
    }
    Ok(out)
}

impl Talk {
    /// One request to the user's server. `stream`: the answer may go on for long.
    async fn send(&self, url: &Url, body: Option<Value>, trace: Option<&str>, stream: bool, time: Duration) -> Result<reqwest::Response, Fault> {
        let place = if self.to.name.starts_with("plugin.") { "internal = true at the setting for its host, in its plugin".into() } else { format!("allow_internal = true in [external_agents.{}]", self.to.name) };
        let ours = |e: String| Fault::Final(e.replace("--allow-internal", &place));
        let (url, http) = match stream {
            true => stewpot_net::guarded_long(url.as_str(), self.to.allow_internal, time),
            false => stewpot_net::guarded(url.as_str(), self.to.allow_internal, time),
        }
        .map_err(ours)?;
        let mut r = match body {
            Some(b) => http.post(url).header("content-type", "application/json").body(b.to_string()),
            None => http.get(url),
        };
        r = r.header("a2a-version", VERSION).header("accept", if stream { "text/event-stream" } else { "application/json" }).header(DEPTH_HEADER, self.to.depth.to_string());
        if let Some((name, value)) = &self.to.key {
            let mut v = reqwest::header::HeaderValue::from_str(value).map_err(|_| Fault::Final("its key has characters that cannot be sent".into()))?;
            v.set_sensitive(true);
            r = r.header(name, v);
        }
        if let Some(t) = trace {
            r = r.header("traceparent", t);
        }
        let r = r.send().await.map_err(|e| {
            let why = stewpot_net::cause(&e);
            // Refused by our own rule: trying again does not help.
            if why.contains("--allow-internal") || why.contains("https://") { ours(why) } else { Fault::Broken(why) }
        })?;
        match r.status().as_u16() {
            200..=299 => Ok(r),
            300..=399 => Err(Fault::Final("it answered with a redirect, which Stewpot does not follow. Set the address it really has".into())),
            401 | 403 => Err(Fault::Final(match self.to.key {
                Some(_) => "it refused the key in key_file".into(),
                None => "it wants a key; put one in a file and name that as key_file".into(),
            })),
            s @ (408 | 429 | 500..=599) => Err(Fault::Broken(format!("it answered with the HTTP status {s}"))),
            s => Err(Fault::Final(format!("it answered with the HTTP status {s}"))),
        }
    }

    async fn card(&self, host: Option<&dyn ExternalHost>) -> Result<&Card, Fault> {
        self.card
            .get_or_try_init(|| async {
                let mut url = Url::parse(&self.to.url).map_err(|_| Fault::Final("url is not a web address".into()))?;
                if url.path() == "/" {
                    url.set_path(AGENT_CARD_PATH);
                }
                let r = self.send(&url, None, None, false, self.times.request.min(Duration::from_secs(30))).await;
                let r = r.map_err(|f| Fault::Final(format!("its agent card could not be read: {}", String::from(f))))?;
                let v: Value = serde_json::from_slice(&limited(r, MAX_CARD).await?).map_err(|_| Fault::Final("its agent card is not JSON".into()))?;
                let card = a2a_card::read(&v, &url, self.to.endpoint.as_deref(), self.to.card_keys.as_deref()).map_err(Fault::Final)?;
                if let Some(h) = host {
                    h.note(&format!("The remote agent {}: {}.", self.to.name, card.about));
                }
                Ok(card)
            })
            .await
    }

    fn request(&self, card: &Card, method: &str, mut params: Value) -> (Value, Value) {
        let id = json!(self.next.fetch_add(1, Ordering::Relaxed));
        if let Some(t) = &card.tenant {
            params["tenant"] = json!(t);
        }
        (id.clone(), json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
    }

    /// The result in an answer to the request `id`.
    fn result(id: &Value, text: &[u8]) -> Result<Value, Fault> {
        let mut v: Value = serde_json::from_slice(text).map_err(|_| Fault::Final("its answer is not JSON".into()))?;
        if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
            return Err(Fault::Said(e["code"].as_i64().unwrap_or(0), tidy(e["message"].as_str().unwrap_or("(no message)"), 500)));
        }
        if v["id"] != *id {
            return Err(Fault::Final("its answer is to another request".into()));
        }
        match v.get_mut("result").map(Value::take) {
            Some(r) if r.is_object() => Ok(r),
            _ => Err(Fault::Final("its answer has no result".into())),
        }
    }

    async fn call(&self, card: &Card, method: &str, params: Value, trace: Option<&str>, time: Duration) -> Result<Value, Fault> {
        let (id, body) = self.request(card, method, params);
        let r = self.send(&card.url, Some(body), trace, false, time).await?;
        Self::result(&id, &limited(r, MAX_BODY).await?)
    }

    /// A task, message or update. Returns how it stands when it goes no further.
    fn take(&self, v: &Value, heard: &mut Heard, host: &dyn ExternalHost) -> Result<Option<Rest>, Fault> {
        heard.events += 1;
        if heard.events > MAX_EVENTS {
            return Err(Fault::Final(format!("it sent more than {MAX_EVENTS} events in one turn")));
        }
        if let Some(m) = v.get("message") {
            if let Some(c) = m["contextId"].as_str().filter(|c| !c.is_empty() && c.len() <= 1000) {
                lock(&self.at).context = Some(c.into());
            }
            heard.say(host, &words(&m["parts"]));
            return Ok(Some(Rest::Done));
        }
        Ok(if let Some(t) = v.get("task") {
            self.of(&t["id"], &t["contextId"])?;
            for a in t["artifacts"].as_array().into_iter().flatten() {
                heard.artifact(host, a, false)?;
            }
            self.stands(heard, host, &t["status"])
        } else if let Some(u) = v.get("artifactUpdate") {
            self.of(&u["taskId"], &u["contextId"])?;
            heard.artifact(host, &u["artifact"], u["append"] == true)?;
            None
        } else if let Some(u) = v.get("statusUpdate") {
            self.of(&u["taskId"], &u["contextId"])?;
            self.stands(heard, host, &u["status"])
        } else {
            // Something of a later version.
            None
        })
    }

    fn stands(&self, heard: &mut Heard, host: &dyn ExternalHost, status: &Value) -> Option<Rest> {
        let mut at = lock(&self.at);
        let rest = heard.status(host, status, at.asked.as_deref());
        match &rest {
            Some(Rest::Asks(..)) => at.asked = Some(mark(status)),
            Some(_) => (at.task, at.asked) = (None, None),
            // It went on, so the same words are a new question.
            None if at.asked.as_deref() != Some(&mark(status)) => at.asked = None,
            None => {}
        }
        rest
    }

    /// Note the task the first time, and refuse news of another one.
    fn of(&self, task: &Value, context: &Value) -> Result<(), Fault> {
        let id = |v: &Value| v.as_str().filter(|s| !s.is_empty() && s.len() <= 1000).map(String::from);
        let task = id(task).ok_or_else(|| Fault::Final("it did not say which task it speaks of".into()))?;
        let mut at = lock(&self.at);
        if at.task.get_or_insert_with(|| task.clone()) != &task {
            return Err(Fault::Final("it sent news of another task".into()));
        }
        if let Some(c) = id(context) {
            at.context = Some(c);
        }
        Ok(())
    }

    /// Follow a stream until the task rests, or the stream ends.
    async fn stream(&self, card: &Card, method: &str, params: Value, trace: Option<&str>, heard: &mut Heard, host: &dyn ExternalHost) -> Result<Option<Rest>, Fault> {
        let (id, body) = self.request(card, method, params);
        let mut r = self.send(&card.url, Some(body), trace, true, self.times.request).await?;
        let kind = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
        if !kind.starts_with("text/event-stream") {
            // An error comes as plain JSON.
            let v = Self::result(&id, &limited(r, MAX_BODY).await?)?;
            return self.take(&v, heard, host);
        }
        let mut events = Events::default();
        loop {
            let Some(b) = r.chunk().await.map_err(|e| Fault::Broken(stewpot_net::cause(&e)))? else { return Ok(None) };
            for e in events.push(&b)? {
                if let Some(rest) = self.take(&Self::result(&id, e.as_bytes())?, heard, host)? {
                    return Ok(Some(rest));
                }
            }
        }
    }

    /// Say something to it, and follow what it does until it rests.
    async fn exchange(&self, card: &Card, text: &str, trace: Option<&str>, heard: &mut Heard, host: &dyn ExternalHost) -> Result<Rest, Fault> {
        let at = lock(&self.at).clone();
        let mut message = json!({"messageId": stewpot_core::ids::new_id("msg"), "role": "ROLE_USER", "parts": [{"text": text}]});
        for (k, v) in [("taskId", &at.task), ("contextId", &at.context)] {
            if let Some(v) = v {
                message[k] = json!(v);
            }
        }
        let config = json!({"acceptedOutputModes": ["text/plain", "text/markdown", "application/json"]});
        let mut params = json!({"message": message, "configuration": config});
        let (mut streaming, began) = (card.streaming, heard.events);
        let first = match streaming {
            true => self.stream(card, method::V1_STREAM, params, trace, heard, host).await,
            false => {
                params["configuration"]["returnImmediately"] = json!(true);
                let r = self.call(card, method::V1_SEND, params, trace, self.times.request).await;
                r.and_then(|v| self.take(&v, heard, host))
            }
        };
        match first {
            Ok(Some(rest)) => return Ok(rest),
            // It has the task, so it is asked how that goes on. Sending again could start a second one.
            Ok(None) | Err(Fault::Broken(_)) if lock(&self.at).task.is_some() && heard.events > began => {}
            Ok(None) => return Err(Fault::Final("it ended the answer without one".into())),
            Err(Fault::Broken(why)) => return Err(Fault::Final(format!("{why}. It may have got the task all the same"))),
            Err(f) => return Err(f),
        }
        let (mut failed, mut wait) = (0, self.times.look);
        let (mut changed, mut before) = (Instant::now(), None);
        loop {
            tokio::time::sleep(wait).await;
            let Some(task) = lock(&self.at).task.clone() else { return Err(Fault::Final("it lost the task".into())) };
            let seen = heard.events;
            let got = match streaming {
                true => self.stream(card, method::V1_SUBSCRIBE, json!({"id": task}), trace, heard, host).await,
                false => match self.call(card, method::V1_GET, json!({"id": task, "historyLength": 0}), trace, self.times.request).await {
                    Ok(t) => {
                        let now = Some(stewpot_core::ids::sha256_hex(t.to_string().as_bytes()));
                        if now != before {
                            (changed, before) = (Instant::now(), now);
                        }
                        self.take(&json!({"task": t}), heard, host)
                    }
                    Err(f) => Err(f),
                },
            };
            match got {
                Ok(Some(rest)) => return Ok(rest),
                Ok(None) if streaming => {
                    // One event is only the state it had before.
                    failed = if heard.events > seen + 1 { 0 } else { failed + 1 };
                    streaming = failed < self.times.tries;
                }
                Ok(None) => failed = 0,
                // Also when the task ended just now: then there is nothing to subscribe to.
                Err(Fault::Said(error_code::UNSUPPORTED_OPERATION | -32601, _)) if streaming => streaming = false,
                Err(Fault::Broken(why)) => {
                    failed += 1;
                    if failed >= self.times.tries {
                        return Err(Fault::Broken(format!("the connection broke {failed} times: {why}")));
                    }
                }
                Err(f) => return Err(f),
            }
            if streaming && heard.events > seen + 1 {
                changed = Instant::now();
            }
            if changed.elapsed() > self.times.silence {
                return Err(Fault::Final(format!("nothing changed for {} seconds", self.times.silence.as_secs())));
            }
            wait = (wait * 3 / 2).min(self.times.look * 10);
        }
    }

    async fn work(&self, text: String, host: &dyn ExternalHost) -> Result<ExternalEnd, String> {
        let card = self.card(Some(host)).await?;
        let trace = host.trace();
        let mut heard = Heard::default();
        let mut text = text;
        for _ in 0..MAX_QUESTIONS {
            let rest = self.exchange(card, &text, trace.as_deref(), &mut heard, host).await?;
            let (question, elsewhere) = match rest {
                Rest::Done => return Ok(ExternalEnd::Done),
                Rest::Canceled => return Ok(ExternalEnd::Stopped),
                Rest::Failed(why) => return Err(why),
                Rest::Rejected(why) => {
                    heard.say(host, &why);
                    return Ok(ExternalEnd::Declined);
                }
                Rest::Asks(q, elsewhere) => (q, elsewhere),
            };
            text = match host.ask(&question, elsewhere).await {
                ExternalAnswer::Said(t) => t,
                ExternalAnswer::No => return Err("you did not want to give what it asked for, so it was told to stop".into()),
                ExternalAnswer::Stopped => return Ok(ExternalEnd::Stopped),
                ExternalAnswer::Nobody => {
                    if heard.spoke {
                        host.text("\n\n", false);
                    }
                    heard.say(host, &format!("{} It says: {question}", if elsewhere { "It waits for a permission that it has to get elsewhere." } else { "It cannot go on without an answer." }));
                    return Ok(ExternalEnd::Done);
                }
            };
            // The state may come again. Then it is not a new question.
            heard.status = None;
        }
        Err(format!("it asked more than {MAX_QUESTIONS} times in one turn"))
    }

    /// Tell it to stop, if it works on something.
    async fn cancel(&self) {
        let Some(task) = lock(&self.at).task.take() else { return };
        let Some(card) = self.card.get() else { return };
        let told = self.call(card, method::V1_CANCEL, json!({"id": task}), None, self.times.stop);
        // Nothing depends on the answer.
        let _ = tokio::time::timeout(self.times.stop, told).await;
    }
}

#[async_trait]
impl ExternalTalk for Talk {
    async fn say(&self, text: String, host: Arc<dyn ExternalHost>, cancel: CancellationToken) -> Result<ExternalEnd, String> {
        let r = tokio::select! {
            r = self.work(text, &*host) => r,
            _ = cancel.cancelled() => Ok(ExternalEnd::Stopped),
        };
        if cancel.is_cancelled() || r.is_err() {
            self.cancel().await;
        }
        if r.is_err() {
            self.open.store(false, Ordering::Relaxed);
        }
        r
    }

    fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }

    async fn close(&self) {
        self.open.store(false, Ordering::Relaxed);
        self.cancel().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_come_in_any_pieces() {
        let text = ": hi\r\n\r\nevent: x\ndata: one\ndata:two\n\nid: 1\n\ndata: \u{e9}\r\n\r\ndata: not whole\n";
        for size in 1..text.len() {
            let mut e = Events::default();
            let got: Vec<String> = text.as_bytes().chunks(size).flat_map(|c| e.push(c).unwrap()).collect();
            assert_eq!(got, ["one\ntwo", "\u{e9}"], "{size}");
        }
        // One without end is refused, and does not take ever longer to look at.
        let (mut e, began) = (Events::default(), Instant::now());
        let refused = (0..MAX_BODY / 1000 + 1).any(|_| e.push(&[b'x'; 1000]).is_err());
        assert!(refused && began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    }
}

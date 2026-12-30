//! Agent Client Protocol, client side (ADP-11): Stewpot starts another agent and gives it work.
//!
//! The agent is a program that speaks ACP version 1 on its standard input and output. This module
//! only speaks the protocol; what the agent may do is decided behind
//! [`ExternalHost`](stewpot_core::external_agents::ExternalHost).
//!
//! | From the agent                      | Here                                               |
//! |-------------------------------------|----------------------------------------------------|
//! | `agent_message_chunk`, `agent_thought_chunk` | text and thoughts of the turn             |
//! | `tool_call`, `tool_call_update`     | a call it made by itself, written down             |
//! | `session/request_permission`        | [`may`](ExternalHost::may); only ever answered with an option for this once |
//! | `fs/read_text_file`, `fs/write_text_file` | [`read`](ExternalHost::read), [`write`](ExternalHost::write) |
//! | `terminal/*`                        | [`run`](ExternalHost::run)                          |
//! | `token_usage`, `usage_update` and the `usage` of an answer | [`used`](ExternalHost::used) |
//!
//! It gets Stewpot's own tools as an MCP server, `tool_bridge`, whose command joins two pipes. The
//! protocol has every agent support servers that are commands.
//!
//! It is not trusted. What it sends is limited in size and number, a request outside a turn is
//! refused, and one that hangs or breaks the protocol is ended with all it started.

use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};
#[cfg(unix)]
use stewpot_core::limits::{end_all, ended, watch_server};
use stewpot_core::limits::{kill_group, on_lasting_thread, Over};
use stewpot_core::external_agents::{quoted, ExternalAsk, ExternalCan, ExternalDriver, ExternalEnd, ExternalHost, ExternalMode, ExternalRan, ExternalReport, ExternalStart, ExternalTalk};
use stewpot_protocol::Usage;
use stewpot_server::{FrameReader, Inbound, LineReader};
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, watch, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::acp::{field, method, permission, status, stop, update, ACP_PROTOCOL_VERSION};

/// Longest message it may send.
const MAX_LINE: usize = 12 * 1024 * 1024;
/// Messages it may send in one turn, and between turns.
const MAX_MESSAGES: u64 = 200_000;
const MAX_IDLE_MESSAGES: u64 = 10_000;
/// Requests of its that are worked on at once, and those that may wait besides.
const ACTIVE: usize = 8;
const WAITING: usize = 32;
/// Commands it may have running or not yet let go of.
const MAX_TERMINALS: usize = 32;
/// Calls that are remembered, to know what a later message about them means.
const MAX_CALLS: usize = 1000;
/// Input of a call that is kept.
const MAX_INPUT: usize = 256 * 1024;
const STDERR_LINES: usize = 20;
/// Signed in is what it is not.
const AUTH_REQUIRED: i64 = -32000;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Starts agents that speak ACP.
#[derive(Clone, Copy, Debug)]
pub struct AcpDriver {
    /// Longest time for its handshake.
    pub handshake: Duration,
    /// Longest time for it to open a conversation.
    pub opening: Duration,
    /// Longest silence while it works and waits for nothing from here.
    pub silence: Duration,
    /// Longest time for it to stop when told to.
    pub stopping: Duration,
    /// How long a call of one of Stewpot's tools is waited for before it is answered with an ID. Programs
    /// give up on a tool after a time of their own, some after a minute.
    pub patience: Duration,
}

impl Default for AcpDriver {
    fn default() -> Self {
        AcpDriver { handshake: Duration::from_secs(60), opening: Duration::from_secs(120), silence: Duration::from_secs(1800), stopping: Duration::from_secs(8), patience: Duration::from_secs(45) }
    }
}

/// A command it started here.
struct Terminal {
    stop: CancellationToken,
    ran: watch::Receiver<Option<ExternalRan>>,
    limit: usize,
}

#[derive(Clone, Default)]
struct Call {
    title: String,
    kind: String,
    paths: Vec<String>,
    input: Value,
    too_long: bool,
    output: String,
}

/// The turn that runs.
struct Turn {
    host: Arc<dyn ExternalHost>,
    over: CancellationToken,
    calls: HashMap<String, Call>,
    terminals: HashMap<String, Terminal>,
    said_by: Option<String>,
    measured: bool,
}

/// What the program answers: a result, or a code and a message.
type Answer = Result<Value, (i64, String)>;

struct Peer {
    name: String,
    can: ExternalCan,
    cwd: String,
    out: mpsc::Sender<String>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Answer>>>,
    next: AtomicU64,
    session: OnceLock<String>,
    mode: Option<ExternalMode>,
    /// The mode it is in, as last heard, and whether that has to be the right one by now.
    mode_now: Mutex<(Option<String>, bool)>,
    turn: Mutex<Option<Turn>>,
    /// Cost of the whole conversation, as last reported.
    cost: Mutex<f64>,
    messages: AtomicU64,
    asked: Arc<AtomicUsize>,
    slots: Arc<Semaphore>,
    heard: Mutex<Instant>,
    closed: watch::Sender<Option<String>>,
    /// Cancelled with that.
    gone: CancellationToken,
}

#[cfg(unix)]
struct Speaks(Arc<Peer>);

#[cfg(unix)]
impl crate::tool_bridge::Conversation for Speaks {
    fn running(&self) -> Option<crate::tool_bridge::Running> {
        let turn = lock(&self.0.turn);
        let t = turn.as_ref().filter(|t| !t.over.is_cancelled())?;
        self.0.asked.fetch_add(1, Ordering::SeqCst);
        Some(crate::tool_bridge::Running { host: t.host.clone(), over: t.over.clone(), open: Box::new(Asked(self.0.asked.clone())) })
    }
    fn heard(&self) -> bool {
        *lock(&self.0.heard) = Instant::now();
        let most = if lock(&self.0.turn).is_some() { MAX_MESSAGES } else { MAX_IDLE_MESSAGES };
        let few = self.0.messages.fetch_add(1, Ordering::SeqCst) <= most;
        if !few {
            self.0.end("it sent too many messages".into());
        }
        few
    }
    fn ended(&self) -> CancellationToken {
        self.0.gone.clone()
    }
}

/// Counts a request as open until it is answered.
struct Asked(Arc<AtomicUsize>);

impl Drop for Asked {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Peer {
    fn end(&self, why: String) {
        self.closed.send_if_modified(|c| {
            let first = c.is_none();
            c.get_or_insert(why);
            first
        });
        self.gone.cancel();
        lock(&self.pending).clear();
    }

    fn why_closed(&self) -> String {
        self.closed.borrow().clone().unwrap_or_else(|| "it ended".into())
    }

    /// Never waits: a program that does not read what it is sent is ended.
    fn send(&self, v: Value) {
        if self.out.try_send(format!("{v}\n")).is_err() {
            self.end("it does not read what it is sent".into());
        }
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn ask(&self, method: &str, params: Value) -> oneshot::Receiver<Answer> {
        let (tx, rx) = oneshot::channel();
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        lock(&self.pending).insert(id, tx);
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        // Whoever closes it empties `pending`; it may have done so before this was put there.
        if self.closed.borrow().is_some() {
            lock(&self.pending).clear();
        }
        rx
    }

    async fn call(&self, method: &str, params: Value, within: Duration) -> Result<Value, String> {
        match tokio::time::timeout(within, self.ask(method, params)).await {
            Err(_) => Err(format!("it did not answer {method} within {} s", within.as_secs())),
            Ok(Err(_)) => Err(self.why_closed()),
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err((AUTH_REQUIRED, m)))) => Err(format!("it is not signed in ({}). Stewpot does not sign in for it: start {} yourself once, or give it the key it needs", cut(&m, 500), self.name)),
            Ok(Ok(Err((code, m)))) => Err(format!("{method} failed: {} ({code})", cut(&m, 1000))),
        }
    }

    /// One line of the program's.
    fn take(self: &Arc<Self>, line: &str) {
        *lock(&self.heard) = Instant::now();
        let n = self.messages.fetch_add(1, Ordering::SeqCst);
        let busy = lock(&self.turn).is_some();
        if n > if busy { MAX_MESSAGES } else { MAX_IDLE_MESSAGES } {
            return self.end("it sent too many messages".into());
        }
        let Ok(mut v) = serde_json::from_str::<Value>(line) else {
            tracing::debug!(agent = %self.name, "not JSON on its standard output");
            return;
        };
        let id = v.get("id").cloned().filter(|i| !i.is_null());
        let method = v["method"].as_str().map(str::to_string);
        match (method, id) {
            (Some(m), Some(id)) => self.request(id, &m, v["params"].take()),
            (Some(m), None) if m == method::SESSION_UPDATE => {
                let params = v["params"].take();
                if self.ours(&params) {
                    self.update(&params["update"]);
                }
            }
            (Some(_), None) => {}
            (None, Some(id)) => {
                let Some(tx) = id.as_u64().and_then(|i| lock(&self.pending).remove(&i)) else { return };
                // The answer that opens the session. Known at once, as the next line may be about it.
                if let Some(s) = v["result"][field::SESSION_ID].as_str().filter(|s| !s.is_empty() && s.len() <= 1024) {
                    let _ = self.session.set(s.into());
                    if let Some(m) = v["result"]["modes"][field::CURRENT_MODE_ID].as_str() {
                        *lock(&self.mode_now) = (Some(m.into()), self.mode.as_ref().is_some_and(|w| w.want == m));
                    }
                }
                let _ = tx.send(match v.get("error").filter(|e| !e.is_null()) {
                    Some(e) => {
                        let detail = e["data"]["details"].as_str().or(e["data"]["message"].as_str()).map(|d| format!(": {d}")).unwrap_or_default();
                        Err((e["code"].as_i64().unwrap_or(0), format!("{}{detail}", e["message"].as_str().unwrap_or("no reason given"))))
                    }
                    None => Ok(v["result"].take()),
                });
            }
            (None, None) => {}
        }
    }

    fn ours(&self, params: &Value) -> bool {
        self.session.get().is_some_and(|s| params[field::SESSION_ID] == s.as_str())
    }

    fn update(&self, u: &Value) {
        let kind = u[field::SESSION_UPDATE].as_str().unwrap_or_default();
        if kind == update::CURRENT_MODE_UPDATE {
            // Also between turns, as the next one would run in that mode.
            let now = u[field::CURRENT_MODE_ID].as_str().unwrap_or_default();
            let mut is = lock(&self.mode_now);
            is.0 = Some(now.into());
            if is.1 && self.mode.as_ref().is_some_and(|m| !m.holds(now)) {
                self.end(format!("it left the mode it has to work in, for {}", cut(now, 100)));
            }
            return;
        }
        let mut turn = lock(&self.turn);
        if kind == "usage_update" {
            // The cost of the conversation until now, not of the last call.
            let c = &u["cost"];
            if let Some(now) = c["amount"].as_f64().filter(|a| a.is_finite() && (0.0..1e6).contains(a) && c["currency"] == "USD") {
                let mut before = lock(&self.cost);
                let more = now - *before;
                *before = now;
                if let Some(t) = turn.as_ref().filter(|_| more > 0.0) {
                    t.host.used(Usage { cost_usd: Some(more), ..Default::default() });
                }
            }
            return;
        }
        // What it says between turns belongs to none.
        let Some(t) = turn.as_mut() else { return };
        match kind {
            update::AGENT_MESSAGE_CHUNK | update::AGENT_THOUGHT_CHUNK => {
                let Some(text) = u["content"]["text"].as_str() else { return };
                let thinking = kind == update::AGENT_THOUGHT_CHUNK;
                if !thinking {
                    let by = u["messageId"].as_str().map(|s| cut(s, 200));
                    if by.is_some() && t.said_by.is_some() && t.said_by != by {
                        t.host.text("\n\n", false);
                    }
                    t.said_by = by.or(t.said_by.take());
                }
                t.host.text(text, thinking);
            }
            update::TOOL_CALL | update::TOOL_CALL_UPDATE => {
                t.said_by = None;
                let Some(id) = u[field::TOOL_CALL_ID].as_str().filter(|i| !i.is_empty() && i.len() <= 512) else { return };
                let c = t.learn(id, u);
                let done = match u["status"].as_str() {
                    Some(status::COMPLETED) => Some(true),
                    Some(status::FAILED) => Some(false),
                    _ => None,
                };
                let begun = u["status"] == status::IN_PROGRESS;
                t.host.report(ExternalReport { id: id.into(), title: Some(c.title).filter(|s| !s.is_empty()), kind: Some(c.kind).filter(|s| !s.is_empty()), paths: c.paths, input: c.input, begun, done, output: c.output });
            }
            "token_usage" => {
                t.measured = true;
                t.host.used(usage(&u["usage"]));
            }
            _ => {}
        }
    }

    /// See to it that it works in the mode it has to, given how it answered `session/new`. From then on
    /// it is ended when it leaves that.
    async fn settle_mode(&self, opened: &Value, within: Duration) -> Result<(), String> {
        let Some(m) = &self.mode else { return Ok(()) };
        let offers = opened["modes"]["availableModes"].as_array().is_some_and(|a| a.iter().any(|x| x["id"] == m.want.as_str()));
        if !lock(&self.mode_now).1 && offers {
            // It says so if it goes into another one than it is told to.
            lock(&self.mode_now).0 = None;
            self.call(method::SESSION_SET_MODE, json!({field::SESSION_ID: self.session.get(), "modeId": m.want}), within).await?;
            lock(&self.mode_now).0.get_or_insert_with(|| m.want.clone());
        }
        let mut is = lock(&self.mode_now);
        is.1 = true;
        match is.0.as_deref() {
            Some(now) if m.holds(now) => Ok(()),
            now => Err(format!("it has to work in its mode {}, and is in {}. A newer version of it may help", m.want, cut(now.unwrap_or("none"), 100))),
        }
    }

    fn reply(&self, id: Value, r: Answer) {
        self.send(match r {
            Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
            Err((code, message)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
        });
    }

    fn request(self: &Arc<Self>, id: Value, method: &str, p: Value) {
        let refuse = |code: i64, why: &str| self.reply(id.clone(), Err((code, why.into())));
        if !self.ours(&p) {
            return refuse(-32602, "no such session");
        }
        let open = Asked(self.asked.clone());
        if self.asked.fetch_add(1, Ordering::SeqCst) >= ACTIVE + WAITING {
            return refuse(-32603, "too many requests at once");
        }
        let mut turn = lock(&self.turn);
        let Some(t) = turn.as_mut() else {
            drop(turn);
            return refuse(-32600, "no turn is running");
        };
        let (host, over) = (t.host.clone(), t.over.clone());
        let me = self.clone();
        // Work that may take long, with an answer at its end. When the turn is over it is dropped.
        macro_rules! work {
            (|$h:ident| $body:expr) => {{
                drop(turn);
                tokio::spawn(async move {
                    let $h = host;
                    let _open = open;
                    let gone = over.clone();
                    let r = tokio::select! {
                        r = async {
                            let _slot = me.slots.acquire().await;
                            $body
                        } => r,
                        _ = gone.cancelled() => Err((-32603, "the turn is over".to_string())),
                    };
                    me.reply(id, r);
                });
            }};
        }
        let said = |k: &str| p[k].as_str().unwrap_or_default().to_string();
        match method {
            method::REQUEST_PERMISSION => {
                let call = &p["toolCall"];
                let known = call[field::TOOL_CALL_ID].as_str().filter(|i| i.len() <= 512).map(|i| t.learn(i, call));
                let options = p["options"].clone();
                drop(turn);
                tokio::spawn(async move {
                    let _open = open;
                    let ask = async {
                        let _slot = me.slots.acquire().await;
                        // Nobody is asked about something that could only be allowed for good.
                        match known.filter(|c| !c.too_long && choose(&options, true).is_some()) {
                            Some(c) => host.may(ExternalAsk { title: c.title, kind: c.kind, paths: c.paths, input: c.input }).await,
                            None => false,
                        }
                    };
                    let yes = tokio::select! { y = ask => y, _ = over.cancelled() => false };
                    // The protocol wants this answer when the turn was stopped meanwhile.
                    let outcome = if over.is_cancelled() { None } else { choose(&options, yes) };
                    let outcome = match outcome {
                        Some(o) => json!({"outcome": "selected", field::OPTION_ID: o}),
                        None => json!({"outcome": "cancelled"}),
                    };
                    me.reply(id, Ok(json!({"outcome": outcome})));
                });
            }
            "fs/read_text_file" if self.can.read => {
                let path = said("path");
                let (line, limit) = (p["line"].as_u64().unwrap_or(1).max(1) as usize, p["limit"].as_u64().map(|l| l as usize));
                work!(|host| host.read(&path).await.map(|text| json!({"content": part(&text, line, limit)})).map_err(|e| (-32603, e)))
            }
            "fs/write_text_file" if self.can.write => {
                let (path, content) = (said("path"), p["content"].as_str().map(str::to_string));
                work!(|host| match content {
                    Some(c) => host.write(&path, &c).await.map(|()| json!({})).map_err(|e| (-32603, e)),
                    None => Err((-32602, "content is missing".into())),
                })
            }
            "terminal/create" if self.can.run => {
                if t.terminals.len() >= MAX_TERMINALS {
                    drop(turn);
                    return refuse(-32603, "too many terminals are open");
                }
                let command = match command_line(&p, &self.cwd) {
                    Ok(c) => c,
                    Err(why) => {
                        drop(turn);
                        return refuse(-32602, why);
                    }
                };
                let name = format!("term-{}", self.next.fetch_add(1, Ordering::SeqCst));
                let stop = over.child_token();
                let (tx, ran) = watch::channel(None);
                let limit = p["outputByteLimit"].as_u64().map_or(1 << 20, |l| l.min(1 << 20)) as usize;
                t.terminals.insert(name.clone(), Terminal { stop: stop.clone(), ran, limit });
                drop(turn);
                self.reply(id, Ok(json!({"terminalId": name})));
                tokio::spawn(async move {
                    let _open = open;
                    let _slot = me.slots.acquire().await;
                    let _ = tx.send(Some(host.run(command, stop).await));
                });
            }
            "terminal/output" | "terminal/wait_for_exit" | "terminal/kill" | "terminal/release" => {
                let name = said("terminalId");
                let Some(term) = t.terminals.get(&name) else {
                    drop(turn);
                    return refuse(-32602, "no such terminal");
                };
                let (mut ran, limit, stop) = (term.ran.clone(), term.limit, term.stop.clone());
                match method {
                    "terminal/output" => {
                        let r = ran.borrow().clone();
                        let (text, truncated) = tail(r.as_ref().map_or("", |r| &r.output), limit);
                        let status = r.as_ref().map(exit);
                        drop(turn);
                        self.reply(id, Ok(json!({"output": text, "truncated": truncated, "exitStatus": status})));
                    }
                    "terminal/wait_for_exit" => {
                        // Not `work!`: waiting must not take the place of the command that is waited for.
                        drop(turn);
                        tokio::spawn(async move {
                            let _open = open;
                            let r = tokio::select! {
                                r = ran.wait_for(Option::is_some) => r.ok().and_then(|r| r.clone()).unwrap_or_default(),
                                _ = over.cancelled() => ExternalRan::default(),
                            };
                            me.reply(id, Ok(exit(&r)));
                        });
                    }
                    kill_or_release => {
                        stop.cancel();
                        if kill_or_release == "terminal/release" {
                            t.terminals.remove(&name);
                        }
                        drop(turn);
                        self.reply(id, Ok(json!({})));
                    }
                }
            }
            _ => {
                drop(turn);
                refuse(-32601, "Stewpot does not offer this here")
            }
        }
    }
}

impl Turn {
    /// What is known about one of its calls, with what a message adds.
    fn learn(&mut self, id: &str, u: &Value) -> Call {
        let mut c = self.calls.get(id).cloned().unwrap_or_default();
        if let Some(t) = u["title"].as_str() {
            c.title = cut(t, 2000);
        }
        if let Some(k) = u["kind"].as_str() {
            c.kind = cut(k, 40);
        }
        let content = u["content"].as_array();
        let diffs = content.into_iter().flatten().filter(|x| x["type"] == "diff");
        let named: Vec<String> = u["locations"].as_array().into_iter().flatten().chain(diffs).filter_map(|l| l["path"].as_str()).map(str::to_string).collect();
        for p in named {
            if !c.paths.contains(&p) {
                // One too many: then nobody is asked about a part of them.
                c.too_long |= c.paths.len() >= 200 || p.len() > 4096;
                if !c.too_long {
                    c.paths.push(p);
                }
            }
        }
        if let Some(i) = u.get(field::RAW_INPUT).filter(|i| !i.is_null()) {
            c.too_long |= i.to_string().len() > MAX_INPUT;
            c.input = if c.too_long { Value::Null } else { i.clone() };
        }
        let texts: Vec<&str> = content.into_iter().flatten().filter_map(|x| x["content"]["text"].as_str()).collect();
        if !texts.is_empty() {
            c.output = cut(&texts.join("\n"), 8000);
        } else if let Some(o) = u.get(field::RAW_OUTPUT).filter(|o| !o.is_null()) {
            c.output = cut(&o.as_str().map_or_else(|| o.to_string(), str::to_string), 8000);
        }
        if self.calls.len() < MAX_CALLS || self.calls.contains_key(id) {
            self.calls.insert(id.into(), c.clone());
        }
        c
    }
}

/// The option for an answer. Never one that counts for more than this once: from then on nobody
/// would be asked.
fn choose(options: &Value, yes: bool) -> Option<Value> {
    let want = if yes { permission::KIND_ALLOW_ONCE } else { permission::KIND_REJECT_ONCE };
    options.as_array()?.iter().find(|o| o["kind"] == want).map(|o| o[field::OPTION_ID].clone()).filter(Value::is_string)
}

/// The last `max` bytes.
fn tail(text: &str, max: usize) -> (&str, bool) {
    let mut from = text.len().saturating_sub(max);
    while !text.is_char_boundary(from) {
        from += 1;
    }
    (&text[from..], from > 0)
}

fn exit(r: &ExternalRan) -> Value {
    match r.code {
        Some(c) => json!({"exitCode": u32::try_from(c).unwrap_or(1)}),
        None => json!({"signal": "SIGTERM"}),
    }
}

/// Lines `from` on, counted from 1.
fn part(text: &str, from: usize, limit: Option<usize>) -> String {
    text.split_inclusive('\n').skip(from - 1).take(limit.unwrap_or(usize::MAX)).collect()
}

/// A command as one line for the shell, which the rules can read.
fn command_line(p: &Value, cwd: &str) -> Result<String, &'static str> {
    let command = p["command"].as_str().filter(|c| !c.trim().is_empty()).ok_or("command is missing")?;
    let args: Vec<&str> = p["args"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    // Some send a whole line and no arguments, and some a program and its arguments.
    let mut line = if args.is_empty() { command.to_string() } else { std::iter::once(command).chain(args).map(quoted).collect::<Vec<_>>().join(" ") };
    let mut vars = vec![];
    for e in p["env"].as_array().into_iter().flatten() {
        let (k, v) = (e["name"].as_str().unwrap_or_default(), e["value"].as_str().unwrap_or_default());
        if k.is_empty() || k.starts_with(|c: char| c.is_ascii_digit()) || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err("a variable has no proper name");
        }
        vars.push(format!("{k}={}", quoted(v)));
    }
    if !vars.is_empty() {
        line = format!("export {} && {line}", vars.join(" "));
    }
    if let Some(dir) = p["cwd"].as_str().filter(|d| !d.is_empty() && *d != cwd) {
        line = format!("cd {} && {line}", quoted(dir));
    }
    Ok(line)
}

/// Token counts of a message. An agent can say anything, so each is capped.
fn usage(u: &Value) -> Usage {
    let n = |k: &str| u[k].as_u64().unwrap_or(0).min(1_000_000_000_000);
    let (input, output, read, write) = (n("inputTokens"), n("outputTokens"), n("cachedReadTokens"), n("cachedWriteTokens"));
    // The protocol counts the cached ones as input. Some agents count them apart, and their total
    // tells.
    let apart = n("totalTokens") > input + output || read + write > input;
    let input_tokens = if apart { input } else { input - read - write };
    Usage { input_tokens, output_tokens: output, cache_read_tokens: read, cache_write_tokens: write, cost_usd: None }
}

struct Talk {
    peer: Arc<Peer>,
    child: tokio::sync::Mutex<Option<Child>>,
    pid: Option<u32>,
    /// Ends the task that writes to it, and with that its standard input.
    hang_up: CancellationToken,
    driver: AcpDriver,
    /// It said that it takes pictures, and those that go with what it is told next.
    sees: std::sync::atomic::AtomicBool,
    pictures: Mutex<Vec<(String, String)>>,
}

impl Drop for Talk {
    fn drop(&mut self) {
        self.hang_up.cancel();
        if self.peer.closed.borrow().is_none() {
            // Nobody closed it properly.
            if let Some(pid) = self.pid {
                kill_group(pid);
            }
            self.peer.end("shut down".into());
        }
    }
}

/// Clears the turn also when the one who waits for it is ended.
struct TurnGuard<'a>(&'a Peer);

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        let turn = lock(&self.0.turn).take();
        self.0.messages.store(0, Ordering::SeqCst);
        if let Some(t) = turn {
            t.over.cancel();
        }
    }
}

#[async_trait]
impl ExternalTalk for Talk {
    async fn say(&self, text: String, host: Arc<dyn ExternalHost>, cancel: CancellationToken) -> Result<ExternalEnd, String> {
        let p = &self.peer;
        let session = p.session.get().cloned().unwrap_or_default();
        *lock(&p.turn) =
            Some(Turn { host: host.clone(), over: cancel.child_token(), calls: HashMap::new(), terminals: HashMap::new(), said_by: None, measured: false });
        let _guard = TurnGuard(p);
        p.messages.store(0, Ordering::SeqCst);
        *lock(&p.heard) = Instant::now();
        let pictures = std::mem::take(&mut *lock(&self.pictures));
        let pictures = pictures.into_iter().map(|(kind, data)| json!({"type": "image", "mimeType": kind, "data": data}));
        let prompt: Vec<Value> = std::iter::once(json!({"type": "text", "text": text})).chain(pictures).collect();
        let mut answer = p.ask(method::SESSION_PROMPT, json!({field::SESSION_ID: session, "prompt": prompt}));
        let mut look = tokio::time::interval(Duration::from_millis(250));
        let mut stopped: Option<Instant> = None;
        let answer = loop {
            tokio::select! {
                // First, so that an answer that is there is not lost to a stop.
                biased;
                r = &mut answer => break r,
                _ = cancel.cancelled(), if stopped.is_none() => {
                    stopped = Some(Instant::now());
                    p.notify(method::SESSION_CANCEL, json!({field::SESSION_ID: session}));
                }
                _ = look.tick() => {
                    if stopped.is_some_and(|s| s.elapsed() > self.driver.stopping) {
                        p.end("it did not stop when told to".into());
                    }
                    // While it waits for something from here it has nothing to say. Its time begins when that is over.
                    if p.asked.load(Ordering::SeqCst) > 0 {
                        *lock(&p.heard) = Instant::now();
                    }
                    if lock(&p.heard).elapsed() > self.driver.silence {
                        p.end(format!("it said nothing for {} s", self.driver.silence.as_secs()));
                    }
                }
            }
        };
        let r = match answer {
            Err(_) => return Err(p.why_closed()),
            Ok(Err((AUTH_REQUIRED, m))) => return Err(format!("it is not signed in ({}). Stewpot does not sign in for it: start {} yourself once, or give it the key it needs", cut(&m, 500), p.name)),
            Ok(Err((code, m))) => return Err(format!("{} ({code})", cut(&m, 2000))),
            Ok(Ok(v)) => v,
        };
        let measured = lock(&p.turn).as_ref().is_some_and(|t| t.measured);
        if !measured && r["usage"].is_object() {
            host.used(usage(&r["usage"]));
        }
        Ok(match r[field::STOP_REASON].as_str() {
            Some(stop::END_TURN) => ExternalEnd::Done,
            Some(stop::CANCELLED) => ExternalEnd::Stopped,
            Some(stop::MAX_TOKENS | stop::MAX_TURN_REQUESTS) => ExternalEnd::Limit,
            Some(stop::REFUSAL) => ExternalEnd::Declined,
            _ => return Err("it ended its turn without a reason that ACP knows".into()),
        })
    }

    fn takes_pictures(&self) -> bool {
        self.sees.load(Ordering::SeqCst)
    }

    fn attach(&self, pictures: Vec<(String, String)>) {
        *lock(&self.pictures) = pictures;
    }

    fn is_open(&self) -> bool {
        self.peer.closed.borrow().is_none()
    }

    async fn close(&self) {
        self.peer.end("shut down".into());
        self.hang_up.cancel();
        let Some(mut c) = self.child.lock().await.take() else { return };
        #[cfg(unix)]
        if let Some(pid) = self.pid.filter(|_| c.id().is_some()) {
            // Without its input it should end by itself.
            let polite = Instant::now() + Duration::from_secs(2);
            while !ended(pid) && Instant::now() < polite {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let _ = tokio::task::spawn_blocking(move || end_all(pid)).await;
        }
        if tokio::time::timeout(Duration::from_secs(2), c.wait()).await.is_err() {
            let _ = c.kill().await;
        }
        // Its changes are looked at next, so nothing of it may still write.
        if let Some(pid) = self.pid {
            stewpot_core::sandbox::gone(pid).await;
        }
    }
}

/// `initialize`, as sent to every agent. It says nothing about the user or the computer.
fn hello(can: ExternalCan) -> Value {
    json!({
        "protocolVersion": ACP_PROTOCOL_VERSION,
        "clientCapabilities": {
            "fs": {"readTextFile": can.read, "writeTextFile": can.write},
            "terminal": can.run,
            // Tokens of each call, where the agent can say.
            "session": {"tokenUsage": {}},
        },
        "clientInfo": {"name": "stewpot", "title": "Stewpot", "version": env!("CARGO_PKG_VERSION")},
    })
}

#[async_trait]
impl ExternalDriver for AcpDriver {
    async fn open(&self, start: ExternalStart) -> Result<Arc<dyn ExternalTalk>, String> {
        let ExternalStart { name, command, own_env, run, mode, can, tools } = start;
        // Before the program starts, which could put something else in the place of the pipes.
        #[cfg(unix)]
        let door = tools.map(|t| stewpot_core::door::Door::open(&t.door).map(|d| (d, t)).map_err(|e| format!("the way to its tools could not be made: {e}"))).transpose()?;
        #[cfg(unix)]
        let servers = match &door {
            Some((_, t)) => json!([{"name": t.server, "command": "/bin/sh", "args": ["-c", stewpot_core::door::SCRIPT, "stewpot", t.door], "env": []}]),
            None => json!([]),
        };
        #[cfg(not(unix))]
        let servers = { drop(tools); json!([]) };
        let program = command.program.clone();
        let cwd = command.cwd.display().to_string();
        let command = match run.sandbox.clone() {
            Some(sandbox) => on_lasting_thread(move || sandbox.wrap(command, &own_env))?.map_err(|e| format!("{program}: {e}"))?,
            None => command,
        };
        let mut cmd = Command::new(&command.program);
        cmd.args(&command.args).env_clear().envs(&command.env).current_dir(&command.cwd);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        #[cfg(unix)]
        stewpot_core::sandbox::own_session(cmd.as_std_mut());
        let mut child = on_lasting_thread(move || cmd.spawn())?.map_err(|e| format!("{program}: {e}"))?;
        let pid = child.id();
        let (Some(mut stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            return Err("it has no pipes".into());
        };

        let (out, mut lines) = mpsc::channel::<String>(512);
        let hang_up = CancellationToken::new();
        let peer = Arc::new(Peer {
            name,
            can,
            cwd: cwd.clone(),
            out,
            pending: Mutex::default(),
            next: AtomicU64::new(1),
            session: OnceLock::new(),
            mode,
            mode_now: Mutex::default(),
            turn: Mutex::new(None),
            cost: Mutex::new(0.0),
            messages: AtomicU64::new(0),
            asked: Arc::default(),
            slots: Arc::new(Semaphore::new(ACTIVE)),
            heard: Mutex::new(Instant::now()),
            closed: watch::Sender::new(None),
            gone: CancellationToken::new(),
        });
        #[cfg(unix)]
        if let Some((door, tools)) = door {
            tokio::spawn(crate::tool_bridge::serve(door, tools, Arc::new(Speaks(peer.clone())), self.patience));
        }
        let talk = Talk { peer: peer.clone(), child: tokio::sync::Mutex::new(Some(child)), pid, hang_up: hang_up.clone(), driver: *self, sees: Default::default(), pictures: Mutex::default() };

        tokio::spawn(async move {
            let write = async {
                while let Some(line) = lines.recv().await {
                    if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                        break;
                    }
                }
            };
            tokio::select! { _ = write => {}, _ = hang_up.cancelled() => {} }
        });
        let said: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let all_said = {
            let said = said.clone();
            tokio::spawn(async move {
                let mut r = LineReader::new(stderr, 64 * 1024);
                while let Some(line) = r.next_frame().await {
                    let Inbound::Text(line) = line else { continue };
                    let mut s = lock(&said);
                    if s.len() == STDERR_LINES {
                        s.pop_front();
                    }
                    s.push_back(cut(&line, 500));
                }
            })
        };
        let over: Arc<OnceLock<Over>> = Arc::default();
        #[cfg(unix)]
        if let Some(pid) = pid {
            let (over, limits, mut closed) = (over.clone(), run.limits.clone(), peer.closed.subscribe());
            let note = stewpot_core::left_over::note(Some(pid));
            tokio::spawn(async move {
                let _note = note;
                let gone = async {
                    while !ended(pid) {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                };
                tokio::select! {
                    _ = gone => kill_group(pid),
                    _ = watch_server(pid, &limits, over) => {}
                    _ = closed.wait_for(Option::is_some) => {}
                }
            });
        }
        let reading = peer.clone();
        tokio::spawn(async move {
            let mut r = LineReader::new(stdout, MAX_LINE);
            let mut closed = reading.closed.subscribe();
            loop {
                let line = tokio::select! {
                    l = r.next_frame() => l,
                    _ = closed.wait_for(Option::is_some) => return,
                };
                match line {
                    Some(Inbound::Text(l)) => reading.take(&l),
                    // It may have been an answer that is waited for.
                    Some(Inbound::TooLarge) => return reading.end(format!("it sent a message of more than {MAX_LINE} bytes")),
                    Some(Inbound::NotUtf8) => {}
                    None => break,
                }
            }
            // Its last words may still be on the way.
            let _ = tokio::time::timeout(Duration::from_secs(1), all_said).await;
            let words = lock(&said).iter().filter(|l| !l.trim().is_empty()).cloned().collect::<Vec<_>>();
            reading.end(match over.get() {
                Some(o) => o.to_string(),
                None if words.is_empty() => "it ended".into(),
                None => format!("it ended; the last it wrote: {}", words[words.len().saturating_sub(5)..].join(" | ")),
            });
        });

        let begun = async {
            let r = peer.call(method::INITIALIZE, hello(can), self.handshake).await?;
            if r["protocolVersion"] != ACP_PROTOCOL_VERSION {
                return Err(format!("it speaks ACP version {}, and Stewpot version {ACP_PROTOCOL_VERSION}", cut(&r["protocolVersion"].to_string(), 40)));
            }
            talk.sees.store(r["agentCapabilities"]["promptCapabilities"]["image"] == true, Ordering::SeqCst);
            let r = peer.call(method::SESSION_NEW, json!({"cwd": cwd, "mcpServers": servers}), self.opening).await?;
            if !peer.ours(&r) {
                return Err("it opened a session without an ID".into());
            }
            peer.settle_mode(&r, self.opening).await
        };
        if let Err(why) = begun.await {
            talk.close().await;
            return Err(why);
        }
        peer.messages.store(0, Ordering::SeqCst);
        Ok(Arc::new(talk))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_options_for_this_once_are_chosen() {
        let all = json!([{"optionId": "aa", "kind": "allow_always"}, {"optionId": "a", "kind": "allow_once"}, {"optionId": "r", "kind": "reject_once"}]);
        assert_eq!((choose(&all, true), choose(&all, false)), (Some(json!("a")), Some(json!("r"))));
        let always = json!([{"optionId": "aa", "kind": "allow_always"}, {"optionId": "ra", "kind": "reject_always"}]);
        assert_eq!((choose(&always, true), choose(&always, false)), (None, None));
        assert_eq!(choose(&json!("x"), true), None);
    }

    #[test]
    fn commands_become_one_line_that_the_rules_can_read() {
        let line = |v: Value| command_line(&v, "/w");
        assert_eq!(line(json!({"command": "ls -la | head"})).unwrap(), "ls -la | head");
        assert_eq!(line(json!({"command": "echo", "args": ["a b", "$(rm x)", "it's"], "cwd": "/w"})).unwrap(), r"echo 'a b' '$(rm x)' 'it'\''s'");
        assert_eq!(line(json!({"command": "make", "cwd": "/w/a b", "env": [{"name": "A", "value": "1; rm x"}]})).unwrap(), "cd '/w/a b' && export A='1; rm x' && make");
        assert!(line(json!({"command": "x", "env": [{"name": "A=1; rm", "value": ""}]})).is_err());
        assert!(line(json!({"command": " "})).is_err());
    }

    #[test]
    fn cached_tokens_are_counted_once() {
        let of = |v: Value| {
            let u = usage(&v);
            (u.input_tokens, u.cache_read_tokens, u.cache_write_tokens, u.output_tokens)
        };
        // As the protocol says, and as the older field of an answer does.
        assert_eq!(of(json!({"totalTokens": 50, "inputTokens": 40, "cachedReadTokens": 30, "cachedWriteTokens": 0, "outputTokens": 10})), (10, 30, 0, 10));
        assert_eq!(of(json!({"totalTokens": 50, "inputTokens": 10, "cachedReadTokens": 30, "outputTokens": 10})), (10, 30, 0, 10));
        // Lies do not overflow.
        assert_eq!(of(json!({"inputTokens": u64::MAX, "outputTokens": -4, "cachedReadTokens": "x"})).0, 1_000_000_000_000);
    }
}

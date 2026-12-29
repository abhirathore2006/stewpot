//! The program of a plugin (PLG-15).

use base64::Engine as _;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Value};
use stewpot_protocol::{decode_event, Event, Message, Method, ProgramAsked, ProgramPart, SessionId, StopReason, Usage};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

use crate::error::{decode_rpc_error, Error};

type Answer = Pin<Box<dyn Future<Output = Result<Value, ProgramError>> + Send>>;
type Handler = Arc<dyn Fn(Extension, ProgramAsked) -> Answer + Send + Sync>;
type Listener = Arc<dyn Fn(Extension, Event) + Send + Sync>;

/// What was typed after a command, and the session it was typed in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandCall {
    /// What was typed.
    pub text: String,
    /// The session.
    pub session_id: Option<SessionId>,
}

/// A call of a tool. The input fits the schema in the manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct ProgramToolCall {
    /// Its input.
    pub input: Value,
    /// Which call it is.
    pub call_id: String,
    /// The session.
    pub session_id: Option<SessionId>,
}

/// What a guardrail looks at.
#[derive(Clone, Debug, PartialEq)]
pub struct GuardrailLook {
    /// The text.
    pub text: String,
    /// `request`, `call`, `result` or `answer`.
    pub at: String,
    /// The tool, for a call or a result.
    pub tool: Option<String>,
    /// The input of a call.
    pub input: Value,
    /// The session.
    pub session_id: Option<SessionId>,
}

/// A notification for a channel.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct ChannelNotification {
    /// What it says.
    #[serde(flatten)]
    pub notification: stewpot_protocol::NotificationInfo,
    /// Its page in the web app.
    #[serde(default)]
    pub url: Option<String>,
}

/// What a panel is asked.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct PanelCall {
    /// What a person pressed or sent there, if they did.
    pub act: Option<String>,
    /// What they filled in, by the names of the fields.
    pub values: std::collections::BTreeMap<String, String>,
    /// The session it is beside.
    pub session_id: Option<SessionId>,
}

/// A recording to turn into text.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SpeechCall {
    /// The recording.
    pub data: Vec<u8>,
    /// `audio/wav`, `audio/flac`, `audio/ogg` or `audio/mpeg`.
    pub media_type: String,
    /// Such as `en`, if it is known.
    pub language: Option<String>,
}

/// What a model is asked.
#[derive(Clone, Debug, serde::Deserialize)]
#[non_exhaustive]
pub struct ProgramModelRequest {
    /// The model, without its provider.
    pub model: String,
    /// The system prompt.
    #[serde(default)]
    pub system: String,
    /// The conversation.
    #[serde(default)]
    pub messages: Vec<Message>,
    /// The tools, each with `name`, `description` and `input_schema`.
    #[serde(default)]
    pub tools: Vec<Value>,
    /// Most tokens of the answer.
    #[serde(default)]
    pub max_tokens: u32,
    /// Sampling temperature.
    #[serde(default)]
    pub temperature: Option<f32>,
    /// Tokens for reasoning.
    #[serde(default)]
    pub thinking_budget: Option<u32>,
}

/// The whole answer of a model.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ModelReply {
    /// The message of the assistant.
    pub message: Message,
    /// Why it stopped.
    pub stop_reason: StopReason,
    /// What it used.
    pub usage: Usage,
}

/// Why there is no answer.
#[derive(Clone, Debug)]
pub struct ProgramError {
    /// For people.
    pub why: String,
    /// Trying again may help.
    pub retry: bool,
}

impl<T: Into<String>> From<T> for ProgramError {
    fn from(why: T) -> Self {
        ProgramError { why: why.into(), retry: false }
    }
}

/// For an answer that comes piece by piece.
#[derive(Clone, Debug)]
pub struct ModelStream {
    pot: Extension,
    id: String,
}

impl ModelStream {
    /// A piece of the answer.
    pub async fn text(&self, piece: impl Into<String>) {
        let _ = self.pot.request("program/stream", json!({"id": self.id, "text": piece.into()})).await;
    }

    /// A piece of the reasoning.
    pub async fn thinking(&self, piece: impl Into<String>) {
        let _ = self.pot.request("program/stream", json!({"id": self.id, "thinking": piece.into()})).await;
    }
}

/// An entry of memory.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeptEntry {
    /// Whose it is: the user's, or that of a project, an agent or a session.
    pub space: String,
    /// Its ID in the space.
    pub id: String,
    /// The text.
    pub text: String,
    /// Who saved it, and what had been read by then. Give it back as it was.
    pub origin: String,
    /// When.
    pub created_at: String,
    /// From when on it is over. Give it back as it was, and delete the entry then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

/// Keeps memory. More than one of the program can run at once, so guard what they share.
pub trait MemoryKeeper: Send + Sync + 'static {
    /// All of these spaces.
    fn list(&self, spaces: Vec<String>) -> impl Future<Output = Result<Vec<KeptEntry>, String>> + Send;
    /// Those that fit, the best first.
    fn search(&self, spaces: Vec<String>, query: String, limit: usize) -> impl Future<Output = Result<Vec<KeptEntry>, String>> + Send;
    /// Add it, or replace the one with this ID in its space.
    fn write(&self, entry: KeptEntry) -> impl Future<Output = Result<(), String>> + Send;
    /// Delete it, and say whether it was there.
    fn delete(&self, space: String, id: String) -> impl Future<Output = Result<bool, String>> + Send;
    /// Take back the last change or deletion of an entry.
    fn undo(&self, _space: String, _id: String) -> impl Future<Output = Result<bool, String>> + Send {
        async { Err("this memory has no undo".into()) }
    }
    /// Delete it for good, with older versions.
    fn erase(&self, space: String, id: String) -> impl Future<Output = Result<bool, String>> + Send {
        self.delete(space, id)
    }
}

/// What memory is asked.
#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum MemoryCall {
    List { spaces: Vec<String> },
    Search { spaces: Vec<String>, query: String, limit: usize },
    Write { entry: KeptEntry },
    Delete { space: String, id: String },
    Undo { space: String, id: String },
    Erase { space: String, id: String },
}

#[derive(Default)]
struct Shared {
    parts: Mutex<HashMap<(String, String), Handler>>,
    listeners: Mutex<Vec<Listener>>,
    /// What is being answered.
    open: Mutex<HashMap<String, tokio::task::AbortHandle>>,
    waiting: Mutex<HashMap<u64, oneshot::Sender<Result<Value, Error>>>>,
    out: Mutex<Option<mpsc::UnboundedSender<String>>>,
    next: AtomicU64,
}

/// The program of a plugin. Say what it serves, then run it:
///
/// ```no_run
/// # async fn demo() -> Result<(), stewpot::Error> {
/// use stewpot::Extension;
///
/// let pot = Extension::new();
/// pot.command("status", |_, call| async move { Ok(format!("Look at the release {} and say what is missing.", call.text)) });
/// pot.run().await
/// # }
/// ```
///
/// Its output belongs to Stewpot. What is for people goes to the error output (`eprintln!`), which goes to the plugin's log.
#[derive(Clone, Default)]
pub struct Extension {
    shared: Arc<Shared>,
    /// For the question that is answered.
    flags: Arc<std::collections::BTreeMap<String, bool>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn text_in(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().into()
}

/// A kind of part as the protocol names it.
fn said(part: ProgramPart) -> String {
    json!(part).as_str().unwrap_or_default().into()
}

impl std::fmt::Debug for Extension {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Extension").finish_non_exhaustive()
    }
}

impl Extension {
    /// One that serves nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether one of the plugin's `[flags]` is on, for what a handler was just asked: in its session, or else in the
    /// user's settings. For that, ask the `Extension` that the handler got.
    pub fn flag(&self, name: &str) -> bool {
        self.flags.get(name).copied().unwrap_or(false)
    }

    /// Write the text that the agent reads for a command with `served = true` in the manifest.
    pub fn command<F, R>(&self, name: &str, handler: F)
    where
        F: Fn(Extension, CommandCall) -> R + Send + Sync + 'static,
        R: Future<Output = Result<String, String>> + Send + 'static,
    {
        self.serve(ProgramPart::Command, name, move |pot, input, session_id| {
            let done = handler(pot, CommandCall { text: text_in(&input, "text"), session_id });
            async move { Ok(json!({"text": done.await?})) }
        });
    }

    /// Do the work of a tool, and give a text or a [`ToolOutput`](crate::ToolOutput). The model is told of an error.
    pub fn tool<F, R, T>(&self, name: &str, handler: F)
    where
        F: Fn(Extension, ProgramToolCall) -> R + Send + Sync + 'static,
        R: Future<Output = Result<T, String>> + Send + 'static,
        T: Into<crate::ToolOutput>,
    {
        self.serve(ProgramPart::Tool, name, move |pot, mut input, session_id| {
            let done = handler(pot, ProgramToolCall { call_id: text_in(&input, "call_id"), input: input["input"].take(), session_id });
            async move {
                let out: crate::ToolOutput = done.await?.into();
                Ok(if out.ui.is_empty() { json!({"text": out.text}) } else { json!({"text": out.text, "ui": out.ui}) })
            }
        });
    }

    /// Answer a hook with what a hook prints as JSON, such as `{"decision": "reject", "reason": ...}`, or with `Null`.
    pub fn hook<F, R>(&self, name: &str, handler: F)
    where
        F: Fn(Extension, Value) -> R + Send + Sync + 'static,
        R: Future<Output = Result<Value, String>> + Send + 'static,
    {
        self.serve(ProgramPart::Hook, name, move |pot, event, _| handler(pot, event));
    }

    /// Look for what a guardrail is for, and say why if it is there.
    pub fn guardrail<F, R>(&self, name: &str, handler: F)
    where
        F: Fn(Extension, GuardrailLook) -> R + Send + Sync + 'static,
        R: Future<Output = Result<Option<String>, String>> + Send + 'static,
    {
        self.serve(ProgramPart::Guardrail, name, move |pot, mut i, session_id| {
            let look = GuardrailLook { text: text_in(&i, "text"), at: text_in(&i, "at"), tool: i["tool"].as_str().map(String::from), input: i["input"].take(), session_id };
            let done = handler(pot, look);
            async move { Ok(done.await?.map_or(json!({"found": false}), |why| json!({"found": true, "why": why}))) }
        });
    }

    /// Tell the user of a notification, for a channel in the manifest. After an error it is tried again later.
    pub fn channel<F, R>(&self, name: &str, handler: F)
    where
        F: Fn(Extension, ChannelNotification) -> R + Send + Sync + 'static,
        R: Future<Output = Result<(), String>> + Send + 'static,
    {
        self.serve(ProgramPart::Channel, name, move |pot, input, _| {
            let done = serde_json::from_value(input).map(|n| handler(pot, n)).map_err(|e| e.to_string());
            async move { done?.await.map(|()| Value::Null) }
        });
    }

    /// Say what a panel in the manifest shows now.
    pub fn panel<F, R>(&self, name: &str, handler: F)
    where
        F: Fn(Extension, PanelCall) -> R + Send + Sync + 'static,
        R: Future<Output = Result<stewpot_protocol::PanelView, String>> + Send + 'static,
    {
        self.serve(ProgramPart::Panel, name, move |pot, i, session_id| {
            let values = serde_json::from_value(i["values"].clone()).unwrap_or_default();
            let done = handler(pot, PanelCall { act: i["act"].as_str().map(String::from), values, session_id });
            async move { Ok(json!(done.await?)) }
        });
    }

    /// Turn a recording into text, for a `[speech]` part in the manifest.
    pub fn speech<F, R>(&self, name: &str, handler: F)
    where
        F: Fn(Extension, SpeechCall) -> R + Send + Sync + 'static,
        R: Future<Output = Result<String, String>> + Send + 'static,
    {
        self.serve(ProgramPart::Speech, name, move |pot, i, _| {
            let data = base64::engine::general_purpose::STANDARD.decode(text_in(&i, "data")).map_err(|e| e.to_string());
            let done = data.map(|data| handler(pot, SpeechCall { data, media_type: text_in(&i, "media_type"), language: i["language"].as_str().map(String::from) }));
            async move { Ok(json!({"text": done?.await?})) }
        });
    }

    /// Answer for the models of a `[providers]` part with `served = true`. The future is dropped when nobody waits any more.
    pub fn provider<F, R>(&self, name: &str, handler: F)
    where
        F: Fn(ProgramModelRequest, ModelStream) -> R + Send + Sync + 'static,
        R: Future<Output = Result<ModelReply, ProgramError>> + Send + 'static,
    {
        let handler: Handler = Arc::new(move |pot, q| {
            let done = serde_json::from_value(q.input).map(|r| handler(r, ModelStream { pot, id: q.id })).map_err(|e| e.to_string());
            Box::pin(async move { serde_json::to_value(done?.await?).map_err(|e| e.to_string().into()) })
        });
        lock(&self.shared.parts).insert((said(ProgramPart::Provider), name.into()), handler);
    }

    /// Keep memory, for a `[memory]` part in the manifest.
    pub fn memory(&self, name: &str, keeper: impl MemoryKeeper) {
        let keeper = Arc::new(keeper);
        self.serve(ProgramPart::Memory, name, move |_, input, _| {
            let k = keeper.clone();
            async move {
                Ok(match serde_json::from_value(input).map_err(|e| e.to_string())? {
                    MemoryCall::List { spaces } => json!({"entries": k.list(spaces).await?}),
                    MemoryCall::Search { spaces, query, limit } => json!({"entries": k.search(spaces, query, limit).await?}),
                    MemoryCall::Write { entry } => k.write(entry).await.map(|()| json!({"done": true}))?,
                    MemoryCall::Delete { space, id } => json!({"done": k.delete(space, id).await?}),
                    MemoryCall::Undo { space, id } => json!({"done": k.undo(space, id).await?}),
                    MemoryCall::Erase { space, id } => json!({"done": k.erase(space, id).await?}),
                })
            }
        });
    }

    /// Take telemetry, for a `[telemetry]` part in the manifest: the signal (`traces`, `metrics` or `logs`) and a
    /// request of OTLP as JSON.
    pub fn telemetry<F, R>(&self, name: &str, handler: F)
    where
        F: Fn(String, Value) -> R + Send + Sync + 'static,
        R: Future<Output = Result<(), ProgramError>> + Send + 'static,
    {
        let handler: Handler = Arc::new(move |_, mut q| {
            let done = handler(text_in(&q.input, "signal"), q.input["body"].take());
            Box::pin(async move { done.await.map(|()| Value::Null) })
        });
        lock(&self.shared.parts).insert((said(ProgramPart::Telemetry), name.into()), handler);
    }

    pub(crate) fn serve<F, R>(&self, part: ProgramPart, name: &str, handler: F)
    where
        F: Fn(Extension, Value, Option<SessionId>) -> R + Send + Sync + 'static,
        R: Future<Output = Result<Value, String>> + Send + 'static,
    {
        lock(&self.shared.parts).insert((said(part), name.into()), Arc::new(move |pot, q| {
            let done = handler(pot, q.input, q.session_id);
            Box::pin(async move { done.await.map_err(ProgramError::from) })
        }));
    }

    /// Get the events of sessions that `events/subscribe` was called for.
    pub fn on_event(&self, f: impl Fn(Extension, Event) + Send + Sync + 'static) {
        lock(&self.shared.listeners).push(Arc::new(f));
    }

    /// Call a method that the `api` in the manifest allows.
    pub async fn call<M: Method>(&self, params: M::Params) -> Result<M::Result, Error> {
        Ok(serde_json::from_value(self.request(M::NAME, serde_json::to_value(params)?).await?)?)
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, Error> {
        let id = self.shared.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        lock(&self.shared.waiting).insert(id, tx);
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        let sent = lock(&self.shared.out).as_ref().is_some_and(|o| o.send(line).is_ok());
        if !sent {
            lock(&self.shared.waiting).remove(&id);
            return Err(Error::Closed);
        }
        rx.await.unwrap_or(Err(Error::Closed))
    }

    /// Answer what Stewpot asks over this program's input and output, until it ends.
    pub async fn run(&self) -> Result<(), Error> {
        self.run_over(tokio::io::stdin(), tokio::io::stdout()).await
    }

    /// The same over something else, for tests.
    pub async fn run_over(&self, from: impl AsyncRead + Unpin, mut to: impl AsyncWrite + Unpin + Send + 'static) -> Result<(), Error> {
        let (out, mut lines) = mpsc::unbounded_channel::<String>();
        *lock(&self.shared.out) = Some(out);
        let write = tokio::spawn(async move {
            while let Some(l) = lines.recv().await {
                if to.write_all(format!("{l}\n").as_bytes()).await.is_err() || to.flush().await.is_err() {
                    return;
                }
            }
        });
        let pot = self.clone();
        let hello = tokio::spawn(async move { pot.request("initialize", json!({})).await });
        let mut from = BufReader::new(from).lines();
        while let Ok(Some(l)) = from.next_line().await {
            if let Ok(m) = serde_json::from_str::<Value>(&l) {
                self.told(m);
            }
        }
        // Whoever still waits hears that it is over.
        lock(&self.shared.out).take();
        lock(&self.shared.waiting).clear();
        let hello = hello.await;
        let _ = write.await;
        hello.map_or(Err(Error::Closed), |h| h.map(|_| ()))
    }

    /// The kinds and names of all parts.
    pub(crate) fn served(&self) -> Vec<(ProgramPart, String)> {
        lock(&self.shared.parts).keys().filter_map(|(part, name)| Some((serde_json::from_value(json!(part)).ok()?, name.clone()))).collect()
    }

    /// What it calls goes there, a line for each.
    pub(crate) fn speak(&self, out: mpsc::UnboundedSender<String>) {
        *lock(&self.shared.out) = Some(out);
    }

    /// Nobody waits for any answer any more.
    pub(crate) fn stop(&self) {
        lock(&self.shared.open).drain().for_each(|(_, t)| t.abort());
    }

    pub(crate) fn told(&self, mut m: Value) {
        match m["method"].as_str() {
            Some("program.asked") => {
                if let Ok(q) = serde_json::from_value::<ProgramAsked>(m["params"].take()) {
                    let pot = self.clone();
                    let id = q.id.clone();
                    // Held until it is written down, so that one that is done at once is not written down after that.
                    let mut open = lock(&self.shared.open);
                    let task = tokio::spawn(async move { pot.asked(q).await });
                    open.insert(id, task.abort_handle());
                }
            }
            Some("program.dropped") => {
                if let Some(t) = m["params"]["id"].as_str().and_then(|id| lock(&self.shared.open).remove(id)) {
                    t.abort();
                }
            }
            Some("event") => {
                if let Ok(Some(e)) = decode_event(m["params"]["event"].take()) {
                    let all = lock(&self.shared.listeners).clone();
                    all.iter().for_each(|f| f(self.clone(), e.clone()));
                }
            }
            Some(_) => {}
            None => {
                let Some(tx) = m["id"].as_u64().and_then(|id| lock(&self.shared.waiting).remove(&id)) else { return };
                let _ = tx.send(if m["error"].is_null() { Ok(m["result"].take()) } else { Err(Error::Rpc(decode_rpc_error(&m["error"]))) });
            }
        }
    }

    async fn asked(&self, q: ProgramAsked) {
        let (part, id) = (said(q.part), q.id.clone());
        let handler = lock(&self.shared.parts).get(&(part.clone(), q.name.clone())).cloned();
        let done = match handler {
            Some(h) => h(Extension { shared: self.shared.clone(), flags: Arc::new(q.flags.clone()) }, q).await,
            None => Err(format!("the program does not serve the {part} {}", q.name).into()),
        };
        let answer = match done {
            Ok(output) => json!({"id": id, "output": output}),
            Err(e) => json!({"id": id, "error": e.why, "retry": e.retry}),
        };
        lock(&self.shared.open).remove(&id);
        // Stewpot does not wait for ever, and may be gone.
        let _ = self.request("program/answer", answer).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stewpot_protocol::methods::SessionList;

    #[tokio::test]
    async fn a_program_answers_what_it_is_asked() {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (from, to) = tokio::io::split(ours);
        let (read, mut write) = tokio::io::split(theirs);
        let mut read = BufReader::new(read).lines();
        let pot = Extension::new();
        pot.command("status", |pot, call| async move {
            let n = pot.call::<SessionList>(Default::default()).await.map_err(|e| e.to_string())?.sessions.len();
            Ok(format!("Report on {}, {n} sessions", call.text))
        });
        pot.command("broken", |_, _| async { Err("no soup".into()) });
        pot.tool("page", |_, call| async move { Ok(format!("{} for {}", call.input["url"], call.call_id)) });
        pot.hook("careful", |_, e| async move { Ok(if e["tool"] == "core.shell" { json!({"decision": "reject"}) } else { Value::Null }) });
        pot.guardrail("words", |_, g| async move { Ok(g.text.contains("secret").then(|| format!("a secret in the {}", g.at))) });
        pot.channel("pager", |_, n| async move { Err(format!("{} {:?}", n.notification.message, n.url)) });
        pot.speech("scribe", |_, c| async move { Ok(format!("{} of {} in {:?}", c.data.len(), c.media_type, c.language)) });
        pot.panel("status", |_, c| async move { Ok(stewpot_protocol::PanelView { blocks: vec![stewpot_protocol::PanelBlock::Heading { text: format!("{:?} {:?}", c.act, c.values) }], again_secs: None, data: None }) });
        struct One;
        impl MemoryKeeper for One {
            async fn list(&self, spaces: Vec<String>) -> Result<Vec<KeptEntry>, String> {
                Ok(vec![KeptEntry { space: spaces[0].clone(), id: "a".into(), text: "tea".into(), origin: "agent".into(), created_at: String::new(), expires_at: None }])
            }
            async fn search(&self, _: Vec<String>, query: String, limit: usize) -> Result<Vec<KeptEntry>, String> {
                Err(format!("{query} {limit}"))
            }
            async fn write(&self, _: KeptEntry) -> Result<(), String> {
                Ok(())
            }
            async fn delete(&self, _: String, id: String) -> Result<bool, String> {
                Ok(id == "a")
            }
        }
        pot.memory("one", One);
        pot.telemetry("tap", |signal, body| async move { if signal == "logs" { Err(ProgramError { why: body.to_string(), retry: true }) } else { Ok(()) } });
        assert!(matches!(pot.call::<SessionList>(Default::default()).await, Err(Error::Closed)), "it does not run yet");
        let running = tokio::spawn({
            let pot = pot.clone();
            async move { pot.run_over(from, to).await }
        });
        let words = |t: &str| json!({"text": t, "at": "request"});
        let asked = [
            ("a", "command", "status", words("soup")), ("b", "command", "broken", words("")), ("c", "command", "other", words("")),
            ("d", "tool", "page", json!({"call_id": "c1", "input": {"url": 1}})), ("e", "hook", "careful", json!({"tool": "core.shell"})), ("f", "hook", "careful", json!({})),
            ("g", "guardrail", "words", words("a secret")), ("h", "guardrail", "words", words("hello")),
            ("i", "channel", "pager", json!({"id": "msg_1", "notification_type": "test", "message": "m", "created_at": "", "url": "http://x/"})),
            ("j", "speech", "scribe", json!({"data": "UklGRg==", "media_type": "audio/wav", "language": null})),
            ("k", "memory", "one", json!({"op": "list", "spaces": ["user"]})), ("l", "memory", "one", json!({"op": "search", "spaces": [], "query": "te", "limit": 3})),
            ("m", "memory", "one", json!({"op": "write", "entry": {"space": "user", "id": "b", "text": "t", "origin": "o", "created_at": ""}})),
            ("n", "memory", "one", json!({"op": "erase", "space": "user", "id": "a"})), ("o", "memory", "one", json!({"op": "undo", "space": "user", "id": "a"})),
            ("p", "telemetry", "tap", json!({"signal": "traces", "body": {}})), ("q", "telemetry", "tap", json!({"signal": "logs", "body": {"a": 1}})),
            ("r", "panel", "status", json!({})), ("s", "panel", "status", json!({"act": "go", "values": {"a": "1"}})),
        ];
        for (id, part, name, input) in &asked {
            let q = json!({"jsonrpc": "2.0", "method": "program.asked", "params": {"id": id, "part": part, "name": name, "input": input}});
            write.write_all(format!("{q}\n").as_bytes()).await.unwrap();
        }
        let mut answers = HashMap::new();
        while answers.len() < asked.len() {
            let m: Value = serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
            if m["method"] == "program/answer" {
                answers.insert(m["params"]["id"].as_str().unwrap().to_string(), m["params"].clone());
            }
            let r = json!({"jsonrpc": "2.0", "id": m["id"], "result": {"sessions": []}});
            write.write_all(format!("{r}\n").as_bytes()).await.unwrap();
        }
        assert_eq!(answers["a"]["output"]["text"], "Report on soup, 0 sessions");
        assert_eq!(answers["b"]["error"], "no soup");
        assert_eq!(answers["r"]["output"]["blocks"][0]["text"], "None {}");
        assert_eq!(answers["s"]["output"]["blocks"][0]["text"], "Some(\"go\") {\"a\": \"1\"}");
        assert!(answers["c"]["error"].as_str().unwrap().contains("does not serve the command other"));
        assert_eq!(answers["d"]["output"]["text"], "1 for c1");
        assert_eq!((&answers["e"]["output"]["decision"], &answers["f"]["output"]), (&json!("reject"), &Value::Null));
        assert_eq!((&answers["g"]["output"], &answers["h"]["output"]), (&json!({"found": true, "why": "a secret in the request"}), &json!({"found": false})));
        assert_eq!(answers["i"]["error"], "m Some(\"http://x/\")");
        assert_eq!(answers["j"]["output"]["text"], "4 of audio/wav in None");
        assert_eq!((&answers["k"]["output"]["entries"][0]["text"], &answers["l"]["error"]), (&json!("tea"), &json!("te 3")));
        assert_eq!((&answers["m"]["output"]["done"], &answers["n"]["output"]["done"]), (&json!(true), &json!(true)));
        assert!(answers["o"]["error"].as_str().unwrap().contains("no undo") && answers["p"]["output"].is_null() && answers["p"].get("error").is_none());
        assert_eq!((&answers["q"]["error"], &answers["q"]["retry"]), (&json!("{\"a\":1}"), &json!(true)));
        drop((read, write));
        running.await.unwrap().unwrap();
        assert!(matches!(pot.call::<SessionList>(Default::default()).await, Err(Error::Closed)), "it is over");
    }

    #[tokio::test]
    async fn a_program_hears_which_flags_are_on() {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (from, to) = tokio::io::split(ours);
        let (read, mut write) = tokio::io::split(theirs);
        let mut read = BufReader::new(read).lines();
        let pot = Extension::new();
        pot.command("status", |pot, _| async move { Ok(format!("{} {}", pot.flag("fast"), pot.flag("other"))) });
        tokio::spawn({
            let pot = pot.clone();
            async move { pot.run_over(from, to).await }
        });
        for (id, flags) in [("a", json!({"fast": true})), ("b", json!({"fast": false})), ("c", json!({}))] {
            let q = json!({"jsonrpc": "2.0", "method": "program.asked", "params": {"id": id, "part": "command", "name": "status", "flags": flags, "input": {"text": ""}}});
            write.write_all(format!("{q}\n").as_bytes()).await.unwrap();
        }
        let mut said = std::collections::BTreeMap::new();
        while said.len() < 3 {
            let m: Value = serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
            if m["method"] == "program/answer" {
                said.insert(m["params"]["id"].as_str().unwrap().to_string(), m["params"]["output"]["text"].as_str().unwrap().to_string());
            }
            write.write_all(format!("{}\n", json!({"jsonrpc": "2.0", "id": m["id"], "result": {}})).as_bytes()).await.unwrap();
        }
        assert_eq!(said.into_values().collect::<Vec<_>>(), ["true false", "false false", "false false"]);
        assert!(!pot.flag("fast"));
    }

    #[tokio::test]
    async fn a_program_answers_for_a_model_piece_by_piece_and_ends_when_nobody_waits() {
        struct Left(mpsc::UnboundedSender<()>);
        impl Drop for Left {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (from, to) = tokio::io::split(ours);
        let (read, mut write) = tokio::io::split(theirs);
        let mut read = BufReader::new(read).lines();
        let (tx, mut left) = mpsc::unbounded_channel();
        let pot = Extension::new();
        pot.provider("own", move |r, stream| {
            let tx = tx.clone();
            async move {
                match r.model.as_str() {
                    "busy" => return Err(ProgramError { why: "too many".into(), retry: true }),
                    "slow" => {
                        let _left = Left(tx);
                        std::future::pending::<()>().await;
                    }
                    _ => stream.text("hel").await,
                }
                Ok(ModelReply { message: Message::assistant_text("hello"), stop_reason: StopReason::EndTurn, usage: Usage::default() })
            }
        });
        let running = tokio::spawn({
            let pot = pot.clone();
            async move { pot.run_over(from, to).await }
        });
        for (id, model) in [("a", "m"), ("b", "busy"), ("c", "slow")] {
            let q = json!({"jsonrpc": "2.0", "method": "program.asked", "params": {"id": id, "part": "provider", "name": "own", "input": {"model": model}}});
            write.write_all(format!("{q}\n").as_bytes()).await.unwrap();
        }
        let (mut answers, mut pieces) = (HashMap::new(), vec![]);
        while answers.len() < 2 {
            let m: Value = serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
            match m["method"].as_str().unwrap() {
                "program/answer" => _ = answers.insert(m["params"]["id"].as_str().unwrap().to_string(), m["params"].clone()),
                "program/stream" => pieces.push(m["params"].clone()),
                _ => {}
            }
            write.write_all(format!("{}\n", json!({"jsonrpc": "2.0", "id": m["id"], "result": {}})).as_bytes()).await.unwrap();
        }
        assert_eq!(pieces, [json!({"id": "a", "text": "hel"})]);
        assert_eq!((&answers["a"]["output"]["message"]["content"][0]["text"], &answers["a"]["output"]["stop_reason"]), (&json!("hello"), &json!("end_turn")));
        assert_eq!((&answers["b"]["error"], &answers["b"]["retry"]), (&json!("too many"), &json!(true)));
        write.write_all(b"{\"jsonrpc\": \"2.0\", \"method\": \"program.dropped\", \"params\": {\"id\": \"c\"}}\n").await.unwrap();
        left.recv().await.unwrap();
        drop((read, write));
        running.await.unwrap().unwrap();
    }
}

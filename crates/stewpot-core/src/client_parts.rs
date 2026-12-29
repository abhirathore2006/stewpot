//! Models, memory, a reviewer and summaries that a connected program serves (SDK-8, CTX-2).
//!
//! It speaks as the program of a plugin does, but nobody installed it: it is a client that may do everything, and what
//! it serves is there for the sessions of its own user, while it is connected. Nothing uses it unless a session names it.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_policy::ReviewerVerdict;
use stewpot_protocol::{ErrorCode, Message, ModelInfo, Notification, ProgramAnswerParams, ProgramAsked, ProgramDropped, ProgramPart, ProgramServeParams, ProgramStreamParams, RpcError, ServedPart, SessionId};
use tokio::sync::{mpsc, oneshot, Notify};

use crate::engine::ClientCtx;
use crate::programs::{Asked, Failed};
use crate::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderErrorKind, Takes, CLIENT_PREFIX};
use crate::runtime::Runtime;
use crate::session::{lock, Session};

/// Most parts of one client, and most models of a part.
const MAX_PARTS: usize = 32;
const MAX_MODELS: usize = 200;
/// Most questions that wait for one client.
const MAX_ASKED: usize = 64;
/// How long a client may take to come back, such as after the service was started again.
const BACK: Duration = Duration::from_secs(5);
/// How long after its start Stewpot waits for the memory of a session that it opens again.
const START: Duration = Duration::from_secs(10);
/// Longest wait for a verdict.
const VERDICT: Duration = Duration::from_secs(60);
/// Longest wait for a summary.
const SUMMARY: Duration = Duration::from_secs(120);

struct Serving {
    client_id: String,
    owner: String,
    part: ServedPart,
    to: mpsc::UnboundedSender<Notification>,
}

/// A question, and the client that has to answer it.
struct Question {
    client_id: String,
    owner: String,
    part: ProgramPart,
    name: String,
    to: mpsc::UnboundedSender<Notification>,
    waits: Asked,
}

/// Under one lock, so that no question is put to a client that has just gone.
#[derive(Default)]
struct All {
    /// Of two with one name, the last counts.
    served: Vec<Serving>,
    asked: HashMap<String, Question>,
}

impl All {
    fn last(&self, owner: &str, part: ProgramPart, name: &str) -> Option<&Serving> {
        self.served.iter().rfind(|s| s.owner == owner && s.part.part == part && s.part.name == name)
    }
}

/// What the clients of this process serve.
pub(crate) struct ClientParts {
    all: Mutex<All>,
    came: Notify,
    since: tokio::time::Instant,
}

impl Default for ClientParts {
    fn default() -> Self {
        ClientParts { all: Mutex::default(), came: Notify::new(), since: tokio::time::Instant::now() }
    }
}

fn dropped(to: &mpsc::UnboundedSender<Notification>, id: String) {
    let _ = to.send(Notification { jsonrpc: "2.0".into(), method: "program.dropped".into(), params: json!(ProgramDropped { id }) });
}

fn said(part: ProgramPart) -> &'static str {
    match part {
        ProgramPart::Provider => "models",
        ProgramPart::Memory => "memory",
        ProgramPart::Summary => "summaries",
        _ => "reviewer",
    }
}

fn is_name(n: &str) -> bool {
    (1..=64).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// The name in `client.NAME/MODEL`, and the model.
pub(crate) fn model_of(spec: &str) -> Option<(&str, &str)> {
    spec.strip_prefix(CLIENT_PREFIX)?.split_once('/').filter(|(n, m)| is_name(n) && !m.trim().is_empty())
}

/// A question that is open. When whoever asked is gone, it is taken back.
struct Open<'a> {
    parts: &'a ClientParts,
    id: String,
    to: mpsc::UnboundedSender<Notification>,
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        if lock(&self.parts.all).asked.remove(&self.id).is_some() {
            dropped(&self.to, std::mem::take(&mut self.id));
        }
    }
}

impl ClientParts {
    /// `program/serve`: from now on, this is all that the client serves.
    pub fn serve(&self, client: &ClientCtx, p: ProgramServeParams) -> Result<(), RpcError> {
        if client.sessions.is_some() || client.agent.is_some() {
            return Err(RpcError::forbidden("a token for single sessions cannot serve parts of Stewpot"));
        }
        let bad = |why: &str| Err(RpcError::invalid_params(why));
        if p.parts.len() > MAX_PARTS {
            return bad("a client serves at most 32 parts");
        }
        for (i, s) in p.parts.iter().enumerate() {
            if !matches!(s.part, ProgramPart::Provider | ProgramPart::Memory | ProgramPart::Reviewer | ProgramPart::Summary) {
                return bad("a client serves models (provider), memory, reviewers and summaries; everything else needs a plugin");
            }
            if !is_name(&s.name) {
                return bad("the name of a part has up to 64 letters, digits, - and _");
            }
            if s.models.len() > MAX_MODELS || s.models.iter().any(|m| m.trim().is_empty() || m.len() > 200 || m.chars().any(crate::questions::hidden)) {
                return bad("a part has at most 200 models, with names of up to 200 characters");
            }
            if p.parts[..i].iter().any(|o| (o.part, &o.name) == (s.part, &s.name)) {
                return bad("two parts of a kind have the same name");
            }
        }
        {
            let mut all = lock(&self.all);
            all.served.retain(|s| s.client_id != client.client_id);
            // Often it is the same program with a new connection, and nobody has noticed yet that the old one is dead. What
            // the other was asked is asked here again. When this one goes, the other counts again.
            all.asked.retain(|id, q| {
                let stays = q.client_id == client.client_id || q.owner != client.owner || !p.parts.iter().any(|n| (n.part, &n.name) == (q.part, &q.name));
                if !stays {
                    dropped(&q.to, id.clone());
                }
                stays
            });
            all.served.extend(p.parts.into_iter().map(|part| Serving { client_id: client.client_id.clone(), owner: client.owner.clone(), part, to: client.outbound.clone() }));
        }
        self.came.notify_waiters();
        Ok(())
    }

    /// The client is gone. Whoever waits for an answer of it hears that.
    pub fn gone(&self, client_id: &str) {
        let mut all = lock(&self.all);
        all.served.retain(|s| s.client_id != client_id);
        all.asked.retain(|_, q| q.client_id != client_id);
    }

    pub fn is_served(&self, owner: &str, part: ProgramPart, name: &str) -> bool {
        self.found(owner, part, name).is_some()
    }

    fn found(&self, owner: &str, part: ProgramPart, name: &str) -> Option<ServedPart> {
        lock(&self.all).last(owner, part, name).map(|s| s.part.clone())
    }

    /// Stewpot has just started, and a session is opened again that wants this memory. It is read only then, and programs
    /// need a moment to come back.
    pub async fn wait_for_memory(&self, owner: &str, name: &str) {
        loop {
            let came = self.came.notified();
            tokio::pin!(came);
            came.as_mut().enable();
            if self.is_served(owner, ProgramPart::Memory, name) || tokio::time::timeout_at(self.since + START, came).await.is_err() {
                return;
            }
        }
    }

    /// The models that programs of this user said they have.
    pub fn models(&self, owner: &str) -> Vec<ModelInfo> {
        let all = lock(&self.all);
        let of = |s: &Serving| s.part.models.iter().map(|m| ModelInfo { model: format!("{CLIENT_PREFIX}{}/{m}", s.part.name), name: None, context: None }).collect::<Vec<_>>();
        let counts = |s: &&Serving| s.owner == owner && s.part.part == ProgramPart::Provider && all.last(owner, s.part.part, &s.part.name).is_some_and(|l| l.client_id == s.client_id);
        all.served.iter().filter(counts).flat_map(of).collect()
    }

    /// `program/answer`. Only who was asked can.
    pub fn answer(&self, client: &ClientCtx, a: ProgramAnswerParams) -> Result<(), RpcError> {
        let mut all = lock(&self.all);
        let its = all.asked.get(&a.id).is_some_and(|q| q.client_id == client.client_id);
        let Some(q) = its.then(|| all.asked.remove(&a.id)).flatten() else { return Err(nobody_waits(&all, client)) };
        let _ = q.waits.answer.send(match a.error {
            Some(e) => Err(Failed { why: format!("the program says: {}", e.chars().take(500).collect::<String>()), retry: a.retry }),
            None => Ok(a.output),
        });
        Ok(())
    }

    /// `program/stream`.
    pub fn piece(&self, client: &ClientCtx, p: ProgramStreamParams) -> Result<(), RpcError> {
        let all = lock(&self.all);
        let to = all.asked.get(&p.id).filter(|q| q.client_id == client.client_id).and_then(|q| q.waits.pieces.as_ref()).ok_or_else(|| nobody_waits(&all, client))?;
        crate::programs::pass_on(p, to);
        Ok(())
    }

    fn put(&self, owner: &str, session: Option<&SessionId>, (part, name, input): (ProgramPart, &str, &Value), answer: oneshot::Sender<Result<Value, Failed>>, pieces: Option<DeltaSink>) -> Result<Option<Open<'_>>, Failed> {
        let mut all = lock(&self.all);
        let Some((client_id, to)) = all.last(owner, part, name).map(|s| (s.client_id.clone(), s.to.clone())) else { return Ok(None) };
        if all.asked.values().filter(|q| q.client_id == client_id).count() >= MAX_ASKED {
            return Err(Failed { why: format!("the program that serves {} {name} has {MAX_ASKED} questions to answer already", said(part)), retry: true });
        }
        let id = crate::ids::new_id("ask");
        let asked = ProgramAsked { id: id.clone(), part, name: name.into(), session_id: session.cloned(), flags: Default::default(), input: input.clone() };
        all.asked.insert(id.clone(), Question { client_id, owner: owner.into(), part, name: name.into(), to: to.clone(), waits: Asked { answer, pieces } });
        // If its connection is just closing, it is told to be gone in a moment.
        let _ = to.send(Notification { jsonrpc: "2.0".into(), method: "program.asked".into(), params: json!(asked) });
        Ok(Some(Open { parts: self, id, to }))
    }

    /// Ask the client that serves this part for the sessions of `owner`. `back`: how long to wait until there is one.
    async fn ask(&self, owner: &str, session: Option<&SessionId>, what: (ProgramPart, &str, Value), (wait, back): (Duration, Duration), pieces: Option<DeltaSink>) -> Result<Value, Failed> {
        let (part, name) = (what.0, what.1);
        let (end, retry) = (tokio::time::Instant::now() + wait, true);
        let mut until = end.min(tokio::time::Instant::now() + back);
        loop {
            // From here on it hears of one that comes.
            let came = self.came.notified();
            tokio::pin!(came);
            came.as_mut().enable();
            let (tx, rx) = oneshot::channel();
            let Some(_open) = self.put(owner, session, (part, name, &what.2), tx, pieces.clone())? else {
                if tokio::time::timeout_at(until, came).await.is_err() {
                    return Err(Failed { why: format!("no connected program serves {} {name}", said(part)), retry });
                }
                continue;
            };
            match tokio::time::timeout_at(end, rx).await {
                Ok(Ok(a)) => return a,
                // Whoever asks a model tries again by itself.
                Ok(Err(_)) if part == ProgramPart::Provider => return Err(Failed { why: format!("the program that serves {} {name} went away", said(part)), retry }),
                Ok(Err(_)) => until = end.min(tokio::time::Instant::now() + back),
                Err(_) => return Err(format!("the program that serves {} {name} did not answer in {} s", said(part), wait.as_secs()).into()),
            }
        }
    }
}

fn nobody_waits(all: &All, client: &ClientCtx) -> RpcError {
    if all.served.iter().any(|s| s.client_id == client.client_id) {
        RpcError::not_found("nobody waits for an answer with this ID")
    } else {
        RpcError::new(ErrorCode::Forbidden, "only the program of a plugin, or one that serves parts, answers what it was asked")
    }
}

/// Whether a new session gets what it names. Later, one that is not there is an error of the turn.
pub(crate) fn check(rt: &Runtime, owner: &str, p: &stewpot_protocol::SessionCreateParams) -> Result<(), RpcError> {
    let model = p.model.iter().chain(&p.reviewer_model).filter_map(|m| model_of(m)).map(|(n, _)| (ProgramPart::Provider, n));
    let named = [(ProgramPart::Memory, &p.memory), (ProgramPart::Reviewer, &p.reviewer), (ProgramPart::Summary, &p.summarizer)];
    let named = named.into_iter().filter_map(|(part, n)| Some((part, n.as_deref()?)));
    match named.chain(model).find(|(part, n)| !rt.clients.is_served(owner, *part, n)) {
        Some((part, n)) => Err(RpcError::invalid_params(format!("no connected program serves {} {n}", said(part)))),
        None => Ok(()),
    }
}

/// What memory is asked. A session waits for it to open, so a client that is gone is not waited for.
pub(crate) async fn ask_memory(rt: &Runtime, owner: &str, name: &str, input: Value, wait: Duration) -> Result<Value, String> {
    rt.clients.ask(owner, None, (ProgramPart::Memory, name, input), (wait, Duration::ZERO), None).await.map_err(|f| f.why)
}

/// What the reviewer `name` says of an action. Without a verdict the action is refused, as with a model (POL-13).
pub(crate) async fn review(rt: &Runtime, s: &Session, name: &str, req: &crate::reviewer::ReviewRequest) -> ReviewerVerdict {
    let owner = lock(&s.meta).owner.clone();
    match rt.clients.ask(&owner, Some(&s.id), (ProgramPart::Reviewer, name, req.body()), (VERDICT, BACK), None).await {
        Ok(v) => crate::reviewer::parse_verdict(&v.to_string()),
        Err(f) => ReviewerVerdict::Failed(f.why),
    }
}

/// The program that sums up for a session.
pub(crate) struct Summarizer<'a> {
    pub rt: &'a Runtime,
    pub session: &'a Session,
    pub name: &'a str,
}

#[async_trait]
impl crate::interfaces::ContextStrategy for Summarizer<'_> {
    async fn summarize(&self, system: &str, messages: &[Message], instructions: &str) -> Result<String, String> {
        let owner = lock(&self.session.meta).owner.clone();
        let input = json!({"system": system, "messages": messages, "instructions": instructions});
        let said = self.rt.clients.ask(&owner, Some(&self.session.id), (ProgramPart::Summary, self.name, input), (SUMMARY, BACK), None).await.map_err(|f| f.why)?;
        match said["summary"].as_str().map(str::trim) {
            Some(t) if !t.is_empty() => Ok(t.into()),
            _ => Err(format!("the program that serves summaries {} gave none", self.name)),
        }
    }
}

/// Models that a client answers for: those of `client.NAME`.
pub(crate) struct OfClient {
    id: String,
}

impl OfClient {
    pub fn new(name: &str) -> Self {
        OfClient { id: format!("{CLIENT_PREFIX}{name}") }
    }

    fn name(&self) -> &str {
        self.id.strip_prefix(CLIENT_PREFIX).unwrap_or_default()
    }
}

#[async_trait]
impl ModelProvider for OfClient {
    fn id(&self) -> &str {
        &self.id
    }

    fn takes(&self, _: &str) -> Takes {
        let Some(at) = crate::extras::current() else { return Takes::default() };
        let owner = lock(&at.session.meta).owner.clone();
        at.rt.clients.found(&owner, ProgramPart::Provider, self.name()).map_or(Takes::default(), |p| Takes { pictures: p.pictures, pdfs: p.pdfs })
    }

    async fn complete(&self, req: &ModelRequest, deltas: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let at = crate::extras::current().ok_or_else(|| ProviderError::new(ProviderErrorKind::Other, "the models of a connected program work only in a session".to_string()))?;
        let owner = lock(&at.session.meta).owner.clone();
        let what = (ProgramPart::Provider, self.name(), crate::plugin_models::asked_of(req));
        let said = at.rt.clients.ask(&owner, Some(&at.session.id), what, (crate::plugin_models::ANSWER, BACK), Some(deltas.clone())).await;
        crate::plugin_models::answer_of(said, &format!("the program that serves models {}", self.name()), req)
    }
}

/// The same outside of a session, only to say what the model takes.
pub(crate) struct Known {
    id: String,
    takes: Takes,
}

/// `None` if nobody serves it for this user.
pub(crate) fn known(rt: &Runtime, owner: &str, spec: &str) -> Option<Known> {
    let (name, _) = model_of(spec)?;
    let p = rt.clients.found(owner, ProgramPart::Provider, name)?;
    Some(Known { id: format!("{CLIENT_PREFIX}{name}"), takes: Takes { pictures: p.pictures, pdfs: p.pdfs } })
}

#[async_trait]
impl ModelProvider for Known {
    fn id(&self) -> &str {
        &self.id
    }

    fn takes(&self, _: &str) -> Takes {
        self.takes
    }

    async fn complete(&self, _: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        Err(ProviderError::new(ProviderErrorKind::Other, "only a session can ask it".to_string()))
    }
}

/// Whether the model is one that a connected program answers for.
pub(crate) fn is_model(spec: &str) -> bool {
    spec.starts_with(CLIENT_PREFIX)
}

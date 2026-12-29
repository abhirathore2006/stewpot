//! Models, memory and a reviewer that a connected program serves (SDK-8).
//!
//! It speaks as the program of a plugin does, but nobody installed it: it is a client that may do everything, and what
//! it serves is there for the sessions of its own user, while it is connected. Nothing uses it unless a session names it.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_policy::ReviewerVerdict;
use stewpot_protocol::{ErrorCode, ModelInfo, Notification, ProgramAnswerParams, ProgramAsked, ProgramDropped, ProgramPart, ProgramServeParams, ProgramStreamParams, RpcError, ServedPart, SessionId};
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
/// Longest wait for a verdict.
const VERDICT: Duration = Duration::from_secs(60);

struct Serving {
    client_id: String,
    owner: String,
    part: ServedPart,
    to: mpsc::UnboundedSender<Notification>,
}

/// Under one lock, so that no question is put to a client that has just gone.
#[derive(Default)]
struct All {
    served: Vec<Serving>,
    /// By ID, with the client that has to answer.
    asked: HashMap<String, (String, Asked)>,
}

/// What the clients of this process serve.
#[derive(Default)]
pub(crate) struct ClientParts {
    all: Mutex<All>,
    came: Notify,
}

fn said(part: ProgramPart) -> &'static str {
    match part {
        ProgramPart::Provider => "models",
        ProgramPart::Memory => "memory",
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
            let _ = self.to.send(Notification { jsonrpc: "2.0".into(), method: "program.dropped".into(), params: json!(ProgramDropped { id: std::mem::take(&mut self.id) }) });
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
            if !matches!(s.part, ProgramPart::Provider | ProgramPart::Memory | ProgramPart::Reviewer) {
                return bad("a client serves models (provider), memory and reviewers; everything else needs a plugin");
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
            // Whoever came last counts: often it is the same program with a new connection.
            all.served.retain(|s| s.client_id != client.client_id && !(s.owner == client.owner && p.parts.iter().any(|n| (n.part, &n.name) == (s.part.part, &s.part.name))));
            all.served.extend(p.parts.into_iter().map(|part| Serving { client_id: client.client_id.clone(), owner: client.owner.clone(), part, to: client.outbound.clone() }));
        }
        self.came.notify_waiters();
        Ok(())
    }

    /// The client is gone. Whoever waits for an answer of it hears that.
    pub fn gone(&self, client_id: &str) {
        let mut all = lock(&self.all);
        all.served.retain(|s| s.client_id != client_id);
        all.asked.retain(|_, (c, _)| c != client_id);
    }

    pub fn is_served(&self, owner: &str, part: ProgramPart, name: &str) -> bool {
        self.found(owner, part, name).is_some()
    }

    fn found(&self, owner: &str, part: ProgramPart, name: &str) -> Option<ServedPart> {
        lock(&self.all).served.iter().find(|s| s.owner == owner && s.part.part == part && s.part.name == name).map(|s| s.part.clone())
    }

    /// The models that programs of this user said they have.
    pub fn models(&self, owner: &str) -> Vec<ModelInfo> {
        let all = lock(&self.all);
        let of = |s: &Serving| s.part.models.iter().map(|m| ModelInfo { model: format!("{CLIENT_PREFIX}{}/{m}", s.part.name), name: None, context: None }).collect::<Vec<_>>();
        all.served.iter().filter(|s| s.owner == owner && s.part.part == ProgramPart::Provider).flat_map(of).collect()
    }

    /// `program/answer`. Only who was asked can.
    pub fn answer(&self, client: &ClientCtx, a: ProgramAnswerParams) -> Result<(), RpcError> {
        let mut all = lock(&self.all);
        let its = all.asked.get(&a.id).is_some_and(|(c, _)| *c == client.client_id);
        let Some((_, waits)) = its.then(|| all.asked.remove(&a.id)).flatten() else { return Err(nobody_waits(&all, client)) };
        let _ = waits.answer.send(match a.error {
            Some(e) => Err(Failed { why: format!("the program says: {}", e.chars().take(500).collect::<String>()), retry: a.retry }),
            None => Ok(a.output),
        });
        Ok(())
    }

    /// `program/stream`.
    pub fn piece(&self, client: &ClientCtx, p: ProgramStreamParams) -> Result<(), RpcError> {
        let all = lock(&self.all);
        let to = all.asked.get(&p.id).filter(|(c, _)| *c == client.client_id).and_then(|(_, a)| a.pieces.as_ref()).ok_or_else(|| nobody_waits(&all, client))?;
        crate::programs::pass_on(p, to);
        Ok(())
    }

    fn put(&self, owner: &str, session: Option<&SessionId>, (part, name, input): (ProgramPart, &str, &Value), answer: oneshot::Sender<Result<Value, Failed>>, pieces: Option<DeltaSink>) -> Result<Option<Open<'_>>, Failed> {
        let mut all = lock(&self.all);
        let Some((client_id, to)) = all.served.iter().find(|s| s.owner == owner && s.part.part == part && s.part.name == name).map(|s| (s.client_id.clone(), s.to.clone())) else { return Ok(None) };
        if all.asked.values().filter(|(c, _)| *c == client_id).count() >= MAX_ASKED {
            return Err(Failed { why: format!("the program that serves {} {name} has {MAX_ASKED} questions to answer already", said(part)), retry: true });
        }
        let id = crate::ids::new_id("ask");
        let asked = ProgramAsked { id: id.clone(), part, name: name.into(), session_id: session.cloned(), flags: Default::default(), input: input.clone() };
        all.asked.insert(id.clone(), (client_id, Asked { answer, pieces }));
        // If its connection is just closing, it is told to be gone in a moment.
        let _ = to.send(Notification { jsonrpc: "2.0".into(), method: "program.asked".into(), params: json!(asked) });
        Ok(Some(Open { parts: self, id, to }))
    }

    /// Ask the client that serves this part for the sessions of `owner`. `back`: how long to wait until there is one.
    async fn ask(&self, owner: &str, session: Option<&SessionId>, what: (ProgramPart, &str, Value), (wait, back): (Duration, Duration), pieces: Option<DeltaSink>) -> Result<Value, Failed> {
        let (part, name) = (what.0, what.1);
        let (now, retry) = (tokio::time::Instant::now(), true);
        let (_open, answer) = loop {
            // From here on it hears of one that comes.
            let came = self.came.notified();
            tokio::pin!(came);
            came.as_mut().enable();
            let (tx, rx) = oneshot::channel();
            if let Some(open) = self.put(owner, session, (part, name, &what.2), tx, pieces.clone())? {
                break (open, rx);
            }
            if tokio::time::timeout_at(now + back.min(wait), came).await.is_err() {
                return Err(Failed { why: format!("no connected program serves {} {name}", said(part)), retry });
            }
        };
        match tokio::time::timeout_at(now + wait, answer).await {
            Ok(Ok(a)) => a,
            Ok(Err(_)) => Err(Failed { why: format!("the program that serves {} {name} went away", said(part)), retry }),
            Err(_) => Err(format!("the program that serves {} {name} did not answer in {} s", said(part), wait.as_secs()).into()),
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
    let named = p.memory.iter().map(|n| (ProgramPart::Memory, n.as_str())).chain(p.reviewer.iter().map(|n| (ProgramPart::Reviewer, n.as_str())));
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

/// Whether the model is one that a connected program answers for.
pub(crate) fn is_model(spec: &str) -> bool {
    spec.starts_with(CLIENT_PREFIX)
}

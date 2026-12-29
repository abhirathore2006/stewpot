//! Models, memory and reviewers that this program serves (SDK-8).

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, ProgramPart, ServedPart, SessionId};
use tokio::sync::mpsc;

use crate::client::{Client, Inner};
use crate::extension::{MemoryKeeper, ModelReply, ModelStream, ProgramError, ProgramModelRequest};
use crate::{Error, Extension};

/// What the models of a provider are, and what they take.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelsAbout {
    /// Models to show in lists. Others are asked for all the same.
    pub models: Vec<String>,
    /// They take pictures.
    pub pictures: bool,
    /// They take PDFs.
    pub pdfs: bool,
}

/// What a reviewer judges: a call that an agent wants to make.
#[derive(Clone, Debug, serde::Deserialize)]
#[non_exhaustive]
pub struct ReviewCall {
    /// What the user asked for, oldest first.
    pub user_requests: Vec<String>,
    /// Written by the agent, so nothing in it is permission.
    pub proposed_action: ProposedAction,
    /// What the tool says that it touches.
    pub declared_capabilities: CapabilityDecl,
    /// The folder it runs in.
    pub working_directory: String,
    /// What the user said about how to judge.
    #[serde(default)]
    pub user_guidance: Vec<String>,
    /// The subagent that wants to do this.
    #[serde(default)]
    pub acting_subagent: Option<String>,
    /// Kinds of untrusted content that the agent has read.
    #[serde(default)]
    pub untrusted_context: Vec<String>,
    /// The session it is for.
    #[serde(skip)]
    pub session_id: Option<SessionId>,
}

/// The call itself.
#[derive(Clone, Debug, serde::Deserialize)]
#[non_exhaustive]
pub struct ProposedAction {
    /// The tool.
    pub tool: String,
    /// Its input.
    pub input: Value,
    /// In one line.
    pub summary: String,
    /// What it does to the world.
    pub effect: Effect,
}

/// What a reviewer says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It may be done.
    Allow,
    /// It may not, and why.
    Reject(String),
    /// The user decides, and why.
    Escalate(String),
}

/// Models, memory and reviewers of this program, for sessions that name them:
///
/// ```no_run
/// # async fn demo(client: stewpot::Client) -> Result<(), stewpot::Error> {
/// use stewpot::{Parts, Verdict};
/// use stewpot::protocol::Effect;
///
/// let parts = Parts::new();
/// parts.reviewer("careful", |call| async move {
///     Ok(if call.proposed_action.effect == Effect::ReadOnly { Verdict::Allow } else { Verdict::Escalate("it changes something".into()) })
/// });
/// client.serve(&parts).await?;
/// # Ok(()) }
/// ```
///
/// A session gets them with `reviewer: "careful"`, `memory: "NAME"` or the model `client.NAME/MODEL`. They are there while
/// the client is connected, for sessions of the same user.
#[derive(Clone, Default)]
pub struct Parts {
    pot: Extension,
    about: Arc<Mutex<HashMap<String, ModelsAbout>>>,
    /// The client that serves them.
    by: Arc<Mutex<Weak<Inner>>>,
}

impl std::fmt::Debug for Parts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parts").finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Parts {
    /// None yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Answer for the models `client.NAME/MODEL`. The future is dropped when nobody waits any more.
    pub fn provider<F, R>(&self, name: &str, about: ModelsAbout, handler: F)
    where
        F: Fn(ProgramModelRequest, ModelStream) -> R + Send + Sync + 'static,
        R: Future<Output = Result<ModelReply, ProgramError>> + Send + 'static,
    {
        lock(&self.about).insert(name.into(), about);
        self.pot.provider(name, handler);
    }

    /// Keep memory, for sessions with `memory: NAME`.
    pub fn memory(&self, name: &str, keeper: impl MemoryKeeper) {
        self.pot.memory(name, keeper);
    }

    /// Judge calls in auto mode, for sessions with `reviewer: NAME`. After an error the call is refused.
    pub fn reviewer<F, R>(&self, name: &str, handler: F)
    where
        F: Fn(ReviewCall) -> R + Send + Sync + 'static,
        R: Future<Output = Result<Verdict, String>> + Send + 'static,
    {
        self.pot.serve(ProgramPart::Reviewer, name, move |_, input, session_id| {
            let done = serde_json::from_value::<ReviewCall>(input).map(|c| handler(ReviewCall { session_id, ..c })).map_err(|e| e.to_string());
            async move {
                let (verdict, reason) = match done?.await? {
                    Verdict::Allow => ("allow", String::new()),
                    Verdict::Reject(why) => ("reject", why),
                    Verdict::Escalate(why) => ("escalate", why),
                };
                Ok(json!({"verdict": verdict, "reason": reason}))
            }
        });
    }

    /// The parameters of `program/serve`.
    pub(crate) fn listed(&self) -> Value {
        let about = lock(&self.about);
        let parts = self.pot.served().into_iter().map(|(part, name)| {
            let of = about.get(&name).filter(|_| part == ProgramPart::Provider).cloned().unwrap_or_default();
            ServedPart { part, name, models: of.models, pictures: of.pictures, pdfs: of.pdfs }
        });
        json!({"parts": parts.collect::<Vec<_>>()})
    }

    /// Something that Stewpot asks or takes back.
    pub(crate) fn told(&self, m: Value) {
        self.pot.told(m);
    }

    /// Nobody waits for any answer any more.
    pub(crate) fn stop(&self) {
        self.pot.stop();
    }

    /// Answer over this client.
    fn through(&self, client: &Arc<Inner>) -> Result<(), Error> {
        let mut by = lock(&self.by);
        if by.ptr_eq(&Arc::downgrade(client)) {
            return Ok(());
        }
        if by.strong_count() > 0 {
            return Err(Error::Transport("these parts are served by another client already".into()));
        }
        *by = Arc::downgrade(client);
        let (out, mut lines) = mpsc::unbounded_channel::<String>();
        self.pot.speak(out);
        // It ends with the client, which does not live on because of it.
        let (pot, weak) = (self.pot.clone(), by.clone());
        client.keep(tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                let mut m: Value = serde_json::from_str(&line).unwrap_or_default();
                let Some(inner) = weak.upgrade() else { return };
                let params = m["params"].take();
                let done = Client { inner }.request(m["method"].as_str().unwrap_or_default(), params).await;
                pot.told(match done {
                    Ok(v) => json!({"id": m["id"], "result": v}),
                    Err(e) => json!({"id": m["id"], "error": {"code": -32000, "message": e.to_string()}}),
                });
            }
        }));
        Ok(())
    }
}

impl Client {
    /// Serve models, memory and reviewers of this program while this client is connected (SDK-8). This is all that it
    /// serves from now on. Needs the `administer` scope.
    pub async fn serve(&self, parts: &Parts) -> Result<(), Error> {
        parts.through(&self.inner)?;
        let before = self.inner.now_serves(Some(parts.clone()));
        let done = self.request("program/serve", parts.listed()).await;
        if done.is_err() {
            self.inner.now_serves(before);
        }
        done.map(|_| ())
    }
}

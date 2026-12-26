//! Task updates sent to an address the remote caller names (A2A push notifications).
//!
//! A2A 1.0: `CreateTaskPushNotificationConfig` and its three siblings, and
//! `configuration.taskPushNotificationConfig` on a message. Each update is a POST of a `StreamResponse`
//! as `application/a2a+json`, with the `Authorization` the caller gave. A2A 0.3: the
//! `tasks/pushNotificationConfig/*` methods; what is sent is the task, as `application/json`.
//!
//! The address comes from a remote caller, so it is untrusted (ADP-9). The operator has to turn this
//! on; the transport refuses internal addresses and does not follow redirects; and the caller only
//! learns that an address is not accepted, not why, so that it cannot map the network. Updates end when the
//! token that asked for them is revoked or expires. Credentials
//! stay in memory, are left out of answers and logs, and go with the task.
//!
//! Updates of one configuration arrive in order. Pieces of an answer that come up while another
//! update is on its way are sent as one.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use stewpot_core::interfaces::{Webhook, WebhookError, WebhookFormat, WebhookSender};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::http::Access;
use crate::a2a::{error_code, is_terminal_update, lock, v1, A2aError, A2aState, Task};

/// Configurations one task can have.
const MAX_PER_TASK: usize = 5;
/// Configurations of all tasks together.
const MAX_IN_ALL: usize = 200;
/// Tries for one update: at once, then after about 5 seconds, 5 minutes and 30 minutes.
const TRIES: u32 = 4;
/// How long pieces of an answer are gathered before they are sent.
const GATHER: Duration = Duration::from_secs(1);
/// Updates waiting for one receiver. With more, it gets the task as it is instead.
const MAX_WAITING: usize = 100;

/// Turns push notifications on.
#[derive(Clone)]
pub struct PushOptions {
    /// Sends them, and checks where a connection really goes.
    pub sender: Arc<dyn WebhookSender>,
    /// Allow addresses on this computer and the private network.
    pub allow_internal: bool,
}

impl std::fmt::Debug for PushOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushOptions").field("allow_internal", &self.allow_internal).finish_non_exhaustive()
    }
}

/// What a caller asked for, checked.
#[derive(Clone)]
pub(crate) struct Config {
    id: String,
    url: String,
    token: Option<String>,
    scheme: Option<String>,
    credentials: Option<String>,
    is_v1: bool,
}

/// The configurations of one task.
#[derive(Default)]
pub(crate) struct Configs(Mutex<HashMap<String, (Config, CancellationToken)>>);

/// The configuration that comes with a message, if any.
pub(crate) fn inline(params: &Value, is_v1: bool) -> Option<&Value> {
    let key = if is_v1 { "/configuration/taskPushNotificationConfig" } else { "/configuration/pushNotificationConfig" };
    params.pointer(key).filter(|c| !c.is_null())
}

fn supported(push: Option<&PushOptions>) -> Result<&PushOptions, A2aError> {
    push.ok_or_else(|| A2aError::new(error_code::PUSH_NOT_SUPPORTED, "push notifications are not supported"))
}

/// Check a configuration. `v` has the fields of `TaskPushNotificationConfig` (1.0) or
/// `PushNotificationConfig` (0.3).
pub(crate) async fn check(push: Option<&PushOptions>, v: &Value, is_v1: bool) -> Result<Config, A2aError> {
    let push = supported(push)?;
    let text = |v: &Value, k: &str, max: usize| match v.get(k) {
        None | Some(Value::Null) => Ok(None),
        // They become headers.
        Some(Value::String(s)) if s.len() <= max && s.chars().all(|c| (' '..='~').contains(&c)) => Ok(Some(s.clone()).filter(|s| !s.is_empty())),
        Some(_) => Err(A2aError::invalid_params(format!("{k} must be printable ASCII text of at most {max} characters"))),
    };
    let url = text(v, "url", 2000)?.ok_or_else(|| A2aError::invalid_params("url is required"))?;
    let auth = v.get("authentication").filter(|a| !a.is_null());
    let mut scheme = None;
    let mut credentials = None;
    if let Some(a) = auth {
        scheme = if is_v1 { text(a, "scheme", 50)? } else { a.pointer("/schemes/0").and_then(Value::as_str).map(String::from) };
        credentials = text(a, "credentials", 8000)?;
        let named = scheme.as_deref().is_some_and(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)));
        if !named {
            return Err(A2aError::invalid_params("authentication needs the name of an HTTP scheme, such as Bearer"));
        }
        // What cannot be authenticated as asked is refused, not sent without.
        if credentials.is_none() || scheme.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("digest")) {
            return Err(A2aError::invalid_params("authentication needs credentials that can be sent as they are, such as a Bearer token"));
        }
    }
    let config = Config {
        id: text(v, "id", 200)?.unwrap_or_else(|| uuid::Uuid::now_v7().to_string()),
        token: text(v, "token", 2000)?,
        url,
        scheme,
        credentials,
        is_v1,
    };
    if let Err(why) = push.sender.check(&config.url, push.allow_internal).await {
        tracing::warn!("refused the push address of an A2A caller: {why}");
        return Err(A2aError::invalid_params("this push address is not accepted: it has to be an https address on the public internet"));
    }
    Ok(config)
}

/// Send the updates of a task from now on. A configuration with the same ID is replaced.
pub(crate) fn add(state: &A2aState, push: Option<&PushOptions>, task: &Arc<Task>, config: Config, access: &Access) -> Result<Value, A2aError> {
    let push = supported(push)?.clone();
    let rx = task.updates.subscribe();
    let mut all = lock(&task.push.0);
    if task.is_done() {
        return Err(A2aError::new(error_code::UNSUPPORTED_OPERATION, "the task has finished; nothing more would be sent"));
    }
    if !all.contains_key(&config.id) && (all.len() >= MAX_PER_TASK || state.pushing.load(Ordering::SeqCst) >= MAX_IN_ALL) {
        return Err(A2aError::invalid_params("there are too many push configurations; delete one first"));
    }
    let stop = CancellationToken::new();
    let shown = config.shown(task.id());
    if let Some((_, old)) = all.insert(config.id.clone(), (config.clone(), stop.clone())) {
        old.cancel();
    }
    drop(all);
    let counted = Counted::new(&state.pushing);
    let task = task.clone();
    let access = access.clone();
    tokio::spawn(async move {
        let _counted = counted;
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = access.ended() => tracing::info!(task = %task.id(), "no more A2A task updates: the caller's token has ended"),
            _ = deliver(&push, &task, &config, rx, &access) => {}
        }
        // Unless it was replaced in this moment.
        let mut all = lock(&task.push.0);
        if !stop.is_cancelled() {
            all.remove(&config.id);
        }
    });
    Ok(shown)
}

/// A configuration that is being served.
struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn new(n: &Arc<AtomicUsize>) -> Self {
        n.fetch_add(1, Ordering::SeqCst);
        Counted(n.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Config {
    /// As answered to callers: without the credentials and the token.
    fn shown(&self, task: &str) -> Value {
        let mut c = json!({"id": self.id, "url": self.url});
        if let Some(s) = &self.scheme {
            c["authentication"] = if self.is_v1 { json!({"scheme": s}) } else { json!({"schemes": [s]}) };
        }
        if self.is_v1 {
            c["taskId"] = json!(task);
            c
        } else {
            json!({"taskId": task, "pushNotificationConfig": c})
        }
    }
}

/// The four operations. `task` is the one the caller named, or `None` if it has no such task.
pub(crate) async fn handle(state: &A2aState, push: Option<&PushOptions>, task: Option<Arc<Task>>, op: &str, params: &Value, access: &Access) -> Result<Value, A2aError> {
    supported(push)?;
    let task = task.ok_or_else(A2aError::task_not_found)?;
    let is_v1 = v1::is_method(op);
    let id = params.get(if is_v1 { "id" } else { "pushNotificationConfigId" }).and_then(Value::as_str).filter(|i| !i.is_empty());
    match op {
        "CreateTaskPushNotificationConfig" => add(state, push, &task, check(push, params, true).await?, access),
        "tasks/pushNotificationConfig/set" => {
            let v = params.get("pushNotificationConfig").ok_or_else(|| A2aError::invalid_params("pushNotificationConfig is required"))?;
            add(state, push, &task, check(push, v, false).await?, access)
        }
        "GetTaskPushNotificationConfig" | "tasks/pushNotificationConfig/get" => {
            let all = lock(&task.push.0);
            // 0.3 may leave out which one.
            let found = match id {
                Some(i) => all.get(i),
                None if is_v1 => return Err(A2aError::invalid_params("id is required")),
                None => all.values().next(),
            };
            let (c, _) = found.ok_or_else(|| A2aError::new(error_code::TASK_NOT_FOUND, "no such push configuration"))?;
            Ok(Config { is_v1, ..c.clone() }.shown(task.id()))
        }
        "ListTaskPushNotificationConfigs" | "tasks/pushNotificationConfig/list" => {
            let mut found: Vec<Config> = lock(&task.push.0).values().map(|(c, _)| Config { is_v1, ..c.clone() }).collect();
            found.sort_by(|a, b| a.id.cmp(&b.id));
            let list: Vec<Value> = found.iter().map(|c| c.shown(task.id())).collect();
            Ok(if is_v1 { json!({"configs": list, "nextPageToken": ""}) } else { json!(list) })
        }
        "DeleteTaskPushNotificationConfig" | "tasks/pushNotificationConfig/delete" => {
            let id = id.ok_or_else(|| A2aError::invalid_params("the ID of the configuration is required"))?;
            if let Some((_, stop)) = lock(&task.push.0).remove(id) {
                stop.cancel();
            }
            Ok(if is_v1 { json!({}) } else { Value::Null })
        }
        _ => Err(A2aError::new(-32601, format!("method not found: {op}"))),
    }
}

fn is_piece(v: &Value) -> bool {
    v["kind"] == "artifact-update"
}

/// Put an update in line. A piece of the answer joins the piece before it.
fn queue(waiting: &mut VecDeque<Value>, v: Value) {
    if let Some(last) = waiting.back_mut().filter(|l| is_piece(l) && is_piece(&v)) {
        let more = v.pointer("/artifact/parts/0/text").and_then(Value::as_str).unwrap_or_default();
        if let Some(Value::String(t)) = last.pointer_mut("/artifact/parts/0/text") {
            t.push_str(more);
            return;
        }
    }
    waiting.push_back(v);
}

/// Send updates until the task ends or the receiver cannot be reached.
async fn deliver(push: &PushOptions, task: &Task, to: &Config, mut rx: broadcast::Receiver<Value>, access: &Access) {
    let mut waiting: VecDeque<Value> = VecDeque::new();
    loop {
        // Take what is there; wait if there is nothing, or a little if there are only pieces.
        let mut due = None;
        loop {
            let next = match rx.try_recv() {
                Ok(v) => Ok(v),
                Err(broadcast::error::TryRecvError::Lagged(n)) => Err(broadcast::error::RecvError::Lagged(n)),
                Err(broadcast::error::TryRecvError::Closed) if waiting.is_empty() => return,
                Err(broadcast::error::TryRecvError::Closed) => break,
                Err(broadcast::error::TryRecvError::Empty) if waiting.is_empty() => rx.recv().await,
                Err(broadcast::error::TryRecvError::Empty) if waiting.iter().all(is_piece) => {
                    let until = *due.get_or_insert_with(|| tokio::time::Instant::now() + GATHER);
                    match tokio::time::timeout_at(until, rx.recv()).await {
                        Ok(r) => r,
                        Err(_) => break,
                    }
                }
                Err(broadcast::error::TryRecvError::Empty) => break,
            };
            match next {
                // 0.3 sends the task, so pieces of the answer would only repeat it.
                Ok(v) if !to.is_v1 && is_piece(&v) => {}
                Ok(v) if waiting.len() < MAX_WAITING => queue(&mut waiting, v),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Too far behind: the task as it is says it all.
                    waiting.clear();
                    rx = task.updates.subscribe();
                    waiting.push_back(task.snapshot(Some(0)));
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
        let Some(v) = waiting.pop_front() else { continue };
        let last = is_terminal_update(&v);
        if !send(push, task, to, v, access).await || last {
            return;
        }
    }
}

/// Send one update, trying again a few times. False if the receiver is given up.
async fn send(push: &PushOptions, task: &Task, to: &Config, update: Value, access: &Access) -> bool {
    let body = if to.is_v1 { v1::wrapped(update) } else { task.snapshot(None) };
    let mut headers = vec![];
    if let (Some(s), Some(c)) = (&to.scheme, &to.credentials) {
        headers.push(("authorization", format!("{s} {c}")));
    }
    // From A2A 0.3. The 1.0 text only has the field; the official libraries still send it like this.
    if let Some(t) = &to.token {
        headers.push(("x-a2a-notification-token", t.clone()));
    }
    let hook = Webhook {
        url: to.url.clone(),
        allow_internal: push.allow_internal,
        body: body.to_string(),
        format: WebhookFormat::Plain { content_type: if to.is_v1 { "application/a2a+json" } else { "application/json" }, headers },
    };
    for tries in 0..TRIES {
        if !access.live() {
            return false;
        }
        let e = match push.sender.send(&hook).await {
            Ok(()) => return true,
            Err(e) => e,
        };
        let wait = match &e {
            WebhookError::Failed { retry_after, .. } if tries + 1 < TRIES => stewpot_core::retry_wait(tries, *retry_after),
            _ => None,
        };
        tracing::warn!(task = %task.id(), again = wait.is_some(), "could not deliver an A2A task update: {e}");
        match wait {
            Some(w) => tokio::time::sleep(w).await,
            None => break,
        }
    }
    false
}

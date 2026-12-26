//! Notices: telling the user that an agent waits for them, a scheduled run failed, or a limit was
//! reached (CLD-10, CLD-12).
//!
//! Names, fields and timing follow Claude Code's `Notification` hook where it has the same thing:
//! `permission_prompt` is sent when a request has waited six seconds, and `agent_needs_input` when a
//! question of an MCP server has. `scheduled_run_failed` and
//! `budget_exceeded` are Stewpot's own; neither Claude Code nor Codex has a name for them. A
//! `Notification` hook of the session runs for each notice, whether or not notices are turned on.
//!
//! What leaves the machine is a webhook as described by Standard Webhooks: `type`, `timestamp` and
//! `data`, signed, with the same ID on every try. `data` names the agent and links to the web app.
//! It never holds what an agent did, said or asked.
//!
//! Settings are kept in the `auth` folder, out of reach of every tool and out of plain backups. Only
//! the service sends, so a session in someone's terminal does not call them away from it.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use stewpot_protocol::{
    DeliveryState, ErrorCode, Notice, NoticeDelivery, NoticeListResult, NoticeSetParams, NoticeSetResult, NoticeType, ParentKind, RpcError,
    SessionId, WebhookInfo,
};
use time::OffsetDateTime;

use crate::eventlog::EventMeta;
use crate::ids::{new_id, now, parse_time};
use crate::interfaces::{Webhook, WebhookError, WebhookFormat};
use crate::runtime::Runtime;
use crate::session::{lock, Session, SessionMeta};
use crate::store::{self, FileStore, Store};
use crate::timers::fmt_time;

/// Waits before each new try, from the schedule Standard Webhooks suggests. Its later tries are
/// left out: a notice more than a day old helps nobody.
const RETRIES: [Duration; 6] = [
    Duration::from_secs(5),
    Duration::from_secs(5 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(2 * 3600),
    Duration::from_secs(5 * 3600),
    Duration::from_secs(10 * 3600),
];
/// Longest wait a receiver can ask for.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(24 * 3600);
/// The same schedule or agent does not send the same kind again within this time.
const QUIET: time::Duration = time::Duration::hours(1);
/// How much longer to wait when a leader was asked too: two minutes instead of six seconds.
const LEADER_FACTOR: u32 = 20;
/// Notices kept.
const KEPT: usize = 100;
const SETTINGS: &str = "notices.json";
/// The hook event, by the name Claude Code gives it.
const HOOK: &str = "Notification";

/// Where the user wants notices.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Settings {
    /// Only this owner's agents send notices.
    owner: String,
    /// Show them in the web app.
    #[serde(default)]
    web: bool,
    #[serde(default)]
    webhook: Option<Endpoint>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Endpoint {
    url: String,
    /// `whsec_` and 32 random bytes in base64.
    secret: String,
    #[serde(default)]
    allow_internal: bool,
    /// Set when the receiver answered 410 Gone.
    #[serde(default)]
    disabled: bool,
}

/// One notice and where it is on its way.
#[derive(Clone, Serialize, Deserialize)]
struct Queued {
    owner: String,
    /// What it is about, so that it is sent once.
    key: String,
    notice: Notice,
    /// Link to the web app.
    #[serde(default)]
    url: Option<String>,
    /// Next try, RFC 3339.
    #[serde(default)]
    next_try: Option<String>,
}

/// Notice state kept on the runtime.
#[derive(Default)]
pub struct NoticeState {
    /// Serialises read-modify-write of the queue.
    io: Mutex<()>,
    /// Something may have to be sent.
    pending: AtomicBool,
    /// Where the web app is, for links.
    web_url: Mutex<Option<String>>,
}

fn auth_store(data_dir: &Path) -> FileStore {
    FileStore::new(data_dir.join("auth"))
}

fn settings(rt: &Runtime) -> Settings {
    store::get_json(&auth_store(&rt.cfg.data_dir), SETTINGS).unwrap_or_default()
}

fn save_settings(rt: &Runtime, s: &Settings) -> Result<(), RpcError> {
    let bytes = serde_json::to_vec_pretty(s).map_err(|e| RpcError::internal(e.to_string()))?;
    auth_store(&rt.cfg.data_dir).put(SETTINGS, &bytes).map_err(|e| RpcError::internal(format!("could not save the notice settings: {e}")))
}

fn queue(rt: &Runtime) -> Vec<Queued> {
    store::get_json(&*rt.store, store::NOTICES_RECORD).unwrap_or_default()
}

/// Change the queue. Only the service does this, so a lock in this process is enough.
fn change<T>(rt: &Runtime, f: impl FnOnce(&mut Vec<Queued>) -> T) -> T {
    let _g = lock(&rt.longrun.notices.io);
    let mut q = match store::read_json(&*rt.store, store::NOTICES_RECORD) {
        Ok(q) => q,
        Err(e) => {
            tracing::error!("could not read the notices: {e}");
            return f(&mut vec![]);
        }
    };
    let out = f(&mut q);
    q.truncate(KEPT);
    if let Err(e) = store::put_json(&*rt.store, store::NOTICES_RECORD, &q) {
        tracing::error!("could not save notices: {e}");
    }
    out
}

/// A name as it is put in a notice. A client can name a session anything, and chat services give
/// some characters a meaning.
fn plain(name: &str) -> String {
    name.chars().take(64).map(|c| if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | ':') { c } else { '_' }).collect()
}

fn message(kind: NoticeType, agent: Option<&str>) -> String {
    let who = match agent {
        Some(a) => match a.split_once(':') {
            Some(("schedule", s)) => format!("Scheduled run {s}"),
            Some(("webhook", s)) => format!("Webhook run {s}"),
            _ => a.to_string(),
        },
        None => "A session".into(),
    };
    match kind {
        NoticeType::PermissionPrompt => format!("{who} needs your permission"),
        NoticeType::AgentNeedsInput => format!("{who} needs your input"),
        NoticeType::ScheduledRunFailed => format!("{who} failed"),
        NoticeType::BudgetExceeded => format!("{who} reached a limit and stopped"),
        NoticeType::Test => "This is a test notice from Stewpot".into(),
    }
}

struct Raised<'a> {
    kind: NoticeType,
    owner: &'a str,
    agent: Option<String>,
    session: Option<SessionId>,
    key: String,
}

/// Put a notice in the queue, if the user wants notices. `skip` looks at earlier ones.
fn raise(rt: &Runtime, r: Raised<'_>, skip: impl Fn(&[Queued]) -> bool) {
    if !crate::schedule::is_service(rt) {
        return;
    }
    let set = settings(rt);
    let send = set.webhook.as_ref().is_some_and(|w| !w.disabled);
    if set.owner != r.owner || !(set.web || send) {
        return;
    }
    let agent = r.agent.as_deref().map(plain);
    let url = lock(&rt.longrun.notices.web_url).as_ref().map(|u| match &r.session {
        Some(id) => format!("{u}/#/session/{id}"),
        None => format!("{u}/"),
    });
    change(rt, |q| {
        if q.iter().any(|n| n.key == r.key) || skip(q) {
            return;
        }
        let notice = Notice {
            id: new_id("msg"),
            notification_type: r.kind,
            message: message(r.kind, agent.as_deref()),
            agent,
            session_id: r.session,
            created_at: now(),
            delivery: send.then_some(NoticeDelivery { state: DeliveryState::Pending, tries: 0, error: None }),
        };
        q.insert(0, Queued { owner: r.owner.into(), key: r.key, notice, url, next_try: send.then(now) });
    });
    rt.longrun.notices.pending.store(true, Ordering::SeqCst);
}

/// Run the session's `Notification` hooks. They cannot stop or change a notice.
async fn hooks(rt: &Arc<Runtime>, s: &Arc<Session>, kind: NoticeType, agent: Option<&str>) {
    let input = json!({"message": message(kind, agent), "notification_type": kind.as_str()});
    let moment = crate::hooks::Moment { shared: Some((HOOK, input)), subject: vec![kind.as_str().into()], ..Default::default() };
    crate::hooks::fire(rt, s, &EventMeta::default(), &Default::default(), moment).await;
}

/// The agent a session works for, by the name the user knows.
fn name_of(rt: &Runtime, meta: &SessionMeta) -> Option<String> {
    crate::agents::saved_name(rt, meta).or_else(|| meta.agent.clone())
}

/// An approval request was made. An agent that leads this one (`led`) gets some minutes to decide.
pub(crate) fn approval_asked(rt: &Arc<Runtime>, s: &Arc<Session>, request_id: &str, led: bool) {
    waits_for_user(rt, s, request_id, NoticeType::PermissionPrompt, if led { LEADER_FACTOR } else { 1 });
}

/// The user was asked a question, which nobody else may answer.
pub(crate) fn question_asked(rt: &Arc<Runtime>, s: &Arc<Session>, request_id: &str) {
    waits_for_user(rt, s, request_id, NoticeType::AgentNeedsInput, 1);
}

/// Whether the request a notice is about still waits.
fn is_open(s: &Session, kind: NoticeType, request: &str) -> bool {
    match kind {
        NoticeType::PermissionPrompt => lock(&s.approvals).contains_key(request),
        NoticeType::AgentNeedsInput => lock(&s.questions).contains_key(request),
        _ => false,
    }
}

/// Someone at the screen answers within seconds, so wait first.
fn waits_for_user(rt: &Arc<Runtime>, s: &Arc<Session>, request_id: &str, kind: NoticeType, factor: u32) {
    let (delay, stopping) = (rt.cfg.notice_delay * factor, rt.stopping.clone());
    let (rt, s, request) = (Arc::downgrade(rt), Arc::downgrade(s), request_id.to_string());
    tokio::spawn(async move {
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = stopping.cancelled() => return,
        }
        let (Some(rt), Some(s)) = (rt.upgrade(), s.upgrade()) else { return };
        if !is_open(&s, kind, &request) {
            return;
        }
        let meta = lock(&s.meta).clone();
        let agent = name_of(&rt, &meta);
        let raised = Raised { kind, owner: &meta.owner, agent: agent.clone(), session: Some(s.id.clone()), key: request };
        // One notice of a kind for all that a session asks at once.
        raise(&rt, raised, |q| q.iter().any(|n| n.notice.notification_type == kind && n.notice.session_id.as_ref() == Some(&s.id) && is_open(&s, kind, &n.key)));
        hooks(&rt, &s, kind, agent.as_deref()).await;
    });
}

fn lately(q: &[Queued], kind: NoticeType, agent: Option<&str>, session: Option<&SessionId>) -> bool {
    let since = OffsetDateTime::now_utc() - QUIET;
    let same = |n: &Notice| if agent.is_some() { n.agent.as_deref() == agent } else { n.session_id.as_ref() == session };
    q.iter().map(|n| &n.notice).filter(|n| n.notification_type == kind && same(n)).any(|n| parse_time(&n.created_at).is_some_and(|t| t > since))
}

/// A budget ended a turn. `daily` is the agent's limit for the day, which ends every turn until
/// tomorrow.
pub(crate) fn budget_reached(rt: &Arc<Runtime>, s: &Arc<Session>, turn: &str, daily: bool) {
    let meta = lock(&s.meta).clone();
    // Whoever started a subagent hears about its own budgets.
    if !daily && meta.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent) {
        return;
    }
    let agent = name_of(rt, &meta);
    let key = if daily { format!("daily:{}:{}", agent.as_deref().unwrap_or_default(), &now()[..10]) } else { turn.to_string() };
    let shown = agent.as_deref().map(plain);
    let raised = Raised { kind: NoticeType::BudgetExceeded, owner: &meta.owner, agent: agent.clone(), session: Some(s.id.clone()), key };
    raise(rt, raised, |q| lately(q, NoticeType::BudgetExceeded, shown.as_deref(), Some(&s.id)));
    let s = s.clone();
    let rt = rt.clone();
    tokio::spawn(async move { hooks(&rt, &s, NoticeType::BudgetExceeded, agent.as_deref()).await });
}

/// A run nobody started by hand could not start or did not end well. `agent` is `schedule:` or
/// `webhook:` and a name.
pub(crate) async fn run_failed(rt: &Arc<Runtime>, owner: &str, agent: &str, session: Option<SessionId>) {
    let agent = agent.to_string();
    let live = session.as_ref().and_then(|id| rt.live(id));
    let raised = Raised { kind: NoticeType::ScheduledRunFailed, owner, agent: Some(agent.clone()), session, key: new_id("run") };
    raise(rt, raised, |q| lately(q, NoticeType::ScheduledRunFailed, Some(&agent), None));
    if let Some(s) = live {
        hooks(rt, &s, NoticeType::ScheduledRunFailed, Some(&agent)).await;
    }
}

// ------------------------------------------------------------------ sending

fn webhook(to: &Endpoint, n: &Notice, url: Option<&str>) -> Webhook {
    let mut data = json!({"notification_type": n.notification_type, "message": n.message});
    if let Some(a) = &n.agent {
        data["agent"] = json!(a);
    }
    if let Some(u) = url {
        data["url"] = json!(u);
    }
    let body = json!({"type": n.notification_type.webhook_type(), "timestamp": n.created_at, "data": data});
    let format = WebhookFormat::Standard { id: n.id.clone(), secret: to.secret.clone() };
    Webhook { url: to.url.clone(), allow_internal: to.allow_internal, body: body.to_string(), format }
}

/// Up to a fifth more or less, so that many notices do not come back at the same moment.
fn jitter(d: Duration) -> Duration {
    d.mul_f64(rand::Rng::gen_range(&mut rand::thread_rng(), 0.8..1.2))
}

/// How long to wait after a number of failed tries. `None`: give up.
pub fn retry_wait(tries: u32, retry_after: Option<Duration>) -> Option<Duration> {
    RETRIES.get(tries as usize).map(|d| jitter(*d).max(retry_after.unwrap_or_default().min(MAX_RETRY_AFTER)))
}

/// Send what is due, one after the other.
async fn send_due(weak: &Weak<Runtime>) {
    let Some(rt) = weak.upgrade() else { return };
    rt.longrun.notices.pending.store(false, Ordering::SeqCst);
    let waiting: Vec<Queued> = queue(&rt).into_iter().filter(|n| n.next_try.is_some()).rev().collect();
    if waiting.is_empty() {
        return;
    }
    rt.longrun.notices.pending.store(true, Ordering::SeqCst);
    let stopping = rt.stopping.clone();
    drop(rt);
    for n in waiting {
        let Some(rt) = weak.upgrade() else { return };
        if n.next_try.as_deref().and_then(parse_time).is_some_and(|t| t > OffsetDateTime::now_utc()) {
            continue;
        }
        let tries = n.notice.delivery.as_ref().map_or(0, |d| d.tries);
        let to = settings(&rt).webhook.filter(|w| !w.disabled);
        // Answered while a try failed: nobody is needed any more.
        let answered = tries > 0
            && matches!(n.notice.notification_type, NoticeType::PermissionPrompt | NoticeType::AgentNeedsInput)
            && n.notice.session_id.as_ref().and_then(|id| rt.live(id)).is_some_and(|s| !is_open(&s, n.notice.notification_type, &n.key));
        let (Some(to), Some(sender), false) = (to, rt.cfg.webhooks.clone(), answered) else {
            settle(&rt, &n.notice.id, |q| (q.next_try, q.notice.delivery) = (None, None));
            continue;
        };
        // Not held while waiting for the receiver.
        drop(rt);
        let hook = webhook(&to, &n.notice, n.url.as_deref());
        let sent = tokio::select! {
            r = sender.send(&hook) => r,
            // Sent again after the restart, with the same ID.
            _ = stopping.cancelled() => return,
        };
        let Some(rt) = weak.upgrade() else { return };
        let wait = match &sent {
            Err(WebhookError::Failed { retry_after, .. }) => retry_wait(tries, *retry_after),
            _ => None,
        };
        if matches!(sent, Err(WebhookError::Gone)) {
            let mut set = settings(&rt);
            if let Some(w) = set.webhook.as_mut().filter(|w| w.url == to.url) {
                w.disabled = true;
                let _ = save_settings(&rt, &set);
            }
        }
        if let Err(e) = &sent {
            tracing::warn!(notice = %n.notice.id, "could not deliver a notice: {e}");
        }
        settle(&rt, &n.notice.id, |q| {
            let state = match (&sent, wait) {
                (Ok(()), _) => DeliveryState::Delivered,
                (Err(_), Some(_)) => DeliveryState::Pending,
                (Err(_), None) => DeliveryState::Failed,
            };
            q.notice.delivery = Some(NoticeDelivery { state, tries: tries + 1, error: sent.as_ref().err().map(|e| e.to_string()) });
            q.next_try = wait.map(|d| fmt_time(OffsetDateTime::now_utc() + d));
        });
    }
}

fn settle(rt: &Runtime, id: &str, f: impl FnOnce(&mut Queued)) {
    change(rt, |q| {
        if let Some(n) = q.iter_mut().find(|n| n.notice.id == id) {
            f(n);
        }
    });
}

/// Send notices for as long as the service runs.
pub(crate) async fn run(weak: Weak<Runtime>) {
    if let Some(rt) = weak.upgrade() {
        rt.longrun.notices.pending.store(true, Ordering::SeqCst);
    }
    loop {
        match weak.upgrade() {
            Some(rt) if rt.stopping.is_cancelled() => return,
            Some(rt) if !rt.longrun.notices.pending.load(Ordering::SeqCst) => {}
            Some(rt) => {
                drop(rt);
                send_due(&weak).await;
            }
            None => return,
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

// ------------------------------------------------------------------ methods

fn describe(set: &Settings) -> (bool, Option<WebhookInfo>) {
    let info = |w: &Endpoint| {
        // The rest of an address can be a password.
        let host = w.url.split_once("://").map_or("", |(_, r)| r).split(['/', '?', '#']).next().unwrap_or_default();
        WebhookInfo { host: host.rsplit('@').next().unwrap_or_default().into(), allow_internal: w.allow_internal, disabled: w.disabled }
    };
    (set.web, set.webhook.as_ref().map(info))
}

/// Notices of an owner, newest first, and where they go.
pub(crate) fn list(rt: &Runtime, owner: &str) -> NoticeListResult {
    let set = settings(rt);
    let (web, webhook) = if set.owner == owner { describe(&set) } else { (false, None) };
    NoticeListResult { web, webhook, notices: queue(rt).into_iter().filter(|n| n.owner == owner).map(|n| n.notice).collect() }
}

/// Change where notices go.
pub(crate) async fn set(rt: &Runtime, owner: &str, p: NoticeSetParams) -> Result<NoticeSetResult, RpcError> {
    let mut set = settings(rt);
    if !set.owner.is_empty() && set.owner != owner {
        return Err(RpcError::conflict("another user of this Stewpot has set where notices go"));
    }
    set.owner = owner.into();
    if let Some(w) = p.web {
        set.web = w;
    }
    let mut secret = None;
    if p.webhook_off {
        set.webhook = None;
    } else if let Some(w) = p.webhook {
        let sender = rt.cfg.webhooks.as_ref().ok_or_else(|| RpcError::new(ErrorCode::Unavailable, "this build cannot send webhooks"))?;
        sender.check(&w.url, w.allow_internal).await.map_err(RpcError::invalid_params)?;
        use base64::Engine as _;
        let new = format!("whsec_{}", base64::engine::general_purpose::STANDARD.encode(rand::random::<[u8; 32]>()));
        secret = Some(new.clone());
        set.webhook = Some(Endpoint { url: w.url, secret: new, allow_internal: w.allow_internal, disabled: false });
    }
    save_settings(rt, &set)?;
    let (web, webhook) = describe(&set);
    Ok(NoticeSetResult { web, webhook, secret })
}

/// Send one test notice now, and say how it went.
pub(crate) async fn test(rt: &Runtime, owner: &str) -> Result<(), RpcError> {
    let set = settings(rt);
    let to = set.webhook.filter(|_| set.owner == owner).ok_or_else(|| RpcError::conflict("no webhook address is set"))?;
    let sender = rt.cfg.webhooks.as_ref().ok_or_else(|| RpcError::new(ErrorCode::Unavailable, "this build cannot send webhooks"))?;
    let kind = NoticeType::Test;
    let n = Notice { id: new_id("msg"), notification_type: kind, message: message(kind, None), agent: None, session_id: None, created_at: now(), delivery: None };
    sender.send(&webhook(&to, &n, None)).await.map_err(|e| RpcError::new(ErrorCode::Unavailable, format!("the notice did not arrive: {e}")))
}

impl crate::Engine {
    /// Remember where the web app is, for the links in notices.
    pub fn set_web_url(&self, url: &str) {
        *lock(&self.inner.longrun.notices.web_url) = Some(url.trim_end_matches('/').to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_cannot_carry_markup() {
        assert_eq!(plain("<!channel> *x*\n@all"), "__channel_ _x___all");
        assert_eq!(message(NoticeType::ScheduledRunFailed, Some("schedule:nightly")), "Scheduled run nightly failed");
        assert_eq!(message(NoticeType::PermissionPrompt, None), "A session needs your permission");
    }

    #[test]
    fn an_address_is_shown_without_what_may_be_secret() {
        let w = Endpoint { url: "https://me:pw@hooks.example.com:8443/T0/secret?k=v".into(), secret: "whsec_x".into(), allow_internal: false, disabled: false };
        let set = Settings { webhook: Some(w), ..Default::default() };
        assert_eq!(describe(&set).1.unwrap().host, "hooks.example.com:8443");
    }
}

//! Notifications: telling the user that an agent waits for them, a scheduled run failed, a limit was
//! reached, or work is over (CLD-10, CLD-12).
//!
//! Names, fields and timing follow Claude Code's `Notification` hook where it has the same thing:
//! `permission_prompt` is sent when a request has waited six seconds, and `agent_needs_input` when a
//! question of an MCP server has. `agent_completed` is sent when a session finished or failed what
//! the user asked for, but only to those who chose it: most turns end while someone looks on, are
//! short, or are one of many. See [`turn_ended`] for what is left out. `scheduled_run_failed` and
//! `budget_exceeded` are Stewpot's own; neither Claude Code nor Codex has a name for them. A
//! `Notification` hook of the session runs for each notification, whether or not notifications are turned on.
//!
//! What leaves the machine is a webhook as described by Standard Webhooks: `type`, `timestamp` and
//! `data`, signed, with the same ID on every try. `data` names the agent and links to the web app.
//! It never holds what an agent did, said or asked.
//!
//! Browsers that asked for Web Push get the same, encrypted for them, and without names unless the
//! user of that browser wants them. How it is encrypted and where it goes is the transport's work.
//!
//! Settings are kept in the `auth` folder, out of reach of every tool and out of plain backups. Only
//! the service sends, so a session in someone's terminal does not call them away from it.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;
use stewpot_protocol::{
    DeliveryState, ErrorCode, Event, EventKind, NotificationInfo, NotificationChannel, NotificationDelivery, NotificationListResult, NotificationSetParams, NotificationSetResult, NotificationType, ParentKind,
    Provenance, PushDevice, RpcError, SessionId, TaskKind, TaskState, WebhookInfo,
};
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;

use crate::eventlog::EventMeta;
use crate::ids::{new_id, now, parse_time};
use crate::interfaces::{PushMessage, Webhook, WebhookError, WebhookFormat};
use crate::runtime::Runtime;
use crate::session::{lock, Session, SessionMeta};
use crate::store::{self, FileStore};
use crate::timers::fmt_time;

/// Waits before each new try, from the schedule Standard Webhooks suggests. Its later tries are
/// left out: a notification more than a day old helps nobody.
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
/// How much longer to wait when a lead agent was asked too: two minutes instead of six seconds.
const LEAD_FACTOR: u32 = 20;
/// Finished work is told together with what else finishes within this many times the usual wait: 30
/// seconds.
const TOGETHER: u32 = 5;
/// How long a page counts as looked at after it last said so.
const WATCHED: Duration = Duration::from_secs(45);
/// Tries of a Web Push message after the first. The service of the browser's maker keeps it for a
/// phone that is off, so only that service has to be reached.
const PUSH_RETRIES: u32 = 3;
/// How long the program of a plugin has to pass one on.
const CHANNEL_WAIT: Duration = Duration::from_secs(30);
const NO_CHANNEL: &str = "no plugin that is on has this channel";
/// Notifications kept.
const KEPT: usize = 100;
/// In the `auth` folder. Its old name is read as that of the record with the queue is.
const SETTINGS: &str = store::NOTIFICATIONS_RECORD;

/// Where the user wants notifications.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Settings {
    /// Only this owner's agents send notifications.
    owner: String,
    /// Show them in the web app. Kept in `config.toml`; here only from an earlier version.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    web: bool,
    #[serde(default)]
    webhook: Option<Endpoint>,
    /// Kinds for the two above. `None`: the usual ones. Kept in `config.toml` as well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kinds: Option<Vec<NotificationType>>,
    /// Channels of plugins that get them. Kept in `config.toml`.
    #[serde(skip)]
    channels: Vec<String>,
}

impl Settings {
    fn kinds(&self) -> Vec<NotificationType> {
        self.kinds.clone().unwrap_or_else(NotificationType::usual)
    }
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

/// One notification and where it is on its way.
#[derive(Clone, Serialize, Deserialize)]
struct Queued {
    owner: String,
    /// What it is about, so that it is sent once.
    key: String,
    #[serde(alias = "notice")]
    notification: NotificationInfo,
    /// Link to the web app.
    #[serde(default)]
    url: Option<String>,
    /// Next try, RFC 3339.
    #[serde(default)]
    next_try: Option<String>,
    /// The message without names.
    #[serde(default)]
    bare: String,
    /// Browsers it goes to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    push: Vec<PushTry>,
    /// Channels of plugins it goes to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    channels: Vec<PushTry>,
}

impl Queued {
    fn waits(&self) -> bool {
        self.next_try.is_some() || self.push.iter().chain(&self.channels).any(|p| p.next_try.is_some())
    }
}

/// How far a notification is on its way to one browser or channel.
#[derive(Clone, Serialize, Deserialize)]
struct PushTry {
    /// ID of the browser, or name of the channel.
    device: String,
    #[serde(default)]
    tries: u32,
    #[serde(default)]
    next_try: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// A turn that ended, until it is told or not.
struct Ended {
    session: Weak<Session>,
    id: SessionId,
    failed: bool,
    at: OffsetDateTime,
    since: Instant,
}

/// Notification state kept on the runtime.
#[derive(Default)]
pub struct NotificationState {
    /// Serialises read-modify-write of the queue.
    io: Mutex<()>,
    /// Something may have to be sent.
    pending: AtomicBool,
    /// Where the web app is, for links.
    web_url: Mutex<Option<String>>,
    /// Session on the screen of each client that said so, and when.
    watched: Mutex<HashMap<String, (SessionId, Instant)>>,
    /// Turns that ended lately. A task looks after them for as long as there are any.
    ended: Mutex<Vec<Ended>>,
}

fn auth_store(data_dir: &Path) -> FileStore {
    FileStore::new(data_dir.join("auth"))
}

fn settings(rt: &Runtime) -> Settings {
    let mut s: Settings = store::get_json(&auth_store(&rt.cfg.data_dir), SETTINGS).unwrap_or_default();
    let set = rt.admin().and_then(|a| Ok((crate::config::user_file(&rt.cfg.data_dir, &a)?.notifications, a.cfg.notifications)));
    match set {
        Ok((user, admin)) => {
            s.web = user.web.or(admin.web).unwrap_or(s.web);
            s.kinds = user.kinds.or(admin.kinds).or(s.kinds);
            s.channels = user.channels.or(admin.channels).unwrap_or_default();
        }
        Err(e) => tracing::warn!("notifications go as before, because the settings cannot be read: {e}"),
    }
    s
}

/// What an earlier version kept with the address goes to `config.toml`, once.
pub(crate) fn take_over(data_dir: &Path) {
    if let Err(e) = move_settings(data_dir) {
        tracing::warn!("the settings for notifications stay in the auth folder, because they could not be moved to config.toml: {e}");
    }
}

fn move_settings(data_dir: &Path) -> std::io::Result<()> {
    let auth = auth_store(data_dir);
    let mut old: Settings = store::read_json(&auth, SETTINGS)?;
    if !old.web && old.kinds.is_none() {
        return Ok(());
    }
    let nobody = Default::default();
    let mut n = crate::config::user_file(data_dir, &nobody).map_err(std::io::Error::other)?.notifications;
    // What is there already is newer.
    n.web = n.web.or(old.web.then_some(true));
    n.kinds = n.kinds.take().or(old.kinds.take());
    crate::user_config::save_notifications(data_dir, &nobody, &n)?;
    old.web = false;
    store::put_json(&auth, SETTINGS, &old)
}

fn save_settings(rt: &Runtime, s: &Settings) -> Result<(), RpcError> {
    // Only the owner, the address and its secret are kept here.
    let own = Settings { web: false, kinds: None, channels: vec![], ..s.clone() };
    store::put_json(&auth_store(&rt.cfg.data_dir), SETTINGS, &own).map_err(|e| RpcError::internal(format!("could not save the notification settings: {e}")))
}

fn queue(rt: &Runtime) -> Vec<Queued> {
    store::get_json(&*rt.store, store::NOTIFICATIONS_RECORD).unwrap_or_default()
}

/// Change the queue. Only the service does this, so a lock in this process is enough.
fn change<T>(rt: &Runtime, f: impl FnOnce(&mut Vec<Queued>) -> T) -> T {
    let _g = lock(&rt.longrun.notifications.io);
    let mut q = match store::read_json(&*rt.store, store::NOTIFICATIONS_RECORD) {
        Ok(q) => q,
        Err(e) => {
            tracing::error!("could not read the notifications: {e}");
            return f(&mut vec![]);
        }
    };
    let out = f(&mut q);
    q.truncate(KEPT);
    if let Err(e) = store::put_json(&*rt.store, store::NOTIFICATIONS_RECORD, &q) {
        tracing::error!("could not save notifications: {e}");
    }
    out
}

/// A name as it is put in a notification. A client can name a session anything, and chat services give
/// some characters a meaning.
fn plain(name: &str) -> String {
    name.chars().take(64).map(|c| if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | ':') { c } else { '_' }).collect()
}

fn message(kind: NotificationType, agent: Option<&str>) -> String {
    let who = match agent {
        Some(a) => match a.split_once(':') {
            Some(("schedule", s)) => format!("Scheduled run {s}"),
            Some(("webhook", s)) => format!("Webhook run {s}"),
            Some(("board", s)) => format!("Task {s}"),
            _ => a.to_string(),
        },
        None if kind == NotificationType::ScheduledRunFailed => "A scheduled run".into(),
        None => "A session".into(),
    };
    match kind {
        NotificationType::PermissionPrompt => format!("{who} needs your permission"),
        NotificationType::AgentNeedsInput => format!("{who} needs your input"),
        NotificationType::ScheduledRunFailed => format!("{who} failed"),
        NotificationType::BudgetExceeded => format!("{who} reached a limit and stopped"),
        NotificationType::AgentCompleted => format!("{who} finished"),
        NotificationType::PluginMessage => "A plugin has something to tell you".into(),
        NotificationType::BoardStopped => "A work board needs you".into(),
        NotificationType::Test => "This is a test notification from Stewpot".into(),
    }
}

struct Raised<'a> {
    kind: NotificationType,
    owner: &'a str,
    agent: Option<String>,
    session: Option<SessionId>,
    key: String,
    /// Said instead of the usual sentence, with and without names.
    text: Option<(String, String)>,
}

fn pushes(rt: &Runtime, owner: &str) -> Vec<PushDevice> {
    rt.cfg.push.as_ref().map(|p| p.devices(owner)).unwrap_or_default()
}

/// Put a notification in the queue, if the user wants notifications. `skip` looks at earlier ones.
fn raise(rt: &Runtime, r: Raised<'_>, skip: impl Fn(&[Queued]) -> bool) {
    if !crate::schedule::is_service(rt) {
        return;
    }
    let set = settings(rt);
    let wanted = set.owner == r.owner && set.kinds().contains(&r.kind);
    let send = wanted && set.webhook.as_ref().is_some_and(|w| !w.disabled);
    let push: Vec<PushTry> = pushes(rt, r.owner)
        .into_iter()
        .filter(|d| d.kinds.contains(&r.kind))
        .map(|d| PushTry { device: d.id, tries: 0, next_try: Some(now()), error: None })
        .collect();
    let channels: Vec<PushTry> = set.channels.into_iter().filter(|_| wanted).map(|c| PushTry { device: c, tries: 0, next_try: Some(now()), error: None }).collect();
    if !(send || wanted && set.web) && push.is_empty() && channels.is_empty() {
        return;
    }
    let agent = r.agent.as_deref().map(plain);
    let url = lock(&rt.longrun.notifications.web_url).as_ref().map(|u| match &r.session {
        Some(id) => format!("{u}/#/session/{id}"),
        None => format!("{u}/"),
    });
    change(rt, |q| {
        if q.iter().any(|n| n.key == r.key) || skip(q) {
            return;
        }
        let (text, bare) = r.text.unwrap_or_else(|| (message(r.kind, agent.as_deref()), message(r.kind, None)));
        let notification = NotificationInfo {
            id: new_id("msg"),
            notification_type: r.kind,
            message: text,
            agent,
            session_id: r.session,
            created_at: now(),
            delivery: send.then_some(NotificationDelivery { state: DeliveryState::Pending, tries: 0, error: None }),
        };
        q.insert(0, Queued { owner: r.owner.into(), key: r.key, notification, url, next_try: send.then(now), bare, push, channels });
    });
    rt.longrun.notifications.pending.store(true, Ordering::SeqCst);
}

/// Run the session's `Notification` hooks. They cannot stop or change a notification.
async fn hooks(rt: &Arc<Runtime>, s: &Arc<Session>, kind: NotificationType, agent: Option<&str>) {
    hooks_say(rt, s, kind, message(kind, agent)).await;
}

async fn hooks_say(rt: &Arc<Runtime>, s: &Arc<Session>, kind: NotificationType, text: String) {
    let event = stewpot_protocol::HookEvent::Notification { message: text, notification_type: kind };
    let moment = crate::hooks::Moment { shared: Some(event), subject: vec![kind.as_str().into()], ..Default::default() };
    crate::hooks::fire(rt, s, &EventMeta::default(), &Default::default(), moment).await;
}

/// The agent a session works for, by the name the user knows.
fn name_of(rt: &Runtime, meta: &SessionMeta) -> Option<String> {
    crate::agents::saved_name(rt, meta).or_else(|| meta.agent.clone())
}

/// An approval request was made. An agent that leads this one (`led`) gets some minutes to decide.
pub(crate) fn approval_asked(rt: &Arc<Runtime>, s: &Arc<Session>, request_id: &str, led: bool) {
    waits_for_user(rt, s, request_id, NotificationType::PermissionPrompt, if led { LEAD_FACTOR } else { 1 });
}

/// The user was asked a question. A lead agent that may answer it (`led`) gets some minutes to do so.
pub(crate) fn question_asked(rt: &Arc<Runtime>, s: &Arc<Session>, request_id: &str, led: bool) {
    waits_for_user(rt, s, request_id, NotificationType::AgentNeedsInput, if led { LEAD_FACTOR } else { 1 });
}

/// Whether the request a notification is about still waits.
fn is_open(s: &Session, kind: NotificationType, request: &str) -> bool {
    match kind {
        NotificationType::PermissionPrompt => lock(&s.approvals).contains_key(request),
        NotificationType::AgentNeedsInput => lock(&s.questions).contains_key(request),
        _ => false,
    }
}

/// Someone at the screen answers within seconds, so wait first.
fn waits_for_user(rt: &Arc<Runtime>, s: &Arc<Session>, request_id: &str, kind: NotificationType, factor: u32) {
    let (delay, stopping) = (rt.cfg.notification_delay * factor, rt.stopping.clone());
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
        let raised = Raised { kind, owner: &meta.owner, agent: agent.clone(), session: Some(s.id.clone()), key: request, text: None };
        // One notification of a kind for all that a session asks at once.
        raise(&rt, raised, |q| q.iter().any(|n| n.notification.notification_type == kind && n.notification.session_id.as_ref() == Some(&s.id) && is_open(&s, kind, &n.key)));
        hooks(&rt, &s, kind, agent.as_deref()).await;
    });
}

fn lately(q: &[Queued], kind: NotificationType, agent: Option<&str>, session: Option<&SessionId>) -> bool {
    let since = OffsetDateTime::now_utc() - QUIET;
    let same = |n: &NotificationInfo| if agent.is_some() { n.agent.as_deref() == agent } else { n.session_id.as_ref() == session };
    // That a team stopped does not say that its lead agent did, nor the other way round.
    q.iter().filter(|n| !n.key.starts_with(TEAM)).map(|n| &n.notification).filter(|n| n.notification_type == kind && same(n)).any(|n| parse_time(&n.created_at).is_some_and(|t| t > since))
}

/// How the keys of notifications about a team's budget start.
const TEAM: &str = "team:";

/// A budget ended a turn. `daily` is the agent's limit for the day, which ends every turn until
/// tomorrow.
pub(crate) fn budget_reached(rt: &Arc<Runtime>, s: &Arc<Session>, turn: &str, daily: bool, team: Option<String>) {
    let meta = lock(&s.meta).clone();
    // Whoever started a subagent hears about its own budgets.
    if !daily && meta.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent) {
        return;
    }
    // That of a team is told once, by the name of who leads it, and not for each agent in it.
    let of = if team.is_some() { TEAM } else { "daily:" };
    let text = team.as_deref().map(|t| (format!("The team of {} reached a daily limit", plain(t)), "A team reached a daily limit".to_string()));
    let of_team = text.as_ref().map(|t| t.0.clone());
    let agent = team.or_else(|| name_of(rt, &meta));
    let key = if daily { format!("{of}{}:{}", agent.as_deref().unwrap_or_default(), &now()[..10]) } else { turn.to_string() };
    let shown = agent.as_deref().map(plain);
    let raised = Raised { kind: NotificationType::BudgetExceeded, owner: &meta.owner, agent: agent.clone(), session: Some(s.id.clone()), key, text };
    raise(rt, raised, |q| of_team.is_none() && lately(q, NotificationType::BudgetExceeded, shown.as_deref(), Some(&s.id)));
    let s = s.clone();
    let rt = rt.clone();
    tokio::spawn(async move {
        match of_team {
            Some(text) => hooks_say(&rt, &s, NotificationType::BudgetExceeded, text).await,
            None => hooks(&rt, &s, NotificationType::BudgetExceeded, agent.as_deref()).await,
        }
    });
}

/// The program of a plugin has something to say.
pub(crate) fn plugin_says(rt: &Runtime, owner: &str, plugin: &str, text: &str, session: Option<SessionId>) -> Result<(), String> {
    if !crate::schedule::is_service(rt) {
        return Err("only the Stewpot that runs as a service sends notifications".into());
    }
    let line = plain_line(text);
    if line.is_empty() {
        return Err("the message is empty".into());
    }
    let text = Some((format!("The plugin {plugin} says: {line}"), message(NotificationType::PluginMessage, None)));
    raise(rt, Raised { kind: NotificationType::PluginMessage, owner, agent: None, session, key: new_id("plugin"), text }, |_| false);
    Ok(())
}

/// The queue of a work board stopped, or a task of it needs the user. `text` names no contents.
pub(crate) fn board_says(rt: &Runtime, owner: &str, text: String, session: Option<SessionId>) {
    let text = Some((plain_line(&text), message(NotificationType::BoardStopped, None)));
    raise(rt, Raised { kind: NotificationType::BoardStopped, owner, agent: None, session, key: new_id("board"), text }, |_| false);
}

fn plain_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).take(300).collect()
}

/// A run nobody started by hand could not start or did not end well. `agent` is `schedule:` or
/// `webhook:` and a name.
pub(crate) async fn run_failed(rt: &Arc<Runtime>, owner: &str, agent: &str, session: Option<SessionId>) {
    let agent = agent.to_string();
    let live = session.as_ref().and_then(|id| rt.live(id));
    let raised = Raised { kind: NotificationType::ScheduledRunFailed, owner, agent: Some(agent.clone()), session, key: new_id("run"), text: None };
    raise(rt, raised, |q| lately(q, NotificationType::ScheduledRunFailed, Some(&agent), None));
    if let Some(s) = live {
        hooks(rt, &s, NotificationType::ScheduledRunFailed, Some(&agent)).await;
    }
}

// ------------------------------------------------------------------ finished work

/// A client says which session the user has before them. It has to be said again before
/// [`WATCHED`] is over.
pub(crate) fn watching(rt: &Runtime, client: &str, session: Option<SessionId>) {
    let mut all = lock(&rt.longrun.notifications.watched);
    all.retain(|c, (_, at)| c != client && at.elapsed() < WATCHED);
    if let Some(id) = session {
        all.insert(client.into(), (id, Instant::now()));
    }
}

pub(crate) fn is_watched(rt: &Runtime, id: &SessionId) -> bool {
    lock(&rt.longrun.notifications.watched).values().any(|(s, at)| s == id && at.elapsed() < WATCHED)
}

/// A turn ended. That is news when the work the user asked for is over and they do not know it, so
/// these make no notification:
///
/// - a turn the user stopped, and one a budget ended, which has its own notification;
/// - subagents, and turns that a schedule or a webhook started: a run that failed has its own;
/// - a session that goes on, or whose subagents still work;
/// - work that took less than `notification_worth` since the user asked;
/// - a session the user has on the screen, or a paused agent.
///
/// What finishes within half a minute is one notification, and what the user asked for is told once,
/// however many turns it takes afterwards.
pub(crate) fn turn_ended(rt: &Arc<Runtime>, s: &Arc<Session>, reason: &str) {
    let subagent = lock(&s.meta).parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent);
    if subagent || matches!(reason, "interrupted" | "shutdown" | "budget") {
        return;
    }
    let ended = Ended { session: Arc::downgrade(s), id: s.id.clone(), failed: reason != "end_turn", at: OffsetDateTime::now_utc(), since: Instant::now() };
    let mut all = lock(&rt.longrun.notifications.ended);
    all.retain(|e| e.id != s.id);
    all.push(ended);
    if all.len() > 1 {
        return;
    }
    let (delay, stopping, weak) = (rt.cfg.notification_delay, rt.stopping.clone(), Arc::downgrade(rt));
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                // Not told after a restart: it is in the web app, and nobody is kept waiting.
                _ = stopping.cancelled() => return,
            }
            let Some(rt) = weak.upgrade() else { return };
            let due = {
                let mut all = lock(&rt.longrun.notifications.ended);
                if all.iter().all(|e| e.since.elapsed() < delay * TOGETHER) {
                    vec![]
                } else {
                    let (due, young) = std::mem::take(&mut *all).into_iter().partition(|e| e.since.elapsed() >= delay);
                    *all = young;
                    due
                }
            };
            tell_ended(&rt, due);
            if lock(&rt.longrun.notifications.ended).is_empty() {
                return;
            }
        }
    });
}

/// When the user asked for what a session did last, and the event that says so. `None` when a
/// schedule or a webhook asked.
fn asked(events: &[Event]) -> Option<(String, OffsetDateTime)> {
    let e = events.iter().rev().find(|e| e.provenance == Provenance::User && matches!(e.kind, EventKind::TurnStarted { .. } | EventKind::InputAdded { .. }))?;
    let by_itself = e.client_id.as_deref().is_some_and(|c| c.starts_with("harness:"));
    (!by_itself).then(|| Some((format!("done:{}:{}", e.session_id, e.seq), parse_time(&e.ts)?)))?
}

/// Sort out what is news, and make one notification of it for each owner.
fn tell_ended(rt: &Arc<Runtime>, due: Vec<Ended>) {
    struct News {
        session: Arc<Session>,
        agent: Option<String>,
        failed: bool,
        key: String,
    }
    let mut news: HashMap<String, Vec<News>> = HashMap::new();
    let told = if due.is_empty() { vec![] } else { queue(rt) };
    for e in due {
        let Some(s) = e.session.upgrade() else { continue };
        let helped = lock(&s.tasks).values().any(|t| t.kind == TaskKind::Subagent && t.state == TaskState::Working);
        let goes_on = helped || lock(&s.turn).is_some();
        let meta = lock(&s.meta).clone();
        if goes_on || meta.closed || is_watched(rt, &s.id) || crate::agents::held(rt, &meta) {
            continue;
        }
        let Some((key, at)) = asked(&s.log.read_from(1).unwrap_or_default()) else { continue };
        if e.at - at < rt.cfg.notification_worth || told.iter().any(|n| n.key.split(' ').any(|k| k == key)) {
            continue;
        }
        let agent = name_of(rt, &meta);
        news.entry(meta.owner).or_default().push(News { session: s, agent, failed: e.failed, key });
    }
    for (owner, all) in news {
        let key = all.iter().map(|n| n.key.as_str()).collect::<Vec<_>>().join(" ");
        let raised = if let [one] = &all[..] {
            let shown = one.agent.as_deref().map(plain);
            let text = (ended_text(shown.as_deref(), one.failed), ended_text(None, one.failed));
            Raised { kind: NotificationType::AgentCompleted, owner: &owner, agent: one.agent.clone(), session: Some(one.session.id.clone()), key, text: Some(text) }
        } else {
            let text = together_text(all.len(), all.iter().filter(|n| n.failed).count());
            Raised { kind: NotificationType::AgentCompleted, owner: &owner, agent: None, session: None, key, text: Some((text.clone(), text)) }
        };
        raise(rt, raised, |_| false);
        for n in all {
            let rt = rt.clone();
            tokio::spawn(async move { hooks_say(&rt, &n.session, NotificationType::AgentCompleted, ended_text(n.agent.as_deref(), n.failed)).await });
        }
    }
}

fn ended_text(agent: Option<&str>, failed: bool) -> String {
    let good = message(NotificationType::AgentCompleted, agent);
    match good.strip_suffix(" finished") {
        Some(who) if failed => format!("{who} stopped before it was done"),
        _ => good,
    }
}

fn together_text(all: usize, failed: usize) -> String {
    match failed {
        0 => format!("{all} sessions finished"),
        f if f == all => format!("{all} sessions stopped before they were done"),
        f => format!("{} of {all} sessions finished, {f} stopped before", all - f),
    }
}

// ------------------------------------------------------------------ sending

fn webhook(to: &Endpoint, n: &NotificationInfo, url: Option<&str>) -> Webhook {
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

/// Up to a fifth more or less, so that many notifications do not come back at the same moment.
fn jitter(d: Duration) -> Duration {
    d.mul_f64(rand::Rng::gen_range(&mut rand::thread_rng(), 0.8..1.2))
}

/// How long to wait after a number of failed tries. `None`: give up.
pub fn retry_wait(tries: u32, retry_after: Option<Duration>) -> Option<Duration> {
    RETRIES.get(tries as usize).map(|d| jitter(*d).max(retry_after.unwrap_or_default().min(MAX_RETRY_AFTER)))
}

/// Channels that are being asked. One can take long, and nothing else waits for it.
type Busy = std::collections::HashMap<String, tokio::task::JoinHandle<()>>;

/// Send what is due: webhooks and Web Push side by side, and each channel by itself.
async fn send_due(weak: &Weak<Runtime>, busy: &mut Busy) {
    let Some(rt) = weak.upgrade() else { return };
    rt.longrun.notifications.pending.store(false, Ordering::SeqCst);
    // Before the queue is read: what one of them did last is then in it.
    busy.retain(|_, t| !t.is_finished());
    let waiting: Vec<Queued> = queue(&rt).into_iter().filter(Queued::waits).rev().collect();
    if waiting.is_empty() {
        return;
    }
    rt.longrun.notifications.pending.store(true, Ordering::SeqCst);
    let stopping = rt.stopping.clone();
    drop(rt);
    for name in waiting.iter().flat_map(|n| &n.channels).filter(|c| is_due(c.next_try.as_deref())).map(|c| c.device.clone()).collect::<std::collections::BTreeSet<_>>() {
        busy.entry(name.clone()).or_insert_with(|| tokio::spawn(send_channel(weak.clone(), name, waiting.clone(), stopping.clone())));
    }
    tokio::join!(send_webhooks(weak, &waiting, &stopping), send_pushes(weak, &waiting, &stopping));
}

fn is_due(at: Option<&str>) -> bool {
    at.is_some_and(|t| parse_time(t).is_none_or(|t| t <= OffsetDateTime::now_utc()))
}

/// The request was answered: nobody is needed any more.
fn is_answered(rt: &Runtime, n: &Queued) -> bool {
    let kind = n.notification.notification_type;
    matches!(kind, NotificationType::PermissionPrompt | NotificationType::AgentNeedsInput)
        && n.notification.session_id.as_ref().and_then(|id| rt.live(id)).is_some_and(|s| !is_open(&s, kind, &n.key))
}

/// Send to the browsers: one notification after the other, each to all of them at once.
async fn send_pushes(weak: &Weak<Runtime>, waiting: &[Queued], stopping: &CancellationToken) {
    for n in waiting {
        let due: Vec<PushTry> = n.push.iter().filter(|p| is_due(p.next_try.as_deref())).cloned().collect();
        if due.is_empty() {
            continue;
        }
        let Some(rt) = weak.upgrade() else { return };
        let sender = rt.cfg.push.clone().filter(|_| !is_answered(&rt, n));
        let names: Vec<String> = pushes(&rt, &n.owner).into_iter().filter(|d| d.names).map(|d| d.id).collect();
        drop(rt);
        let tries = due.into_iter().map(|p| {
            let (sender, named) = (sender.clone(), names.contains(&p.device));
            async move {
                let sent = match &sender {
                    Some(s) => s.send(&n.owner, &p.device, &push_message(n, named)).await,
                    None => Ok(()),
                };
                (p, sent)
            }
        });
        let sent = tokio::select! {
            r = futures::future::join_all(tries) => r,
            _ = stopping.cancelled() => return,
        };
        let Some(rt) = weak.upgrade() else { return };
        settle(&rt, &n.notification.id, |q| {
            for (p, sent) in sent {
                if let Err(e) = &sent {
                    tracing::warn!(notification = %n.notification.id, device = %p.device, "could not reach a browser: {e}");
                }
                tried(&mut q.push, p, sent);
            }
        });
    }
}

fn tried(all: &mut [PushTry], p: PushTry, sent: Result<(), WebhookError>) {
    let Some(at) = all.iter_mut().find(|x| x.device == p.device) else { return };
    let wait = match &sent {
        Err(WebhookError::Failed { retry_after, .. }) if p.tries < PUSH_RETRIES => retry_wait(p.tries, *retry_after),
        _ => None,
    };
    *at = PushTry { device: p.device, tries: p.tries + 1, next_try: wait.map(|d| fmt_time(OffsetDateTime::now_utc() + d)), error: sent.err().map(|e| e.to_string()) };
}

/// Give notifications to one channel, one after the other.
async fn send_channel(weak: Weak<Runtime>, channel: String, waiting: Vec<Queued>, stopping: CancellationToken) {
    for n in waiting {
        let Some(p) = n.channels.iter().find(|p| p.device == channel && is_due(p.next_try.as_deref())).cloned() else { continue };
        let Some(rt) = weak.upgrade() else { return };
        // One that was turned off since, and what was answered, is not sent any more.
        let on = !is_answered(&rt, &n) && settings(&rt).channels.contains(&channel);
        let sent = async { if on { to_channel(&rt, &n.owner, &channel, &n.notification, n.url.as_deref()).await } else { Ok(()) } };
        let sent = tokio::select! {
            r = sent => r,
            _ = stopping.cancelled() => return,
        };
        if let Err(e) = &sent {
            tracing::warn!(notification = %n.notification.id, %channel, "a channel did not take a notification: {e}");
        }
        let sent = sent.map_err(|reason| WebhookError::Failed { reason, retry_after: None });
        settle(&rt, &n.notification.id, |q| tried(&mut q.channels, p, sent));
    }
}

/// Give one notification to a channel, `PLUGIN.NAME`.
async fn to_channel(rt: &Arc<Runtime>, owner: &str, channel: &str, n: &NotificationInfo, url: Option<&str>) -> Result<(), String> {
    // Looked up each time: the plugin can be off by now, or another version without it.
    let all = rt.admin().map(|a| crate::plugins::offered_channels(&rt.cfg.data_dir, &a))?;
    let (plugin, name, _) = all.into_iter().find(|(p, c, _)| channel == format!("{p}.{c}")).ok_or(NO_CHANNEL)?;
    let mut input = serde_json::to_value(NotificationInfo { delivery: None, ..n.clone() }).map_err(|e| e.to_string())?;
    if let Some(u) = url {
        input["url"] = u.into();
    }
    crate::programs::ask_for(rt, (owner, None), &plugin, stewpot_protocol::ProgramPart::Channel, &name, input, CHANNEL_WAIT).await.map(|_| ())
}

/// The channels there are, and those that are on and are not there.
fn channels(rt: &Runtime, on: &[String], mine: &[Queued]) -> Vec<NotificationChannel> {
    let there = rt.admin().map(|a| crate::plugins::offered_channels(&rt.cfg.data_dir, &a)).unwrap_or_default();
    let mut all: Vec<_> = there.into_iter().map(|(p, c, about)| NotificationChannel { on: false, name: format!("{p}.{c}"), about, problem: None }).collect();
    for name in on {
        match all.iter_mut().find(|c| c.name == *name) {
            Some(c) => {
                c.on = true;
                c.problem = mine.iter().find_map(|n| n.channels.iter().find(|p| p.device == *name)).and_then(|p| p.error.clone());
            }
            None => all.push(NotificationChannel { name: name.clone(), about: String::new(), on: true, problem: Some(NO_CHANNEL.into()) }),
        }
    }
    all
}

fn push_message(n: &Queued, named: bool) -> PushMessage {
    let page = match &n.notification.session_id {
        Some(id) => format!("#/session/{id}"),
        None if n.notification.notification_type == NotificationType::AgentCompleted => "#/sessions".into(),
        None => "#/notifications".into(),
    };
    let urgent = matches!(n.notification.notification_type, NotificationType::PermissionPrompt | NotificationType::AgentNeedsInput);
    PushMessage { id: n.notification.id.clone(), text: if named { n.notification.message.clone() } else { n.bare.clone() }, page, urgent }
}

/// Send webhooks, one after the other.
async fn send_webhooks(weak: &Weak<Runtime>, waiting: &[Queued], stopping: &CancellationToken) {
    for n in waiting {
        let Some(rt) = weak.upgrade() else { return };
        if !is_due(n.next_try.as_deref()) {
            continue;
        }
        let tries = n.notification.delivery.as_ref().map_or(0, |d| d.tries);
        let to = settings(&rt).webhook.filter(|w| !w.disabled);
        let answered = tries > 0 && is_answered(&rt, n);
        let (Some(to), Some(sender), false) = (to, rt.cfg.webhooks.clone(), answered) else {
            settle(&rt, &n.notification.id, |q| (q.next_try, q.notification.delivery) = (None, None));
            continue;
        };
        // Not held while waiting for the receiver.
        drop(rt);
        let hook = webhook(&to, &n.notification, n.url.as_deref());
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
            tracing::warn!(notification = %n.notification.id, "could not deliver a notification: {e}");
        }
        settle(&rt, &n.notification.id, |q| {
            let state = match (&sent, wait) {
                (Ok(()), _) => DeliveryState::Delivered,
                (Err(_), Some(_)) => DeliveryState::Pending,
                (Err(_), None) => DeliveryState::Failed,
            };
            q.notification.delivery = Some(NotificationDelivery { state, tries: tries + 1, error: sent.as_ref().err().map(|e| e.to_string()) });
            q.next_try = wait.map(|d| fmt_time(OffsetDateTime::now_utc() + d));
        });
    }
}

fn settle(rt: &Runtime, id: &str, f: impl FnOnce(&mut Queued)) {
    change(rt, |q| {
        if let Some(n) = q.iter_mut().find(|n| n.notification.id == id) {
            f(n);
        }
    });
}

/// Send notifications for as long as the service runs.
pub(crate) async fn run(weak: Weak<Runtime>) {
    if let Some(rt) = weak.upgrade() {
        rt.longrun.notifications.pending.store(true, Ordering::SeqCst);
    }
    let mut busy = Busy::new();
    loop {
        match weak.upgrade() {
            Some(rt) if rt.stopping.is_cancelled() => return,
            Some(rt) if !rt.longrun.notifications.pending.load(Ordering::SeqCst) => {}
            Some(rt) => {
                drop(rt);
                send_due(&weak, &mut busy).await;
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

/// Notifications of an owner, newest first, and where they go.
pub(crate) fn list(rt: &Runtime, owner: &str) -> NotificationListResult {
    let set = settings(rt);
    let (web, webhook) = if set.owner == owner { describe(&set) } else { (false, None) };
    let kinds = if set.owner == owner { set.kinds() } else { NotificationType::usual() };
    let mine: Vec<Queued> = queue(rt).into_iter().filter(|n| n.owner == owner).collect();
    let mut push = pushes(rt, owner);
    for d in &mut push {
        d.problem = mine.iter().find_map(|n| n.push.iter().find(|p| p.device == d.id)).and_then(|p| p.error.clone());
    }
    let channels = channels(rt, if set.owner == owner { &set.channels } else { &[] }, &mine);
    NotificationListResult { web, kinds, push, webhook, channels, notifications: mine.into_iter().map(|n| n.notification).collect() }
}

/// Change where notifications go.
pub(crate) async fn set(rt: &Runtime, owner: &str, p: NotificationSetParams) -> Result<NotificationSetResult, RpcError> {
    if p.kinds.as_ref().is_some_and(|k| k.contains(&NotificationType::Test)) {
        return Err(RpcError::invalid_params("a test is always sent; it is not a kind to choose"));
    }
    for id in &p.push_off {
        let removed = rt.cfg.push.as_ref().map_or(Ok(false), |s| s.remove(owner, id)).map_err(RpcError::internal)?;
        if !removed {
            return Err(RpcError::not_found("no browser with that ID gets notifications"));
        }
    }
    let mut set = settings(rt);
    // Each browser with Web Push belongs to its own user, whoever set the rest.
    if p == (NotificationSetParams { push_off: p.push_off.clone(), ..Default::default() }) {
        let (web, webhook) = if set.owner == owner { describe(&set) } else { (false, None) };
        let channels = channels(rt, if set.owner == owner { &set.channels } else { &[] }, &[]);
        return Ok(NotificationSetResult { web, kinds: set.kinds(), webhook, channels, secret: None });
    }
    if !set.owner.is_empty() && set.owner != owner {
        return Err(RpcError::conflict("another user of this Stewpot has set where notifications go"));
    }
    set.owner = owner.into();
    let admin = rt.admin().map_err(RpcError::conflict)?;
    let mut own = crate::config::user_file(&rt.cfg.data_dir, &Default::default()).map_err(RpcError::conflict)?.notifications;
    if let Some(w) = p.web {
        (set.web, own.web) = (w, Some(w));
    }
    if let Some(k) = p.kinds {
        set.kinds = Some(NotificationType::CHOICES.into_iter().filter(|c| k.contains(c)).collect());
        own.kinds.clone_from(&set.kinds);
    }
    if let Some(c) = p.channels {
        let there = channels(rt, &set.channels, &[]);
        if let Some(c) = c.iter().find(|c| !there.iter().any(|t| t.name == **c)) {
            return Err(RpcError::not_found(format!("{NO_CHANNEL}: {}", plain(c))));
        }
        set.channels = there.into_iter().map(|t| t.name).filter(|t| c.contains(t)).collect();
        own.channels = Some(set.channels.clone());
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
    crate::user_config::save_notifications(&rt.cfg.data_dir, &admin, &own).map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => RpcError::forbidden(e.to_string()),
        _ => RpcError::internal(format!("could not save the notification settings: {e}")),
    })?;
    save_settings(rt, &set)?;
    let (web, webhook) = describe(&set);
    Ok(NotificationSetResult { web, kinds: set.kinds(), webhook, channels: channels(rt, &set.channels, &[]), secret })
}

/// Send one test notification now to everywhere outside the web app, and say how it went.
pub(crate) async fn test(rt: &Arc<Runtime>, owner: &str) -> Result<(), RpcError> {
    let set = settings(rt);
    let to = set.webhook.filter(|_| set.owner == owner);
    let on = if set.owner == owner { set.channels } else { vec![] };
    let browsers = pushes(rt, owner);
    if to.is_none() && browsers.is_empty() && on.is_empty() {
        return Err(RpcError::conflict("no webhook address is set, no channel of a plugin is on, and no browser gets notifications while the web app is closed"));
    }
    let kind = NotificationType::Test;
    let n = NotificationInfo { id: new_id("msg"), notification_type: kind, message: message(kind, None), agent: None, session_id: None, created_at: now(), delivery: None };
    let failed = |e: String| RpcError::new(ErrorCode::Unavailable, format!("the notification did not arrive: {e}"));
    if let Some(to) = to {
        let sender = rt.cfg.webhooks.as_ref().ok_or_else(|| RpcError::new(ErrorCode::Unavailable, "this build cannot send webhooks"))?;
        sender.send(&webhook(&to, &n, None)).await.map_err(|e| failed(e.to_string()))?;
    }
    if let Some(sender) = &rt.cfg.push {
        let m = PushMessage { id: n.id.clone(), text: n.message.clone(), page: "#/notifications".into(), urgent: false };
        for d in browsers {
            sender.send(owner, &d.id, &m).await.map_err(|e| failed(format!("{}: {e}", d.label)))?;
        }
    }
    for c in on {
        to_channel(rt, owner, &c, &n, None).await.map_err(|e| failed(format!("{c}: {e}")))?;
    }
    Ok(())
}

impl crate::Engine {
    /// Remember where the web app is, for the links in notifications.
    pub fn set_web_url(&self, url: &str) {
        *lock(&self.inner.longrun.notifications.web_url) = Some(url.trim_end_matches('/').to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store as _;

    /// What was still on its way when Stewpot was updated is sent, to where the user said.
    #[test]
    fn what_an_earlier_version_kept_is_read() {
        let n = NotificationInfo { id: "msg_1".into(), notification_type: NotificationType::Test, message: "m".into(), agent: None, session_id: None, created_at: now(), delivery: None };
        let queued = serde_json::json!([{"owner": "o", "key": "k", "notice": n}]);
        let dir = tempfile::tempdir().unwrap();
        let auth = auth_store(dir.path());
        auth.put("notices.json", &serde_json::to_vec(&queued).unwrap()).unwrap();
        assert_eq!(store::get_json::<Vec<Queued>>(&auth, store::NOTIFICATIONS_RECORD).unwrap()[0].notification.id, "msg_1");
    }

    #[test]
    fn a_name_cannot_carry_markup() {
        assert_eq!(plain("<!channel> *x*\n@all"), "__channel_ _x___all");
        assert_eq!(message(NotificationType::ScheduledRunFailed, Some("schedule:nightly")), "Scheduled run nightly failed");
        assert_eq!(message(NotificationType::PermissionPrompt, None), "A session needs your permission");
        assert_eq!(message(NotificationType::ScheduledRunFailed, None), "A scheduled run failed");
        assert_eq!((ended_text(Some("ann finished"), true), ended_text(None, false)), ("ann finished stopped before it was done".into(), "A session finished".into()));
        assert_eq!((together_text(3, 0), together_text(3, 1), together_text(2, 2)), ("3 sessions finished".into(), "2 of 3 sessions finished, 1 stopped before".into(), "2 sessions stopped before they were done".into()));
    }

    #[test]
    fn an_address_is_shown_without_what_may_be_secret() {
        let w = Endpoint { url: "https://me:pw@hooks.example.com:8443/T0/secret?k=v".into(), secret: "whsec_x".into(), allow_internal: false, disabled: false };
        let set = Settings { webhook: Some(w), ..Default::default() };
        assert_eq!(describe(&set).1.unwrap().host, "hooks.example.com:8443");
    }
}

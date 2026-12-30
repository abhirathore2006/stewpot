//! The program that a plugin brings (PLG-15): started when a part of it is needed, watched, and asked things.
//!
//! It speaks JSON-RPC, a line for a message, over its input and output, as every client of Stewpot does. But it is none:
//! what it asks for goes through [`GATE`], a list of its own, and not through the scopes of tokens. A method that is not
//! there is refused, so one that is added to the protocol is closed to plugins until somebody writes it down here.
//! There is one for each user, whatever session needs it, so nothing of a project decides how it runs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, ExecDecl, ToolKind, ToolSpec, ErrorCode, Notification, ProgramAnswerParams, ProgramAsked, ProgramDropped, ProgramStreamParams, ProgramPart, Request, Response, RpcError, Scope, SessionId};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::confine::{Around, Program};
use crate::engine::ClientCtx;
use crate::provider::{DeltaSink, StreamDelta};
use crate::limits::{kill_group, on_lasting_thread};
use crate::runtime::Runtime;
use crate::sandbox::CommandSpec;
use crate::plugin_manifest::ToolV2;
use crate::session::{lock, Session};
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// Largest message in either direction.
const MAX_MESSAGE: usize = 4 << 20;
/// Most events that wait for it, and how long it may take to read one. A program that does not read is ended.
const MAX_WAITING: usize = 100_000;
const STUCK: Duration = Duration::from_secs(10);
/// Most events from before that it can get with a subscription.
const MAX_BEFORE: u64 = 20_000;
/// Most calls of it that wait for their turn.
const MAX_CALLS: usize = 256;
/// Most of them that are done side by side.
const MAX_BESIDE: usize = 16;
/// Most questions that wait for an answer.
const MAX_ASKED: usize = 64;
/// How often it may end by itself before it stays off, and after which time that is forgotten.
const MAX_ENDED: u32 = 5;
const FORGOTTEN: Duration = Duration::from_secs(600);
/// What is kept of its error output.
const TAIL: usize = 16 << 10;
const UNREAD: &str = "it does not read what it is sent";
/// How often it is looked whether its plugin is still on.
const LOOK: Duration = Duration::from_secs(3);

/// What a program may ask Stewpot for, as its manifest lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Api {
    /// Read the open sessions that have the plugin, and their events.
    #[serde(rename = "sessions.read")]
    SessionsRead,
    /// Write to them.
    #[serde(rename = "sessions.send")]
    SessionsSend,
    /// Start sessions in their folders.
    #[serde(rename = "sessions.start")]
    SessionsStart,
    /// Read the files in their folders.
    #[serde(rename = "files.read")]
    FilesRead,
    /// Read and add what is remembered of their folders.
    #[serde(rename = "memory")]
    Memory,
    /// Send the user a notification.
    #[serde(rename = "notify")]
    Notify,
    /// Suggest tasks for the work boards of their folders.
    #[serde(rename = "tasks.add")]
    TasksAdd,
}

impl Api {
    pub(crate) fn about(self) -> &'static str {
        match self {
            Api::SessionsRead => "reads the conversations of open sessions that have the plugin",
            Api::SessionsSend => "writes to these sessions, which starts work in them",
            Api::SessionsStart => "starts sessions of its own in their folders, which use your model and ask you before they change anything",
            Api::FilesRead => "reads the files in their folders that agents may read",
            Api::Memory => "reads and adds what is remembered of their folders",
            Api::Notify => "sends you notifications, up to 6 in an hour",
            Api::TasksAdd => "suggests tasks for the work boards of their folders, which nothing works on before you want that",
        }
    }
}

/// When a program is started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Start {
    /// When a part of it is used.
    #[default]
    FirstUse,
    /// With the service, or else with the first session that has the plugin.
    Startup,
}

/// Every method that a program can call, and what it needs for it.
const GATE: &[(&str, Option<Api>)] = &[
    ("initialize", None),
    ("program/answer", None),
    ("program/stream", None),
    ("session/list", Some(Api::SessionsRead)),
    ("session/get", Some(Api::SessionsRead)),
    ("events/read", Some(Api::SessionsRead)),
    ("events/subscribe", Some(Api::SessionsRead)),
    ("message/send", Some(Api::SessionsSend)),
    ("session/create", Some(Api::SessionsStart)),
    ("session/close", Some(Api::SessionsStart)),
    ("file/list", Some(Api::FilesRead)),
    ("file/read", Some(Api::FilesRead)),
    ("file/find", Some(Api::FilesRead)),
    ("memory/list", Some(Api::Memory)),
    ("memory/add", Some(Api::Memory)),
    ("program/notify", Some(Api::Notify)),
    ("shared_task/add", Some(Api::TasksAdd)),
];

/// How often it may do what costs the user something, in an hour. The count goes on when it is started again.
const IN_AN_HOUR: [(Api, usize); 5] = [(Api::SessionsSend, 60), (Api::SessionsStart, 20), (Api::Memory, 60), (Api::Notify, 6), (Api::TasksAdd, 60)];
/// Sessions of its own that may be open at once.
const MAX_OWN: usize = 4;
/// Longest message to a session, in bytes.
const MAX_TEXT: usize = 64 << 10;
/// The most that a session of its own may use.
const MOST: stewpot_protocol::Budgets = stewpot_protocol::Budgets { max_tokens: Some(1_000_000), max_cost_usd: Some(5.0), max_wall_secs: Some(3600), max_steps_per_turn: Some(50), max_turns: Some(50), max_age_secs: None, max_idle_secs: None };

/// The program of a plugin as a session has it.
#[derive(Clone, Debug)]
pub struct OfPlugin {
    pub(crate) program: Program,
    pub(crate) api: Vec<Api>,
    pub(crate) start: Start,
    pub(crate) panels: std::collections::BTreeMap<String, crate::panels::PanelV2>,
}

/// What was done, and when.
type Did = Arc<Mutex<Vec<(Api, Instant)>>>;

/// All that run, by user and plugin.
#[derive(Default)]
pub(crate) struct Programs {
    all: Mutex<HashMap<(String, String), Arc<Place>>>,
}

/// Held for what is counted first and done then. Both outlive a run of the program, as what it asked for can.
#[derive(Default)]
struct Turns {
    creates: tokio::sync::Mutex<()>,
    adds: tokio::sync::Mutex<()>,
}

/// Where one runs.
struct Place {
    now: tokio::sync::Mutex<Now>,
    turns: Arc<Turns>,
    /// What it did in the last hour.
    did: Did,
}

#[derive(Default)]
struct Now {
    /// What it was started with.
    key: String,
    run: Option<Arc<Running>>,
    ended: u32,
    /// When the one that was counted last ended.
    counted: Option<Instant>,
    /// Since when it stays off.
    off: Option<std::time::SystemTime>,
}

/// Whoever waits for an answer.
pub(crate) struct Asked {
    pub answer: oneshot::Sender<Result<Value, Failed>>,
    /// Where pieces of it go.
    pub pieces: Option<DeltaSink>,
}

/// Why there is no answer, for people, and whether trying again may help.
pub(crate) struct Failed {
    pub why: String,
    pub retry: bool,
}

impl From<String> for Failed {
    fn from(why: String) -> Self {
        Failed { why, retry: false }
    }
}

/// A question that is open. When whoever asked is gone, it is taken back: a late answer finds nothing.
struct Open<'a> {
    run: &'a Running,
    id: String,
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        if lock(&self.run.asked).remove(&self.id).is_some() {
            let _ = self.run.outbound.send(Notification { jsonrpc: "2.0".into(), method: "program.dropped".into(), params: json!(ProgramDropped { id: std::mem::take(&mut self.id) }) });
        }
    }
}

struct Running {
    plugin: String,
    owner: String,
    client_id: String,
    api: Vec<Api>,
    did: Did,
    log: PathBuf,
    /// Events that wait for it.
    waits: AtomicUsize,
    /// Which flags of the plugin the user has on.
    flags: Mutex<std::collections::BTreeMap<String, bool>>,
    /// Its subscriptions, by session.
    subs: Mutex<HashMap<SessionId, String>>,
    turns: Arc<Turns>,
    to: mpsc::Sender<Vec<u8>>,
    asked: Mutex<HashMap<String, Asked>>,
    outbound: mpsc::UnboundedSender<Notification>,
    stop: CancellationToken,
    /// Nothing of it runs any more.
    gone: CancellationToken,
    since: Instant,
    /// Why it ended, once it has, and whether that was by itself.
    over: OnceLock<(String, bool, Instant)>,
    tail: Mutex<Vec<u8>>,
}

/// Ask the program of `plugin` for one of its parts, for a session. The error is for people.
pub(crate) async fn ask(rt: &Arc<Runtime>, s: &Session, plugin: &str, part: ProgramPart, name: &str, input: Value, wait: Duration) -> Result<Value, String> {
    let owner = lock(&s.meta).owner.clone();
    let of = s.cfg.programs.get(plugin).ok_or_else(|| format!("the plugin {plugin} has no program in this session"))?;
    ask_for(rt, (&*owner, Some((&s.id, of.program.seal.hash()))), plugin, part, name, input, wait).await
}

/// For whom a program is asked.
pub(crate) struct For<'a> {
    owner: &'a str,
    /// The session that it hears of, and the files that session has approved.
    session: Option<(&'a SessionId, &'a str)>,
    /// The flags of the session, if it does not hear which one it is.
    flags: Option<std::collections::BTreeMap<String, bool>>,
}

impl<'a> For<'a> {
    /// A session that the program does not hear of. One without the plugin has none of its flags.
    pub fn flags(owner: &'a str, flags: Option<std::collections::BTreeMap<String, bool>>) -> Self {
        For { owner, session: None, flags: flags.filter(|f| !f.is_empty()) }
    }
}

impl<'a> From<(&'a str, Option<(&'a SessionId, &'a str)>)> for For<'a> {
    fn from((owner, session): (&'a str, Option<(&'a SessionId, &'a str)>)) -> Self {
        For { owner, session, flags: None }
    }
}

/// The same outside of a session, such as for a notification.
pub(crate) async fn ask_for(rt: &Arc<Runtime>, whose: impl Into<For<'_>>, plugin: &str, part: ProgramPart, name: &str, input: Value, wait: Duration) -> Result<Value, String> {
    ask_in_pieces(rt, whose, plugin, (part, name, input), wait, None).await.map_err(|f| f.why)
}

/// The same for an answer that can come piece by piece.
pub(crate) async fn ask_in_pieces(rt: &Arc<Runtime>, whose: impl Into<For<'_>>, plugin: &str, (part, name, input): (ProgramPart, &str, Value), wait: Duration, pieces: Option<DeltaSink>) -> Result<Value, Failed> {
    let For { owner, session, flags } = whose.into();
    let until = tokio::time::Instant::now() + wait;
    let late = || Failed::from(format!("the program of the plugin {plugin} did not answer in {} s", wait.as_secs()));
    let run = tokio::time::timeout_at(until, running(rt, owner, plugin, session.map(|s| s.1))).await.map_err(|_| late())??;
    let id = crate::ids::new_id("ask");
    let (tx, rx) = oneshot::channel();
    {
        let mut asked = lock(&run.asked);
        if asked.len() >= MAX_ASKED {
            return Err(format!("the program of the plugin {plugin} has {MAX_ASKED} questions to answer already").into());
        }
        asked.insert(id.clone(), Asked { answer: tx, pieces });
    }
    let _open = Open { run: &run, id: id.clone() };
    // Outside of a session the settings of the user count.
    let flags = flags.or_else(|| Some(crate::plugins::flags_of(plugin, &rt.live(session?.0)?.flags))).unwrap_or_else(|| lock(&run.flags).clone());
    let asked = ProgramAsked { id, part, name: name.into(), session_id: session.map(|s| s.0.clone()), flags, input };
    let line = line(&Notification { jsonrpc: "2.0".into(), method: "program.asked".into(), params: json!(asked) });
    let answer = async {
        run.to.send(line).await.map_err(|_| run.why())?;
        tokio::select! {
            a = rx => a.unwrap_or_else(|_| Err(run.why().into())),
            _ = run.stop.cancelled() => Err(run.why().into()),
        }
    };
    tokio::time::timeout_at(until, answer).await.unwrap_or_else(|_| Err(late()))
}

/// End all of them, and wait a moment until they are gone: nobody is left to do it later.
pub(crate) async fn close(rt: &Runtime) {
    rt.over.cancel();
    let places: Vec<_> = lock(&rt.programs.all).values().cloned().collect();
    let gone = futures::future::join_all(places.iter().map(|p| async move {
        if let Some(r) = p.now.lock().await.run.clone() {
            r.gone.cancelled().await;
        }
    }));
    let _ = tokio::time::timeout(Duration::from_secs(3), gone).await;
}

/// What asks programs for something that is not of the engine itself, such as telemetry.
#[derive(Clone)]
pub struct Asker(std::sync::Weak<Runtime>);

impl Asker {
    pub(crate) fn new(rt: &Arc<Runtime>) -> Self {
        Asker(Arc::downgrade(rt))
    }

    /// Give telemetry to the plugin `to`, written as `PLUGIN.NAME`. An error has why, and whether to try again.
    /// `real`: the signal, and whether prompts and answers are in it. Without it, it is a trial, before anything is set.
    pub async fn telemetry(&self, owner: &str, to: &str, input: Value, wait: Duration, real: Option<(crate::config::Signal, bool)>) -> Result<(), (String, bool)> {
        let rt = self.0.upgrade().ok_or(("Stewpot is stopping".to_string(), false))?;
        if let Some((signal, content)) = real {
            // The user or the administrator can have taken it back while this process runs.
            let now = rt.admin().and_then(|a| crate::config::user_file(&rt.cfg.data_dir, &a)).map_err(|e| (e, false))?.telemetry;
            let wanted = now.signals.as_ref().map_or(signal != crate::config::Signal::Logs, |s| s.contains(&signal));
            if now.plugin.as_deref() != Some(to) || !wanted || (content && !now.include_content) {
                return Err(("the settings were changed, so it is not sent any more".into(), false));
            }
        }
        let there = rt.admin().map(|a| crate::plugins::offered_telemetry(&rt.cfg.data_dir, &a)).map_err(|e| (e, false))?;
        let (plugin, name, _) = there.into_iter().find(|(p, n, _)| to == format!("{p}.{n}")).ok_or_else(|| (format!("no plugin that is on takes telemetry as {to}"), false))?;
        ask_in_pieces(&rt, (owner, None), &plugin, (ProgramPart::Telemetry, &name, input), wait, None).await.map(|_| ()).map_err(|f| (f.why, f.retry))
    }
}

/// A tool that the program of a plugin does.
#[derive(Clone, Debug)]
pub struct Served {
    pub(crate) plugin: String,
    key: String,
    pub(crate) spec: ToolSpec,
}

/// What is wrong with a tool that is served, besides what the manifest looks at for all of them.
pub(crate) fn check_tool(key: &str, t: &ToolV2) -> Result<(), String> {
    // The rules for a command tool hold, except for its command, which it does not have.
    crate::declarative::validate(key, &ToolV2 { command: vec!["served".into()], ..t.clone() }.as_v1(&|s| Ok(s.into()))?)
}

/// The plugin of a tool that is served, whose name is `plugin.NAME.KEY`.
pub(crate) fn plugin_of(tool: &str) -> &str {
    tool.split('.').nth(1).unwrap_or(tool)
}

impl Served {
    /// `hosts`: where the program can send things. `more`: the user let it do more than the manifest says.
    pub(crate) fn new(plugin: &str, key: &str, t: &ToolV2, hosts: &[String], more: bool) -> Self {
        let effect = match t.effect.unwrap_or(Effect::Mutating) {
            Effect::ReadOnly if more => Effect::Mutating,
            e => e,
        };
        let capabilities = CapabilityDecl {
            fs_read: vec![],
            fs_write: vec![],
            exec: ExecDecl::default(),
            long_running: false,
            secrets: vec![],
            network: hosts.to_vec(),
            effect,
            idempotent: t.idempotent,
            parallel: t.parallel,
            timeout_ms: Some(t.timeout_ms.unwrap_or(crate::declarative::DEFAULT_TIMEOUT_MS)),
            max_output: Some(t.max_output.unwrap_or(crate::declarative::DEFAULT_MAX_OUTPUT)),
        };
        let input_schema = t.input_schema.clone().unwrap_or_else(crate::declarative::default_schema);
        let spec = ToolSpec { name: format!("plugin.{plugin}.{key}"), description: t.description.clone(), input_schema, output_schema: None, capabilities, role: None, kind: ToolKind::Program };
        Served { plugin: plugin.into(), key: key.into(), spec }
    }
}

#[async_trait::async_trait]
impl Tool for Served {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn plan(&self, input: &Value, _: &PlanEnv) -> Result<CallPlan, ToolError> {
        let with: String = input.to_string().chars().take(160).collect();
        Ok(CallPlan { effect: Some(self.spec.capabilities.effect), summary: format!("{}: {with}", self.spec.name), ..Default::default() })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let h = crate::extras::current().ok_or_else(|| ToolError::Failed("only a session can ask the program of a plugin".into()))?;
        let (wait, begun) = (ctx.timeout(), std::time::Instant::now());
        let input = json!({"call_id": ctx.call_id, "input": input});
        let v = tokio::select! {
            v = ask(&h.rt, &h.session, &self.plugin, ProgramPart::Tool, &self.key, input, wait) => v.map_err(|e| {
                let more = if begun.elapsed() >= wait { crate::agent::more_time(&self.spec, &ctx.profile.limits) } else { String::new() };
                ToolError::Failed(format!("{e}{}{more}", if more.is_empty() { "" } else { "." }))
            })?,
            _ = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
        };
        let text = v["text"].as_str().ok_or_else(|| ToolError::Failed(format!("the program of the plugin {} gave no text", self.plugin)))?;
        // One that cannot be read is none of the formats, and is told of as such.
        let ui = v["ui"].as_array().map(|all| all.iter().map(|u| serde_json::from_value(u.clone()).unwrap_or_default()).collect()).unwrap_or_default();
        Ok(ToolResult { output: text.into(), is_error: v["is_error"].as_bool().unwrap_or(false), ui, ..Default::default() })
    }
}

/// Start those that start with a session.
pub(crate) fn opened(rt: &Arc<Runtime>, s: &Arc<Session>) {
    for (plugin, p) in &s.cfg.programs {
        if p.start == Start::Startup {
            let (rt, owner, plugin, hash) = (rt.clone(), lock(&s.meta).owner.clone(), plugin.clone(), p.program.seal.hash().to_string());
            tokio::spawn(async move {
                if let Err(why) = running(&rt, &owner, &plugin, Some(&hash)).await {
                    tracing::warn!("{why}");
                }
            });
        }
    }
}

/// Keep those running that start with Stewpot, for `owner`, whose service this is. One that cannot start is tried
/// again once plugins or settings have changed.
async fn stay(weak: std::sync::Weak<Runtime>, owner: String) {
    let (mut seen, mut all) = (None, vec![]);
    while let Some(rt) = weak.upgrade().filter(|rt| !rt.over.is_cancelled()) {
        let now = Some(settings_at(&rt));
        if seen != now {
            seen = now;
            let rt = rt.clone();
            all = tokio::task::spawn_blocking(move || rt.admin().map(|a| crate::plugins::starting(&rt.cfg.data_dir, &a)).unwrap_or_default()).await.unwrap_or_default();
        }
        let tried = futures::future::join_all(all.iter().map(|plugin| async {
            let place = lock(&rt.programs.all).get(&(owner.clone(), plugin.clone())).cloned();
            // To look costs nothing. To start one reads all files of its plugin.
            let runs = place.is_some_and(|p| p.now.try_lock().map_or(true, |n| n.run.as_ref().is_some_and(|r| !r.stop.is_cancelled())));
            if runs { Ok(()) } else { running(&rt, &owner, plugin, None).await.map(|_| ()) }
        })).await;
        let mut tried = tried.into_iter();
        all.retain(|_| tried.next().is_some_and(|t| t.inspect_err(|why| tracing::warn!("{why}")).is_ok()));
        drop(rt);
        tokio::time::sleep(LOOK).await;
    }
}

/// The program, started if it does not run. `hash`: of the files that the session which needs it has approved.
async fn running(rt: &Arc<Runtime>, owner: &str, plugin: &str, hash: Option<&str>) -> Result<Arc<Running>, String> {
    let place = lock(&rt.programs.all).entry((owner.into(), plugin.into())).or_insert_with(|| Arc::new(Place { now: Default::default(), turns: Default::default(), did: Default::default() })).clone();
    let mut now = place.now.lock().await;
    if rt.over.is_cancelled() {
        return Err("Stewpot is stopping".into());
    }
    let (rt2, owner2, plugin2) = (rt.clone(), owner.to_string(), plugin.to_string());
    // Before they are read, so that a change during the wait below is one.
    let at = settings_at(rt);
    // It reads the settings and all files of the plugin.
    let (of, (command, own, run), flags) = tokio::task::spawn_blocking(move || found(&rt2, &owner2, &plugin2)).await.map_err(|e| e.to_string())??;
    let of = &*of;
    if hash.is_some_and(|h| h != of.program.seal.hash()) {
        return Err(format!("another version of the plugin {plugin} is installed than this session was opened with"));
    }
    // An update, another setting or another permission is another program.
    let key = key(of, &own, &run);
    let changed = |since: std::time::SystemTime| std::fs::metadata(crate::plugins::registry_path(&rt.cfg.data_dir)).and_then(|m| m.modified()).is_ok_and(|m| m > since);
    if now.off.is_some_and(changed) {
        *now = Default::default();
    }
    let old = now.run.clone();
    if now.key != key {
        if let Some(old) = old {
            old.end("it is started again with other settings");
        }
        *now = Now { key, ..Default::default() };
    } else if let Some(old) = old {
        if !old.stop.is_cancelled() {
            *lock(&old.flags) = flags;
            return Ok(old);
        }
        let (why, itself, at) = old.over.get().cloned().unwrap_or(("it ended".into(), true, Instant::now()));
        // Whoever asked may be gone before it is started again, and the next one finds the same end.
        if itself && now.off.is_none() && now.counted != Some(at) {
            now.counted = Some(at);
            now.ended = if at.duration_since(old.since) > FORGOTTEN { 1 } else { now.ended + 1 };
        }
        if now.ended >= MAX_ENDED {
            now.off.get_or_insert_with(std::time::SystemTime::now);
            return Err(format!("the program of the plugin {plugin} ended {MAX_ENDED} times, so it stays off until the plugin is turned off and on: {why}"));
        }
        if itself {
            // One second after the first time, then two, four and eight.
            tokio::time::sleep_until((at + Duration::from_secs(1 << (now.ended - 1).min(3))).into()).await;
        }
    }
    let run = start(rt, (plugin, owner), of, (command, own, run), (now.key.clone(), at, place.did.clone(), place.turns.clone()))?;
    *lock(&run.flags) = flags;
    now.run = Some(run.clone());
    Ok(run)
}

/// What it runs with. If that is another one, so is the program.
fn key(of: &OfPlugin, own: &std::collections::BTreeMap<String, String>, run: &crate::confine::ServerRun) -> String {
    format!("{} {:?} {:?} {own:?} {}", of.program.seal.hash(), of.program.argv(), of.api, run.key())
}

type SettingsAt = [Option<std::time::SystemTime>; 3];

/// When the files last changed that say what a plugin may do.
fn settings_at(rt: &Runtime) -> SettingsAt {
    let at = |f: &Path| std::fs::metadata(f).and_then(|m| m.modified()).ok();
    [at(&crate::plugins::registry_path(&rt.cfg.data_dir)), at(&crate::user_config::path(&rt.cfg.data_dir)), at(rt.cfg.admin.path())]
}

/// Whether the plugin is on for the user, with the files that were approved.
fn in_use(rt: &Runtime, plugin: &str, hash: &str) -> bool {
    rt.cfg.admin.read().ok().and_then(|admin| crate::plugins::in_use(&rt.cfg.data_dir, &admin).ok()).is_some_and(|all| all.iter().any(|r| r.name == plugin && r.hash == hash))
}

type Prepared = (CommandSpec, std::collections::BTreeMap<String, String>, crate::confine::ServerRun);

/// With the flags of the plugin that are on.
type Found = (Arc<OfPlugin>, Prepared, std::collections::BTreeMap<String, bool>);

/// The program as the user's settings and those of the administrator have it, and how it is started. Sessions have
/// their own settings, but there is one program for all of them, so none decides how it runs.
fn found(rt: &Runtime, owner: &str, plugin: &str) -> Result<Found, String> {
    // It is in none of the projects, so nothing in one is its own.
    let data = &rt.cfg.data_dir;
    let env = PlanEnv { workspace: data.join("plugins"), scratch: rt.cfg.scratch_dir.clone(), shared: Default::default(), home: rt.cfg.home.clone(), project: None };
    let mut cfg = crate::config::Loader { data_dir: data, admin: &rt.admin()?, env: &env }.load(&[stewpot_protocol::ConfigSource::User]);
    let (flags, _) = cfg.settle_flags(&cfg.flags.clone());
    let of = cfg.programs.get(plugin).cloned().ok_or_else(|| {
        let why = cfg.skipped.iter().find(|i| i.name == plugin && matches!(i.kind.as_str(), "plugin" | "program")).and_then(|i| i.note.clone());
        format!("the plugin {plugin} is off{}", why.map(|w| format!(": {w}")).unwrap_or_default())
    })?;
    let part = &of.program.part;
    let deny = crate::session::deny_rules(rt, &cfg, &[], &env);
    let around = Around { sandbox: &rt.cfg.sandbox, home: &rt.cfg.home, data_dir: data, owner, workspace: &part.data, deny: &deny, limits: cfg.command_limits() };
    let run = of.program.run(&around, &cfg.sandbox_allow, rt.cfg.credentials.as_ref(), false)?;
    let mut own: std::collections::BTreeMap<String, String> = part.vars().into_iter().collect();
    own.insert("PATH".into(), crate::confine::path_without(None, &crate::dictation::theirs(rt))?);
    let mut env = crate::sandbox::allowlisted_env(&[]);
    env.extend(own.clone());
    let command = CommandSpec { program: part.command.clone(), args: of.program.args.clone(), cwd: part.data.clone(), env, stdin: None, after_kill: None };
    Ok((of, (command, own, run), crate::plugins::flags_of(plugin, &flags)))
}

fn start(rt: &Arc<Runtime>, (plugin, owner): (&str, &str), of: &OfPlugin, (mut command, own, run): Prepared, (key, at, did, turns): (String, SettingsAt, Did, Arc<Turns>)) -> Result<Arc<Running>, String> {
    let failed = |e: String| format!("the program of the plugin {plugin} cannot be started: {e}");
    if let Some(sandbox) = run.sandbox.clone() {
        command = on_lasting_thread(move || sandbox.wrap(command, &own)).map_err(failed)?.map_err(|e| failed(e.to_string()))?;
    }
    let mut cmd = tokio::process::Command::new(&command.program);
    cmd.args(&command.args).env_clear().envs(&command.env).current_dir(&command.cwd);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(unix)]
    crate::sandbox::own_session(cmd.as_std_mut());
    let mut child = on_lasting_thread(move || cmd.spawn()).map_err(failed)?.map_err(|e| failed(e.to_string()))?;
    let (Some(mut stdin), Some(stdout), Some(mut stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else { return Err(failed("it has no input or output".into())) };
    let (to, mut lines) = mpsc::channel::<Vec<u8>>(64);
    let (outbound, mut events) = mpsc::unbounded_channel::<Notification>();
    let r = Arc::new(Running {
        plugin: plugin.into(),
        owner: owner.into(),
        client_id: crate::ids::new_id("plugin"),
        api: of.api.clone(),
        did,
        log: log_file(&rt.cfg.data_dir, plugin),
        waits: Default::default(),
        flags: Default::default(),
        subs: Default::default(),
        turns,
        to,
        asked: Default::default(),
        outbound,
        stop: CancellationToken::new(),
        gone: CancellationToken::new(),
        since: Instant::now(),
        over: OnceLock::new(),
        tail: Default::default(),
    });
    tokio::spawn({
        let r = r.clone();
        async move {
            let all = async {
                loop {
                    let l = tokio::select! {
                        Some(l) = lines.recv() => l,
                        Some(e) = events.recv() => {
                            if events.len() > MAX_WAITING {
                                return r.fail(UNREAD);
                            }
                            line(&e)
                        }
                        else => return,
                    };
                    r.waits.store(events.len(), Ordering::Relaxed);
                    let (from, write) = (Instant::now(), async { stdin.write_all(&l).await?; stdin.flush().await });
                    tokio::pin!(write);
                    loop {
                        tokio::select! {
                            done = &mut write => match done {
                                Ok(()) => break,
                                Err(_) => return,
                            },
                            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                        }
                        // More can come while it does not read.
                        r.waits.store(events.len(), Ordering::Relaxed);
                        if from.elapsed() > STUCK || events.len() > MAX_WAITING {
                            return r.fail(UNREAD);
                        }
                    }
                }
            };
            tokio::select! {
                _ = all => {}
                _ = r.stop.cancelled() => {}
            }
        }
    });
    let words = tokio::spawn({
        let r = r.clone();
        async move {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = stderr.read(&mut buf).await {
                write_log(&r.log, &buf[..n]);
                let mut t = lock(&r.tail);
                t.extend_from_slice(&buf[..n]);
                let more = t.len().saturating_sub(TAIL);
                t.drain(..more);
            }
        }
    });
    r.say(&format!("started, process {}", child.id().unwrap_or(0)));
    let read = tokio::spawn(r.clone().read(rt.clone(), BufReader::new(stdout)));
    tokio::spawn(r.clone().keep(rt.clone(), child, (read, words), run, (of.program.seal.hash().to_string(), key, at)));
    Ok(r)
}

/// Where the error output of a plugin's program goes. No agent reads that folder, and no plugin.
fn log_file(data_dir: &Path, plugin: &str) -> PathBuf {
    data_dir.join("plugin-logs").join(format!("{plugin}.log"))
}

/// Largest log. The one before it is kept too.
const MAX_LOG: u64 = 1 << 20;

/// A program that says a lot fills no disk, and one whose log cannot be written goes on.
fn write_log(file: &Path, bytes: &[u8]) {
    let done = || -> std::io::Result<()> {
        std::fs::create_dir_all(file.parent().unwrap_or(file))?;
        if std::fs::metadata(file).is_ok_and(|m| m.len() > MAX_LOG) {
            std::fs::rename(file, file.with_extension("log.old"))?;
        }
        std::io::Write::write_all(&mut std::fs::OpenOptions::new().create(true).append(true).open(file)?, bytes)
    };
    if let Err(e) = done() {
        tracing::debug!("the log of a plugin cannot be written: {e}");
    }
}

/// The logs of a plugin go with it.
pub(crate) fn forget_log(data_dir: &Path, plugin: &str) {
    let file = log_file(data_dir, plugin);
    let _ = (std::fs::remove_file(file.with_extension("log.old")), std::fs::remove_file(file));
}

fn line(m: &impl Serialize) -> Vec<u8> {
    let mut l = serde_json::to_vec(m).unwrap_or_default();
    l.push(b'\n');
    l
}

/// The next line, without what ends it. `None` at the end, and an error for one that is too long.
async fn next_line(from: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Vec<u8>>, &'static str> {
    let mut l = vec![];
    match from.take(MAX_MESSAGE as u64 + 1).read_until(b'\n', &mut l).await {
        Ok(0) | Err(_) => Ok(None),
        Ok(n) if n > MAX_MESSAGE => Err("it sent a message that is too long"),
        Ok(_) => Ok(Some(l)),
    }
}

impl Running {
    /// End it, for something that is not its fault or that starting it again does not help.
    fn end(&self, why: &str) {
        let _ = self.over.set((why.into(), false, Instant::now()));
        self.stop.cancel();
    }

    /// End it for something that is its fault, which counts as if it had ended by itself.
    fn fail(&self, why: &str) {
        let _ = self.over.set((why.into(), true, Instant::now()));
        self.stop.cancel();
    }

    /// A line of Stewpot's own in its log.
    fn say(&self, what: &str) {
        write_log(&self.log, format!("[{}] Stewpot: {what}\n", crate::ids::now()).as_bytes());
    }

    fn why(&self) -> String {
        let why = self.over.get().map_or("it ended", |o| o.0.as_str());
        format!("the program of the plugin {} does not run: {why}", self.plugin)
    }

    async fn read(self: Arc<Self>, rt: Arc<Runtime>, mut from: BufReader<tokio::process::ChildStdout>) -> Option<&'static str> {
        // What it asks for is done one after the other beside this, because that can need an answer of its own. What can
        // also need another call of it, such as closing a session with a hook of its, goes on beside the others.
        let (calls, mut asked) = mpsc::channel::<Request>(MAX_CALLS);
        let beside = Arc::new(tokio::sync::Semaphore::new(MAX_BESIDE));
        tokio::spawn({
            let (this, rt) = (self.clone(), rt.clone());
            async move {
                while let Some(req) = asked.recv().await {
                    if this.stop.is_cancelled() {
                        return;
                    }
                    if matches!(&*req.method, "session/create" | "session/close" | "memory/list" | "memory/add") {
                        // Not waited for: those that have a turn can need what comes after this.
                        let Ok(turn) = beside.clone().try_acquire_owned() else {
                            this.answer(req.id, Err(RpcError::new(ErrorCode::Conflict, format!("{MAX_BESIDE} calls of this kind are under way already")))).await;
                            continue;
                        };
                        let (this, rt) = (this.clone(), rt.clone());
                        tokio::spawn(async move {
                            let done = this.called(&rt, &req.method, req.params).await;
                            this.answer(req.id, done).await;
                            drop(turn);
                        });
                        continue;
                    }
                    let done = this.called(&rt, &req.method, req.params).await;
                    this.answer(req.id, done).await;
                }
            }
        });
        loop {
            // Something that it started can still hold its output when it is gone.
            let l = tokio::select! {
                l = next_line(&mut from) => l,
                _ = self.stop.cancelled() => return None,
            };
            let l = match l {
                Ok(Some(l)) => l,
                Ok(None) => return None,
                Err(why) => return Some(why),
            };
            if l.trim_ascii().is_empty() {
                continue;
            }
            let Ok(req) = serde_json::from_slice::<Request>(&l) else {
                return Some("it wrote something that is no message of the protocol; what is for people goes to its error output");
            };
            if matches!(&*req.method, "program/answer" | "program/stream") {
                let done = self.called(&rt, &req.method, req.params).await;
                self.answer(req.id, done).await;
            } else if let Err(e) = calls.try_send(req) {
                let (mpsc::error::TrySendError::Full(req) | mpsc::error::TrySendError::Closed(req)) = e;
                self.answer(req.id, Err(RpcError::new(ErrorCode::Conflict, format!("{MAX_CALLS} calls wait already")))).await;
            }
        }
    }

    async fn answer(&self, id: Option<stewpot_protocol::RequestId>, done: Result<Value, RpcError>) {
        // Nobody waits for the answer to a notification.
        if id.is_some() {
            let answer = match done {
                Ok(v) => Response::ok(id, v),
                Err(e) => Response::err(id, e),
            };
            tokio::select! {
                _ = self.to.send(line(&answer)) => {}
                _ = self.stop.cancelled() => {}
            }
        }
    }

    /// Something it asks for.
    async fn called(&self, rt: &Arc<Runtime>, method: &str, params: Value) -> Result<Value, RpcError> {
        let Some((_, needs)) = GATE.iter().find(|(m, _)| *m == method) else {
            return Err(RpcError::forbidden(format!("the program of a plugin cannot call {method}")));
        };
        if let Some(api) = needs.filter(|a| !self.api.contains(a)) {
            return Err(RpcError::forbidden(format!("{method} needs api = [{}] in the manifest", json!(api))));
        }
        match method {
            "initialize" => {
                let methods: Vec<_> = GATE.iter().filter(|(_, a)| a.is_none_or(|a| self.api.contains(&a))).map(|(m, _)| m).collect();
                let server = json!({"name": "stewpot", "version": env!("CARGO_PKG_VERSION")});
                Ok(json!({"protocol_version": stewpot_protocol::PROTOCOL_VERSION, "server": server, "scopes": [], "flags": [], "methods": methods, "client_id": self.client_id, "plugin": self.plugin}))
            }
            "program/answer" => {
                let a: ProgramAnswerParams = serde_json::from_value(params).map_err(|e| RpcError::invalid_params(e.to_string()))?;
                let waits = lock(&self.asked).remove(&a.id).ok_or_else(|| RpcError::not_found("nobody waits for an answer with this ID"))?;
                let _ = waits.answer.send(match a.error {
                    Some(e) => Err(Failed { why: format!("the plugin {} says: {}", self.plugin, e.chars().take(500).collect::<String>()), retry: a.retry }),
                    None => Ok(a.output),
                });
                Ok(json!({}))
            }
            "program/stream" => {
                let p: ProgramStreamParams = serde_json::from_value(params).map_err(|e| RpcError::invalid_params(e.to_string()))?;
                let asked = lock(&self.asked);
                let to = asked.get(&p.id).and_then(|a| a.pieces.as_ref()).ok_or_else(|| RpcError::not_found("nobody waits for pieces of an answer with this ID"))?;
                pass_on(p, to);
                Ok(json!({}))
            }
            _ => {
                if let Some((api, most)) = needs.and_then(|a| IN_AN_HOUR.into_iter().find(|(l, _)| *l == a)).filter(|_| !matches!(method, "memory/list" | "session/close")) {
                    let mut did = lock(&self.did);
                    did.retain(|(_, at)| at.elapsed() < Duration::from_secs(3600));
                    if did.iter().filter(|(a, _)| *a == api).count() >= most {
                        return Err(RpcError::new(ErrorCode::Conflict, format!("{method}: {most} in an hour are the most for a plugin")));
                    }
                    did.push((api, Instant::now()));
                }
                self.for_sessions(rt, method, params).await
            }
        }
    }

    /// What it may do with the open sessions that have the plugin, and with their folders. Others are not there for it.
    async fn for_sessions(&self, rt: &Arc<Runtime>, method: &str, params: Value) -> Result<Value, RpcError> {
        fn read<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, RpcError> {
            serde_json::from_value(v).map_err(|e| RpcError::invalid_params(e.to_string()))
        }
        let _one = match method {
            "session/create" => Some(self.turns.creates.lock().await),
            "memory/add" => Some(self.turns.adds.lock().await),
            _ => None,
        };
        // It can have been turned off while this waited.
        if self.stop.is_cancelled() {
            return Err(RpcError::conflict("the program was ended"));
        }
        let has = |s: &&Arc<Session>| lock(&s.meta).owner == self.owner && s.cfg.programs.contains_key(&self.plugin);
        let open: Vec<Arc<Session>> = lock(&rt.sessions).values().filter(has).cloned().collect();
        let among = |id: &SessionId| open.iter().find(|s| s.id == *id).ok_or_else(|| RpcError::not_found("no such session"));
        // As they were opened. A copy of a project is not another folder.
        let folder = |given: &str| {
            let at = crate::paths::normalize(Path::new(given));
            let there = open.iter().any(|s| Path::new(&lock(&s.meta).workspace) == at);
            if there { Ok(at.display().to_string()) } else { Err(RpcError::not_found("no open session with this plugin works in that folder")) }
        };
        let client = |scopes: Vec<Scope>, sessions: Option<Vec<SessionId>>| ClientCtx {
            client_id: self.client_id.clone(),
            owner: self.owner.clone(),
            scopes,
            sessions,
            agent: None,
            capabilities: Default::default(),
            outbound: self.outbound.clone(),
        };
        match method {
            "message/send" => {
                let p: stewpot_protocol::MessageSendParams = read(params)?;
                let to = lock(&among(&p.to)?.meta).clone();
                if p.from.is_some() || p.text.trim().is_empty() || p.text.len() > MAX_TEXT {
                    return Err(RpcError::invalid_params(format!("a plugin's message has a text of up to {MAX_TEXT} bytes, and no from")));
                }
                // Nobody is asked there, and the words are not the user's.
                if to.mode == stewpot_protocol::Mode::Dangerous {
                    return Err(RpcError::conflict("this session is in dangerous mode, where a plugin cannot start work"));
                }
                let id = p.message_id.unwrap_or_else(|| crate::ids::new_id("msg"));
                crate::messaging::post(rt, &self.owner, &to, &id, &format!("plugin:{}", self.plugin), &p.text, 0, true).await.map_err(RpcError::conflict)?;
                Ok(json!(stewpot_protocol::MessageSendResult { message_id: id }))
            }
            "session/create" => {
                let given = params.as_object().ok_or_else(|| RpcError::invalid_params("no parameters"))?;
                // Said instead of left out: whoever wrote the plugin would look for it.
                if let Some(k) = given.keys().find(|k| !["workspace", "name", "mode", "system_prompt", "budgets", "own_copy"].contains(&k.as_str())) {
                    return Err(RpcError::forbidden(format!("a plugin cannot choose {k} of a session")));
                }
                let p: stewpot_protocol::SessionCreateParams = read(params)?;
                let workspace = folder(&p.workspace)?;
                if p.mode.is_some_and(|m| m.strictness() < stewpot_protocol::Mode::Manual.strictness()) {
                    return Err(RpcError::forbidden("a session of a plugin is in the mode manual or plan"));
                }
                // Also those that opened without the plugin, because it was turned off meanwhile.
                let own = |s: &&Arc<Session>| { let m = lock(&s.meta); m.owner == self.owner && m.by_plugin.as_ref() == Some(&self.plugin) };
                let there = lock(&rt.sessions).values().filter(own).count();
                if there >= MAX_OWN {
                    return Err(RpcError::conflict(format!("{MAX_OWN} sessions of the plugin are open; close one first")));
                }
                let mut budgets = p.budgets;
                budgets.tighten(&MOST);
                let name = p.name.map_or(self.plugin.clone(), |n| format!("{}: {}", self.plugin, n.chars().filter(|c| !c.is_control()).take(80).collect::<String>()));
                // Names are taken once, and the plugin does not know those of others.
                let taken: Vec<String> = rt.all_meta().into_iter().filter(|m| m.owner == self.owner).filter_map(|m| m.name).collect();
                let name = std::iter::once(name.clone()).chain((2..).map(|n| format!("{name} {n}"))).find(|n| !taken.contains(n));
                // Of the user's settings only what restricts: what the user allows is not for the plugin.
                let sources = vec![stewpot_protocol::ConfigSource::UserLimits, stewpot_protocol::ConfigSource::Plugin { name: self.plugin.clone() }];
                // The user's choice of a model holds here too. Another agent in its place would not be held as this one is.
                let admin = rt.admin().map_err(RpcError::conflict)?;
                let user = crate::config::user_file(&rt.cfg.data_dir, &admin).map_err(RpcError::conflict)?;
                // The session has budgets already, so those of the settings would not count any more.
                if let Some(b) = &user.budgets {
                    budgets.tighten(b);
                }
                let model = user.model.or(admin.cfg.model);
                let model = model.filter(|m| crate::external_agents::name_in(m).is_none());
                let made = stewpot_protocol::SessionCreateParams {
                    workspace,
                    name,
                    model,
                    mode: Some(p.mode.unwrap_or(stewpot_protocol::Mode::Manual)),
                    system_prompt: p.system_prompt,
                    own_copy: p.own_copy,
                    budgets,
                    config_sources: sources,
                    untrusted_input: true,
                    ..read(json!({"workspace": ""}))?
                };
                let info = crate::dispatch::session_create(rt, &client(vec![Scope::SendTurns], None), made, None).await?;
                if let Some(s) = rt.live(&info.session_id) {
                    lock(&s.meta).by_plugin = Some(self.plugin.clone());
                    s.save_meta();
                }
                Ok(json!(info))
            }
            "events/subscribe" => {
                let p: stewpot_protocol::EventsSubscribeParams = read(params)?;
                let s = among(&p.session_id)?;
                if s.log.last_seq().saturating_sub(p.from_seq) > MAX_BEFORE {
                    return Err(RpcError::invalid_params(format!("a plugin gets at most {MAX_BEFORE} events from before with a subscription; read them with events/read")));
                }
                // Those it has come first.
                while self.waits.load(Ordering::Relaxed) as u64 > MAX_BEFORE && !self.stop.is_cancelled() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                // One for each session, so there are no more of them than sessions.
                if let Some(sub) = lock(&self.subs).remove(&p.session_id) {
                    rt.drop_sub(&self.client_id, &sub);
                }
                let id = p.session_id.clone();
                let done = crate::dispatch::dispatch(rt, &client(vec![Scope::ReadEvents], Some(vec![id.clone()])), method, json!(p)).await?;
                lock(&self.subs).insert(id, done["subscription"].as_str().unwrap_or_default().into());
                Ok(done)
            }
            "session/close" => {
                let p: stewpot_protocol::SessionRef = read(params)?;
                if lock(&among(&p.session_id)?.meta).by_plugin.as_ref() != Some(&self.plugin) {
                    return Err(RpcError::forbidden("a plugin closes only sessions that it started"));
                }
                crate::dispatch::dispatch(rt, &client(vec![Scope::SendTurns], Some(vec![p.session_id.clone()])), method, json!(p)).await
            }
            "memory/list" => {
                let mut p: stewpot_protocol::MemoryListParams = read(params)?;
                (p.workspace, p.agent) = (folder(&p.workspace)?, None);
                let mut all = crate::dispatch::memory_list(rt, &self.owner, p).await?;
                // What is remembered of the user is not of the project.
                all.entries.retain(|e| e.scope == "project");
                Ok(json!(all))
            }
            "memory/add" => {
                let p: stewpot_protocol::MemoryAddParams = read(params)?;
                if p.agent.is_some() || p.scope.as_ref().is_some_and(|s| s != "project") {
                    return Err(RpcError::forbidden("a plugin adds only to the memory of a project"));
                }
                let origin = format!("plugin {}; {}", self.plugin, crate::untrusted::IN_MEMORY);
                let p = stewpot_protocol::MemoryAddParams { workspace: folder(&p.workspace)?, ..p };
                Ok(json!(crate::dispatch::memory_add(rt, &self.owner, p, &origin).await?))
            }
            "shared_task/add" => {
                let given = params.as_object().ok_or_else(|| RpcError::invalid_params("no parameters"))?;
                if let Some(k) = given.keys().find(|k| !["workspace", "title", "details", "files", "after", "idempotency_key"].contains(&k.as_str())) {
                    return Err(RpcError::forbidden(format!("a plugin cannot choose {k} of a task")));
                }
                let key = given.get("idempotency_key").and_then(Value::as_str).unwrap_or_default().chars().take(200).collect::<String>();
                let p: stewpot_protocol::SharedTaskAddParams = read(params)?;
                let p = stewpot_protocol::SharedTaskAddParams { workspace: folder(&p.workspace)?, ..p };
                Ok(json!(crate::shared_tasks::suggest(rt, &self.owner, &format!("plugin:{}", self.plugin), &key, p)?))
            }
            "program/notify" => {
                let p: stewpot_protocol::ProgramNotifyParams = read(params)?;
                if let Some(id) = &p.session_id {
                    among(id)?;
                }
                crate::notifications::plugin_says(rt, &self.owner, &self.plugin, &p.message, p.session_id).map_err(RpcError::conflict)?;
                Ok(json!({}))
            }
            _ => {
                let mut scopes = vec![stewpot_protocol::method_info(method).and_then(|m| m.scope).unwrap_or(Scope::ReadEvents)];
                // What is in a file needs both, and the user said yes to `files.read`.
                scopes.extend(method.starts_with("file/").then_some(Scope::ReadEvents));
                let ids = open.iter().map(|s| s.id.clone()).collect();
                crate::dispatch::dispatch(rt, &client(scopes, Some(ids)), method, params).await
            }
        }
    }

    async fn keep(self: Arc<Self>, rt: Arc<Runtime>, mut child: tokio::process::Child, (read, words): (tokio::task::JoinHandle<Option<&'static str>>, tokio::task::JoinHandle<()>), run: crate::confine::ServerRun, (hash, key, at): (String, String, SettingsAt)) {
        let _note = crate::left_over::note(child.id());
        let pid = child.id().unwrap_or(0);
        let told = Arc::new(OnceLock::new());
        let off = async {
            let mut seen = at;
            loop {
                tokio::time::sleep(LOOK).await;
                let now = settings_at(&rt);
                let (rt, this, hash, key, changed) = (rt.clone(), self.clone(), hash.clone(), key.clone(), seen != now);
                seen = now;
                // What was taken back from it counts for one that runs too.
                let same = move || in_use(&rt, &this.plugin, &hash) && (!changed || found(&rt, &this.owner, &this.plugin).is_ok_and(|(of, (_, own, run), _)| self::key(&of, &own, &run) == key));
                if !tokio::task::spawn_blocking(same).await.unwrap_or(false) {
                    return;
                }
            }
        };
        // Its output does not end with it while something that it started still holds that.
        let died = async {
            #[cfg(unix)]
            while !crate::limits::ended(pid) {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            #[cfg(not(unix))]
            std::future::pending::<()>().await;
            // Time to read the last of it.
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        let mut said = None;
        tokio::select! {
            _ = self.stop.cancelled() => {}
            _ = died => {}
            _ = rt.over.cancelled() => self.end("Stewpot is stopping"),
            _ = off => self.end("its plugin was turned off or changed, or what it may do"),
            _ = crate::limits::watch_server(pid, &run.limits, told.clone()) => {}
            r = read => said = r.ok().flatten().map(String::from),
        }
        // How it ended by itself is known a moment later.
        #[cfg(unix)]
        for _ in 0..10 {
            if self.stop.is_cancelled() || said.is_some() || told.get().is_some() || crate::limits::ended(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // First all that can be found through it, as nothing leads to them once it is gone.
        #[cfg(unix)]
        let _ = tokio::task::spawn_blocking(move || crate::limits::end_all(pid)).await;
        kill_group(pid);
        let _ = child.start_kill();
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await.ok().and_then(Result::ok);
        let why = said.or_else(|| told.get().map(|o: &crate::limits::Over| o.to_string())).unwrap_or_else(|| match status {
            Some(st) => format!("it ended by itself ({st})"),
            None => "it ended by itself".into(),
        });
        // What it said last may still be on its way. Something that it started can hold that open for long.
        let _ = tokio::time::timeout(Duration::from_secs(1), words).await;
        let tail = String::from_utf8_lossy(&lock(&self.tail)).lines().last().map(|l| l.chars().take(300).collect::<String>()).filter(|l| !l.trim().is_empty());
        let _ = self.over.set((tail.map_or(why.clone(), |t| format!("{why}. It said last: {t}")), true, Instant::now()));
        self.stop.cancel();
        self.say(self.over.get().map_or("ended", |o| &o.0));
        lock(&self.asked).clear();
        rt.drop_client(&self.client_id);
        self.gone.cancel();
    }
}

impl crate::Engine {
    /// What asks the programs of plugins.
    pub fn programs(&self) -> Asker {
        Asker::new(&self.inner)
    }

    /// Start the programs of plugins that start with Stewpot, and keep them running. For the service of `owner`.
    pub fn start_programs(&self, owner: &str) {
        tokio::spawn(stay(Arc::downgrade(&self.inner), owner.to_string()));
    }

    /// Start the program of a plugin now, if it has one, and say why it cannot be.
    pub async fn plugin_program_starts(&self, owner: &str, plugin: &str) -> Option<Result<(), String>> {
        let cfg = self.config();
        cfg.admin.read().ok().filter(|admin| crate::plugins::has_program(&cfg.data_dir, admin, plugin))?;
        Some(running(&self.inner, owner, plugin, None).await.map(|_| ()))
    }

    /// The end of the log of a plugin's program, or `None` if it never ran.
    pub fn plugin_log(&self, plugin: &str) -> std::io::Result<Option<String>> {
        let file = log_file(&self.config().data_dir, plugin);
        let mut all = vec![];
        for f in [file.with_extension("log.old"), file] {
            match std::fs::read(f) {
                Ok(b) => all.extend(b),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok((!all.is_empty()).then(|| String::from_utf8_lossy(&all).into_owned()))
    }

    /// The plugins that take telemetry, as `PLUGIN.NAME`, with what they say of it.
    pub fn telemetry_plugins(&self) -> Result<Vec<(String, String)>, String> {
        let all = crate::plugins::offered_telemetry(&self.config().data_dir, &self.inner.admin()?);
        Ok(all.into_iter().map(|(p, n, about)| (format!("{p}.{n}"), about)).collect())
    }
}

/// For a client that is no program of a plugin.
/// Give a piece of an answer to whoever waits for it.
pub(crate) fn pass_on(p: ProgramStreamParams, to: &DeltaSink) {
    for d in p.thinking.map(StreamDelta::Thinking).into_iter().chain(p.text.map(StreamDelta::Text)) {
        let _ = to.send(d);
    }
}

pub(crate) fn not_for_clients() -> RpcError {
    RpcError::new(ErrorCode::Forbidden, "only the program of a plugin sends notifications this way")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whoever adds one here has to say so in this list too. Nothing that answers, allows or administers is in it.
    #[test]
    fn what_a_program_may_call_is_on_a_short_list() {
        for (m, api) in GATE {
            let info = stewpot_protocol::method_info(m).unwrap_or_else(|| panic!("no method {m}"));
            let scope = match api {
                Some(Api::SessionsRead) => Scope::ReadEvents,
                Some(Api::SessionsSend | Api::SessionsStart | Api::FilesRead) => Scope::SendTurns,
                _ => continue,
            };
            assert_eq!(info.scope, Some(scope), "{m}");
        }
        let rest: Vec<_> = GATE.iter().filter(|(_, a)| matches!(a, None | Some(Api::Memory | Api::Notify))).map(|(m, _)| *m).collect();
        assert_eq!(rest, ["initialize", "program/answer", "program/stream", "memory/list", "memory/add", "program/notify"]);
    }

    #[test]
    fn a_log_is_kept_twice_at_most() {
        let t = tempfile::tempdir().unwrap();
        let file = log_file(t.path(), "acme");
        for c in *b"abc" {
            write_log(&file, &vec![c; MAX_LOG as usize + 1]);
        }
        let first = |f: &Path| std::fs::read(f).unwrap()[0];
        assert_eq!((first(&file), first(&file.with_extension("log.old"))), (b'c', b'b'));
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 2);
        forget_log(t.path(), "acme");
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_message_is_a_line_with_a_limit() {
        let mut from = BufReader::new(&b"{}\n\nlast"[..]);
        assert_eq!(next_line(&mut from).await, Ok(Some(b"{}\n".to_vec())));
        assert_eq!(next_line(&mut from).await, Ok(Some(b"\n".to_vec())));
        assert_eq!(next_line(&mut from).await, Ok(Some(b"last".to_vec())));
        assert_eq!(next_line(&mut from).await, Ok(None));
        let long = vec![b'x'; MAX_MESSAGE + 1];
        assert!(next_line(&mut BufReader::new(&long[..])).await.is_err());
    }
}

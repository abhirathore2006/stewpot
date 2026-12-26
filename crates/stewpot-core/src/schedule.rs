//! Schedules (SCH-1 to SCH-9) and the service-side scheduler.
//!
//! Schedules are kept per owner in the store as `schedules.json`, so they survive
//! restarts (SCH-2). One process at a time runs the scheduler: the engine started
//! with [`EngineConfig::service`](crate::EngineConfig::service) takes the store's
//! `scheduler` lock. Other processes may still create schedules while a service
//! holds that lock; the service re-reads them on every tick.
//! Creating a schedule with no service anywhere fails (SCH-8).
//!
//! `when` takes `once:<RFC 3339>`, `every:<duration>` (`90`, `90s`, `15m`, `2h`,
//! `1d`) or `cron:<5-field expression>`. Time zones are `UTC` or a fixed offset such
//! as `+05:30`; IANA names other than UTC are refused rather than guessed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use stewpot_protocol::{
    ErrorCode, EventKind, Mode, ParentKind, RpcError, ScheduleInfo, ScheduleRun, ScheduleSpec, Scope, SessionId, SessionInfo,
};
use time::{OffsetDateTime, UtcOffset};

use crate::engine::ClientCtx;
use crate::eventlog::EventMeta;
use crate::ids::{now, parse_time};
use crate::runtime::Runtime;
use crate::session::lock;
use crate::store;
use crate::timers::fmt_time;

/// How often the scheduler checks for due schedules.
const TICK: Duration = Duration::from_secs(1);
/// A fire time older than this when noticed counts as missed (SCH-3).
const GRACE: time::Duration = time::Duration::seconds(60);
/// Most missed runs `run_all` replays at once.
const MAX_CATCH_UP: usize = 10;
/// Runs kept in history (SCH-9).
const HISTORY: usize = 20;

// ------------------------------------------------------------------ parsing

/// A parsed `when`.
#[derive(Clone, Debug, PartialEq)]
pub enum When {
    /// One shot.
    Once(OffsetDateTime),
    /// Fixed interval from the anchor.
    Every(time::Duration),
    /// Cron expression.
    Cron(Cron),
}

/// A 5-field cron expression: minute, hour, day of month, month, day of week.
#[derive(Clone, Debug, PartialEq)]
pub struct Cron {
    minute: u64,
    hour: u64,
    dom: u64,
    month: u64,
    dow: u64,
    dom_any: bool,
    dow_any: bool,
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

fn field(spec: &str, lo: u32, hi: u32, names: &[&str]) -> Result<u64, String> {
    let value = |s: &str| -> Result<u32, String> {
        if let Some(i) = names.iter().position(|n| n.eq_ignore_ascii_case(s)) {
            return Ok(i as u32 + lo);
        }
        s.parse::<u32>().map_err(|_| format!("bad value {s:?}"))
    };
    let mut mask = 0u64;
    for part in spec.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().map_err(|_| format!("bad step {s:?}"))?),
            None => (part, 1),
        };
        if step == 0 {
            return Err("step must be positive".into());
        }
        let (a, b) = if range == "*" {
            (lo, hi)
        } else if let Some((a, b)) = range.split_once('-') {
            (value(a)?, value(b)?)
        } else {
            let a = value(range)?;
            (a, if part.contains('/') { hi } else { a })
        };
        if a < lo || b > hi || a > b {
            return Err(format!("{part:?} is outside {lo}-{hi}"));
        }
        let mut v = a;
        while v <= b {
            mask |= 1 << v;
            v += step;
        }
    }
    Ok(mask)
}

impl Cron {
    /// Parse a standard 5-field expression or an `@hourly`-style alias.
    pub fn parse(expr: &str) -> Result<Cron, String> {
        let expr = match expr.trim() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            other => other,
        };
        let f: Vec<&str> = expr.split_whitespace().collect();
        if f.len() != 5 {
            return Err("a cron expression has 5 fields: minute hour day-of-month month day-of-week".into());
        }
        let mut dow = field(f[4], 0, 7, &DAYS)?;
        if dow & (1 << 7) != 0 {
            dow |= 1; // 7 is Sunday too.
        }
        Ok(Cron {
            minute: field(f[0], 0, 59, &[])?,
            hour: field(f[1], 0, 23, &[])?,
            dom: field(f[2], 1, 31, &[])?,
            month: field(f[3], 1, 12, &MONTHS)?,
            dow,
            dom_any: f[2] == "*",
            dow_any: f[4] == "*",
        })
    }

    fn day_matches(&self, d: time::Date) -> bool {
        if self.month & (1 << d.month() as u8) == 0 {
            return false;
        }
        let dom = self.dom & (1 << d.day()) != 0;
        let dow = self.dow & (1 << d.weekday().number_days_from_sunday()) != 0;
        // Standard cron: when both day fields are restricted, either may match.
        if self.dom_any || self.dow_any {
            dom && dow
        } else {
            dom || dow
        }
    }

    /// The first matching minute strictly after `t`, in the offset `tz`.
    pub fn next_after(&self, t: OffsetDateTime, tz: UtcOffset) -> Option<OffsetDateTime> {
        let local = t.to_offset(tz);
        let start = local.replace_second(0).ok()?.replace_nanosecond(0).ok()? + time::Duration::minutes(1);
        let mut date = start.date();
        let (mut h0, mut m0) = (start.hour(), start.minute());
        for _ in 0..(366 * 8) {
            if self.day_matches(date) {
                for h in h0..24 {
                    if self.hour & (1 << h) == 0 {
                        continue;
                    }
                    let from = if h == h0 { m0 } else { 0 };
                    for m in from..60 {
                        if self.minute & (1 << m) != 0 {
                            return Some(date.with_hms(h, m, 0).ok()?.assume_offset(tz));
                        }
                    }
                }
            }
            date = date.next_day()?;
            (h0, m0) = (0, 0);
        }
        None
    }
}

/// Parse `90`, `90s`, `15m`, `2h` or `7d`.
pub fn parse_duration(s: &str) -> Result<time::Duration, String> {
    let s = s.trim();
    let (num, unit) = match s.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, "s"),
    };
    let n: i64 = num.parse().map_err(|_| format!("bad interval {s:?}"))?;
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        "d" => n * 86_400,
        _ => return Err(format!("bad interval unit in {s:?}; use s, m, h or d")),
    };
    if secs < 1 {
        return Err("the interval must be at least one second".into());
    }
    Ok(time::Duration::seconds(secs))
}

/// Parse a schedule's `when`.
pub fn parse_when(s: &str) -> Result<When, String> {
    if let Some(t) = s.strip_prefix("once:") {
        parse_time(t).map(When::Once).ok_or_else(|| "once: needs an RFC 3339 time".into())
    } else if let Some(d) = s.strip_prefix("every:") {
        parse_duration(d).map(When::Every)
    } else if let Some(c) = s.strip_prefix("cron:") {
        Cron::parse(c).map(When::Cron)
    } else {
        Err("when must start with once:, every: or cron:".into())
    }
}

/// Parse a time zone: `UTC` or a fixed offset such as `+05:30`.
pub fn parse_tz(s: &str) -> Result<UtcOffset, String> {
    let t = s.trim();
    if matches!(t, "" | "UTC" | "Etc/UTC" | "Z" | "GMT" | "Etc/GMT") {
        return Ok(UtcOffset::UTC);
    }
    let off = t.strip_prefix("UTC").unwrap_or(t);
    let (sign, rest) = match off.chars().next() {
        Some('+') => (1, &off[1..]),
        Some('-') => (-1, &off[1..]),
        _ => return Err(format!("time zone {t:?} is not supported; use UTC or a fixed offset such as +05:30")),
    };
    let (h, m) = rest.split_once(':').unwrap_or((rest, "0"));
    let (h, m): (i8, i8) = (h.parse().map_err(|_| format!("bad offset {t:?}"))?, m.parse().map_err(|_| format!("bad offset {t:?}"))?);
    UtcOffset::from_hms(sign * h, sign * m, 0).map_err(|_| format!("bad offset {t:?}"))
}

impl When {
    /// The first fire time strictly after `t`.
    pub fn next_after(&self, t: OffsetDateTime, tz: UtcOffset, anchor: OffsetDateTime) -> Option<OffsetDateTime> {
        match self {
            When::Once(at) => (*at > t).then_some(*at),
            When::Every(d) => {
                if t < anchor {
                    return Some(anchor + *d);
                }
                let k = ((t - anchor).whole_seconds() / d.whole_seconds()) + 1;
                Some(anchor + *d * k as i32)
            }
            When::Cron(c) => c.next_after(t, tz),
        }
    }
}

/// How many of the due fire times to run, given the missed-run policy (SCH-3).
/// Returns (runs, skipped).
pub fn plan_runs(due: &[OffsetDateTime], now: OffsetDateTime, missed: &str) -> (usize, usize) {
    let late = due.iter().filter(|t| now - **t > GRACE).count();
    let on_time = due.len() - late;
    let catch_up = match missed {
        "skip" => 0,
        "run_all" => late.min(MAX_CATCH_UP),
        // run_once: one run covers every missed time, and an on-time run covers them too.
        _ => usize::from(late > 0 && on_time == 0),
    };
    let runs = on_time + catch_up;
    (runs, due.len() - runs)
}

// ------------------------------------------------------------------ storage

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Stored {
    owner: String,
    info: ScheduleInfo,
    /// Interval anchor, RFC 3339.
    anchor: String,
    /// Scopes of the client that created it: runs never get more (SCH-7).
    scopes: Vec<Scope>,
}

#[derive(Default, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default)]
    schedules: Vec<Stored>,
}

/// Scheduler state kept on the runtime.
#[derive(Default)]
pub struct SchedulerState {
    /// Serialises read-modify-write of the schedules file.
    io: Mutex<()>,
    /// The scheduler lock, held while this process runs the scheduler.
    lock: Mutex<Option<Box<dyn store::StoreLock>>>,
    /// Session of each schedule's latest run, for the overlap policy.
    running: Mutex<HashMap<(String, String), SessionId>>,
}

const KEY: &str = "schedules.json";
pub(crate) const LOCK: &str = "scheduler";

fn load(rt: &Runtime) -> StoreFile {
    store::get_json(&*rt.store, KEY).unwrap_or_default()
}

fn save(rt: &Runtime, f: &StoreFile) -> Result<(), RpcError> {
    store::put_json(&*rt.store, KEY, f).map_err(|e| RpcError::internal(format!("could not save schedules: {e}")))
}

/// True when some process runs the scheduler for this store (SCH-8).
fn service_running(rt: &Runtime) -> bool {
    lock(&rt.longrun.scheduler.lock).is_some() || matches!(rt.store.try_lock(LOCK), Ok(None))
}

fn record_run(rt: &Runtime, owner: &str, name: &str, run: ScheduleRun) {
    let _g = lock(&rt.longrun.scheduler.io);
    let mut f = load(rt);
    if let Some(s) = f.schedules.iter_mut().find(|s| s.owner == owner && s.info.spec.name == name) {
        s.info.history.insert(0, run);
        s.info.history.truncate(HISTORY);
        let _ = save(rt, &f);
    }
}

fn set_outcome(rt: &Runtime, owner: &str, name: &str, session: &SessionId, outcome: &str) {
    let _g = lock(&rt.longrun.scheduler.io);
    let mut f = load(rt);
    if let Some(s) = f.schedules.iter_mut().find(|s| s.owner == owner && s.info.spec.name == name) {
        if let Some(r) = s.info.history.iter_mut().find(|r| r.session_id == *session) {
            r.outcome = outcome.into();
            let _ = save(rt, &f);
        }
    }
}

// ------------------------------------------------------------------ methods

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Create or update a schedule (SCH-5, SCH-7, SCH-8).
pub(crate) fn put(rt: &Arc<Runtime>, c: &ClientCtx, spec: ScheduleSpec, create: bool) -> Result<ScheduleInfo, RpcError> {
    let (flags, _) = stewpot_protocol::flags::resolve(&[], &[]);
    if !stewpot_protocol::flags::is_on(&flags, "schedules") {
        return Err(RpcError::new(ErrorCode::Unavailable, "schedules are turned off"));
    }
    if !service_running(rt) {
        return Err(crate::extras::no_service());
    }
    if !valid_name(&spec.name) {
        return Err(RpcError::invalid_params("name must be 1-64 letters, digits, '-', '_' or '.'"));
    }
    if spec.prompt.trim().is_empty() {
        return Err(RpcError::invalid_params("prompt is empty; it must be a complete instruction (SCH-4)"));
    }
    let when = parse_when(&spec.when).map_err(RpcError::invalid_params)?;
    let tz = parse_tz(&spec.time_zone).map_err(RpcError::invalid_params)?;
    if !matches!(spec.missed.as_str(), "skip" | "run_once" | "run_all") {
        return Err(RpcError::invalid_params("missed must be skip, run_once or run_all"));
    }
    if !matches!(spec.overlap.as_str(), "skip" | "queue" | "replace") {
        return Err(RpcError::invalid_params("overlap must be skip, queue or replace"));
    }
    let ws = std::path::Path::new(&spec.workspace);
    if !ws.is_absolute() || !ws.is_dir() {
        return Err(RpcError::invalid_params("workspace must be an existing absolute directory"));
    }
    // A run is never looser than its creator could make a session (SCH-7, POL-16).
    if spec.mode.strictness() < Mode::Manual.strictness() && !c.has(Scope::ChangeMode) {
        return Err(RpcError::forbidden("auto and dangerous schedules need the change_mode scope"));
    }
    if matches!(spec.mode, Mode::Auto | Mode::Dangerous) && !rt.cfg.sandbox.is_enforcing() {
        return Err(RpcError::new(ErrorCode::Conflict, "unattended auto or dangerous runs need an active sandbox (AON-6)"));
    }
    let now_t = OffsetDateTime::now_utc();
    let next = when.next_after(now_t, tz, now_t);
    if next.is_none() {
        return Err(RpcError::invalid_params("this schedule would never fire"));
    }

    let _g = lock(&rt.longrun.scheduler.io);
    let mut f = load(rt);
    let existing = f.schedules.iter().position(|s| s.owner == c.owner && s.info.spec.name == spec.name);
    let history = match (existing, create) {
        (Some(_), true) => return Err(RpcError::conflict(format!("a schedule named {} already exists", spec.name))),
        (None, false) => return Err(RpcError::not_found("no such schedule")),
        (Some(i), false) => f.schedules.remove(i).info.history,
        (None, true) => vec![],
    };
    let info = ScheduleInfo { spec, next_fire: next.map(fmt_time), history, created_by: format!("{} (client {})", c.owner, c.client_id) };
    f.schedules.push(Stored { owner: c.owner.clone(), info: info.clone(), anchor: fmt_time(now_t), scopes: c.scopes.clone() });
    save(rt, &f)?;
    Ok(info)
}

/// Schedules of an owner.
pub(crate) fn list(rt: &Runtime, owner: &str) -> Vec<ScheduleInfo> {
    let _g = lock(&rt.longrun.scheduler.io);
    load(rt).schedules.into_iter().filter(|s| s.owner == owner).map(|s| s.info).collect()
}

/// Delete a schedule.
pub(crate) fn delete(rt: &Runtime, owner: &str, name: &str) -> Result<(), RpcError> {
    let _g = lock(&rt.longrun.scheduler.io);
    let mut f = load(rt);
    let before = f.schedules.len();
    f.schedules.retain(|s| !(s.owner == owner && s.info.spec.name == name));
    if f.schedules.len() == before {
        return Err(RpcError::not_found("no such schedule"));
    }
    save(rt, &f)
}

/// Run a schedule now (SCH-5).
pub(crate) async fn run_now(rt: &Arc<Runtime>, owner: &str, name: &str) -> Result<SessionInfo, RpcError> {
    let stored = {
        let _g = lock(&rt.longrun.scheduler.io);
        load(rt).schedules.into_iter().find(|s| s.owner == owner && s.info.spec.name == name)
    }
    .ok_or_else(|| RpcError::not_found("no such schedule"))?;
    fire_and_record(rt, &stored).await
}

// ------------------------------------------------------------------ firing

async fn wait_idle(s: &crate::session::Session, max: Duration) -> bool {
    let start = std::time::Instant::now();
    while lock(&s.turn).is_some() {
        if start.elapsed() > max {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    true
}

/// Start one run: a fresh session, or the named one resumed (SCH-4), applying the
/// overlap policy when the previous run is still going (SCH-3).
async fn fire(rt: &Arc<Runtime>, st: &Stored) -> Result<SessionInfo, RpcError> {
    let spec = &st.info.spec;
    let key = (st.owner.clone(), spec.name.clone());
    let client = crate::extras::system_client(&st.owner, &format!("schedule:{}", spec.name), st.scopes.clone());
    let previous = lock(&rt.longrun.scheduler.running).get(&key).cloned().and_then(|id| rt.live(&id));
    if let Some(prev) = previous.filter(|p| lock(&p.turn).is_some()) {
        match spec.overlap.as_str() {
            "queue" => {
                if !wait_idle(&prev, Duration::from_secs(6 * 3600)).await {
                    return Err(RpcError::conflict("the previous run is still going"));
                }
            }
            "replace" => {
                if let Some(t) = lock(&prev.turn).as_ref() {
                    t.cancel.cancel();
                }
                wait_idle(&prev, Duration::from_secs(30)).await;
            }
            _ => return Err(RpcError::conflict("skipped: the previous run is still going")),
        }
    }
    let info: SessionInfo = match &spec.resume {
        Some(name) => {
            let exists = rt.all_meta().iter().any(|m| m.owner == st.owner && m.name.as_deref() == Some(name.as_str()));
            let v = if exists {
                crate::extras::call(rt, &client, "session/resume", json!({"name": name})).await?
            } else {
                create_session(rt, &client, spec, Some(name.clone())).await?
            };
            serde_json::from_value(v).map_err(|e| RpcError::internal(e.to_string()))?
        }
        None => serde_json::from_value(create_session(rt, &client, spec, None).await?).map_err(|e| RpcError::internal(e.to_string()))?,
    };
    if let Some(s) = rt.live(&info.session_id) {
        wait_idle(&s, Duration::from_secs(6 * 3600)).await;
    }
    crate::extras::call(rt, &client, "turn/send", json!({"session_id": info.session_id, "text": spec.prompt})).await?;
    lock(&rt.longrun.scheduler.running).insert(key, info.session_id.clone());
    Ok(info)
}

async fn create_session(rt: &Arc<Runtime>, client: &ClientCtx, spec: &ScheduleSpec, name: Option<String>) -> Result<serde_json::Value, RpcError> {
    let mut p = json!({
        "workspace": spec.workspace,
        "mode": spec.mode,
        "agent": format!("schedule:{}", spec.name),
    });
    if let Some(m) = &spec.model {
        p["model"] = json!(m);
    }
    if let Some(n) = name {
        p["name"] = json!(n);
    }
    crate::extras::call(rt, client, "session/create", p).await
}

/// Fire and record the run in history; a failed run is logged for the owner (SCH-9).
async fn fire_and_record(rt: &Arc<Runtime>, st: &Stored) -> Result<SessionInfo, RpcError> {
    let name = st.info.spec.name.clone();
    match fire(rt, st).await {
        Ok(info) => {
            record_run(rt, &st.owner, &name, ScheduleRun { at: now(), session_id: info.session_id.clone(), outcome: "ok".into() });
            watch_outcome(rt, st.owner.clone(), name, info.session_id.clone());
            Ok(info)
        }
        Err(e) => {
            let outcome = if e.message.starts_with("skipped") { "skipped" } else { "failed" };
            if outcome == "failed" {
                tracing::warn!(schedule = %name, owner = %st.owner, "scheduled run failed: {}", e.message);
            }
            record_run(rt, &st.owner, &name, ScheduleRun { at: now(), session_id: SessionId(String::new()), outcome: outcome.into() });
            Err(e)
        }
    }
}

/// Mark the run failed if its turn does not end well.
fn watch_outcome(rt: &Arc<Runtime>, owner: String, name: String, session: SessionId) {
    let weak = Arc::downgrade(rt);
    tokio::spawn(async move {
        // Let the turn register before watching it.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let Some(s) = weak.upgrade().and_then(|rt| rt.live(&session)) else { return };
        wait_idle(&s, Duration::from_secs(24 * 3600)).await;
        let reason = s.log.read_from(1).unwrap_or_default().into_iter().rev().find_map(|e| match e.kind {
            EventKind::TurnFinished { reason, .. } => Some(reason),
            _ => None,
        });
        drop(s);
        if reason.as_deref().is_some_and(|r| r != "end_turn") {
            if let Some(rt) = weak.upgrade() {
                tracing::warn!(schedule = %name, owner = %owner, "scheduled run ended with {}", reason.unwrap_or_default());
                set_outcome(&rt, &owner, &name, &session, "failed");
            }
        }
    });
}

/// One scheduler pass: work out what is due, advance next fire times, then fire.
async fn tick(rt: &Arc<Runtime>) {
    crate::messaging::hand_out(rt).await;
    let now_t = OffsetDateTime::now_utc();
    let mut due: Vec<(Stored, usize)> = vec![];
    {
        let _g = lock(&rt.longrun.scheduler.io);
        let mut f = load(rt);
        let mut changed = false;
        for s in f.schedules.iter_mut() {
            let Some(next) = s.info.next_fire.as_deref().and_then(parse_time) else { continue };
            if next > now_t {
                continue;
            }
            let (Ok(when), Ok(tz)) = (parse_when(&s.info.spec.when), parse_tz(&s.info.spec.time_zone)) else { continue };
            let anchor = parse_time(&s.anchor).unwrap_or(next);
            let mut times = vec![next];
            let mut t = next;
            while let Some(n) = when.next_after(t, tz, anchor) {
                if n > now_t || times.len() >= 1000 {
                    break;
                }
                times.push(n);
                t = n;
            }
            let (runs, skipped) = plan_runs(&times, now_t, &s.info.spec.missed);
            if skipped > 0 {
                s.info.history.insert(0, ScheduleRun { at: now(), session_id: SessionId(String::new()), outcome: "skipped".into() });
                s.info.history.truncate(HISTORY);
            }
            s.info.next_fire = when.next_after(now_t, tz, anchor).map(fmt_time);
            changed = true;
            if runs > 0 {
                due.push((s.clone(), runs));
            }
        }
        if changed {
            let _ = save(rt, &f);
        }
    }
    for (s, runs) in due {
        let rt = rt.clone();
        tokio::spawn(async move {
            for _ in 0..runs {
                let _ = fire_and_record(&rt, &s).await;
            }
        });
    }
}

/// Crashes in a row after which a turn is given up on.
const MAX_CRASHES: u32 = 3;

/// Continue turns this service was running when it stopped or crashed. Subagents are left
/// alone: their parent continues and starts new ones if it still needs them.
async fn continue_turns(rt: &Arc<Runtime>) {
    let cut_short = |m: &crate::session::SessionMeta| {
        m.unfinished && !m.closed && m.parent.as_ref().is_none_or(|p| p.kind != ParentKind::Subagent)
    };
    for m in rt.all_meta().into_iter().filter(cut_short).filter(|m| !crate::agents::held(rt, m)) {
        let client = crate::extras::system_client(&m.owner, "restart", vec![Scope::SendTurns]);
        let s = match crate::dispatch::live_session(rt, &client, &m.session_id).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(session = %m.session_id, "could not continue after the restart: {}", e.message);
                continue;
            }
        };
        // Counted before any work and reset when a turn ends, so a turn that takes the service
        // down with it is not continued forever.
        let crashes = {
            let mut m = lock(&s.meta);
            m.crashes += 1;
            m.unfinished = m.crashes < MAX_CRASHES;
            m.crashes
        };
        s.save_meta();
        if crashes >= MAX_CRASHES {
            let message = format!("The service stopped {crashes} times in a row during this turn, so it will not be continued. Send a message to go on.");
            tracing::error!(session = %s.id, "{message}");
            s.emit(EventKind::Error { code: ErrorCode::Unavailable, message, retryable: false }, EventMeta::default());
            continue;
        }
        if crate::context::waiting_calls(&s.log.read_from(1).unwrap_or_default()).iter().any(|c| c.waiting) {
            crate::extras::wake(rt, &s, crate::context::WAITED.into(), String::new());
            continue;
        }
        crate::extras::wake(
            rt,
            &s,
            "restart".into(),
            "[Stewpot restarted while you were working. Continue from where you stopped. A call that was cancelled or \
             whose outcome is unknown may have run: check before you repeat anything that has side effects.]"
                .into(),
        );
    }
}

/// Start a turn where input arrived too late for the last one before the service stopped.
async fn answer_late_input(rt: &Arc<Runtime>) {
    // Those cut short are continued, or given up on, by `continue_turns`.
    for m in rt.all_meta().into_iter().filter(|m| !m.closed && !m.unfinished && m.crashes == 0 && !crate::agents::held(rt, m)) {
        if !crate::session::has_unread(&*rt.store, &m.session_id) {
            continue;
        }
        let client = crate::extras::system_client(&m.owner, "late", vec![Scope::SendTurns]);
        match crate::dispatch::live_session(rt, &client, &m.session_id).await {
            Ok(s) => crate::extras::settle(rt, &s, None),
            Err(e) => tracing::warn!(session = %m.session_id, "could not go on with waiting input: {}", e.message),
        }
    }
}

/// Start the scheduler if this engine is the service and no other process runs one.
/// Also resumes sessions with pending timers so they fire after a restart (TMR-6).
pub(crate) fn start(rt: &Arc<Runtime>) {
    if !rt.cfg.service {
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        tracing::warn!("the scheduler needs a tokio runtime; schedules will not fire");
        return;
    };
    match rt.store.try_lock(LOCK) {
        Ok(Some(held)) => *lock(&rt.longrun.scheduler.lock) = Some(held),
        Ok(None) => {
            tracing::warn!("another process runs the scheduler for this store");
            return;
        }
        Err(e) => {
            tracing::error!("could not take the scheduler lock; schedules will not fire: {e}");
            return;
        }
    }
    let weak = Arc::downgrade(rt);
    handle.spawn(async move {
        if let Some(rt) = weak.upgrade() {
            for m in crate::timers::sessions_with_timers(&rt) {
                let client = crate::extras::system_client(&m.owner, "timers", vec![Scope::SendTurns]);
                if let Err(e) = crate::dispatch::live_session(&rt, &client, &m.session_id).await {
                    tracing::warn!(session = %m.session_id, "could not resume a session with timers: {}", e.message);
                }
            }
        }
        if let Some(rt) = weak.upgrade() {
            answer_late_input(&rt).await;
            continue_turns(&rt).await;
        }
        loop {
            match weak.upgrade() {
                Some(rt) if rt.stopping.is_cancelled() => return,
                Some(rt) => tick(&rt).await,
                None => return,
            }
            tokio::time::sleep(TICK).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> OffsetDateTime {
        parse_time(s).unwrap()
    }

    #[test]
    fn cron_basics() {
        let c = Cron::parse("*/15 9-17 * * mon-fri").unwrap();
        // Saturday 2026-12-26 → next is Monday 09:00.
        assert_eq!(c.next_after(t("2026-12-26T10:07:00Z"), UtcOffset::UTC), Some(t("2026-12-28T09:00:00Z")));
        // Thursday 10:07 → 10:15.
        assert_eq!(c.next_after(t("2026-12-24T10:07:00Z"), UtcOffset::UTC), Some(t("2026-12-24T10:15:00Z")));
        // Strictly after.
        assert_eq!(c.next_after(t("2026-12-24T10:15:00Z"), UtcOffset::UTC), Some(t("2026-12-24T10:30:00Z")));
        let daily = Cron::parse("@daily").unwrap();
        assert_eq!(daily.next_after(t("2026-12-24T10:07:00Z"), UtcOffset::UTC), Some(t("2026-12-25T00:00:00Z")));
        // Both day fields restricted: either matches (1st of month or a Sunday).
        let either = Cron::parse("0 0 1 * 0").unwrap();
        assert_eq!(either.next_after(t("2026-12-24T10:00:00Z"), UtcOffset::UTC), Some(t("2026-12-27T00:00:00Z")));
        // Time zone offset: 09:00 at +05:30 is 03:30 UTC.
        let tz = parse_tz("+05:30").unwrap();
        let nine = Cron::parse("0 9 * * *").unwrap();
        assert_eq!(nine.next_after(t("2026-12-24T00:00:00Z"), tz), Some(t("2026-12-24T03:30:00Z")));
        // Feb 30 never happens.
        assert_eq!(Cron::parse("0 0 30 feb *").unwrap().next_after(t("2026-01-01T00:00:00Z"), UtcOffset::UTC), None);
        assert!(Cron::parse("60 * * * *").is_err());
        assert!(Cron::parse("* * *").is_err());
    }

    #[test]
    fn when_and_intervals() {
        let anchor = t("2026-12-24T00:00:00Z");
        let w = parse_when("every:15m").unwrap();
        assert_eq!(w.next_after(t("2026-12-24T00:20:00Z"), UtcOffset::UTC, anchor), Some(t("2026-12-24T00:30:00Z")));
        assert_eq!(w.next_after(t("2026-12-24T00:30:00Z"), UtcOffset::UTC, anchor), Some(t("2026-12-24T00:45:00Z")));
        assert_eq!(parse_when("every:90").unwrap(), When::Every(time::Duration::seconds(90)));
        let once = parse_when("once:2026-12-25T08:00:00Z").unwrap();
        assert_eq!(once.next_after(anchor, UtcOffset::UTC, anchor), Some(t("2026-12-25T08:00:00Z")));
        assert_eq!(once.next_after(t("2026-12-26T00:00:00Z"), UtcOffset::UTC, anchor), None);
        assert!(parse_when("weekly").is_err());
        assert!(parse_when("every:5x").is_err());
        assert!(parse_tz("Europe/Paris").is_err());
        assert_eq!(parse_tz("UTC-03:00").unwrap(), UtcOffset::from_hms(-3, 0, 0).unwrap());
    }

    #[test]
    fn missed_run_policies() {
        let now_t = t("2026-12-24T12:00:00Z");
        let missed = [t("2026-12-24T09:00:00Z"), t("2026-12-24T10:00:00Z"), t("2026-12-24T11:00:00Z")];
        assert_eq!(plan_runs(&missed, now_t, "run_once"), (1, 2));
        assert_eq!(plan_runs(&missed, now_t, "skip"), (0, 3));
        assert_eq!(plan_runs(&missed, now_t, "run_all"), (3, 0));
        let on_time = [t("2026-12-24T11:59:30Z")];
        assert_eq!(plan_runs(&on_time, now_t, "skip"), (1, 0));
        let mixed = [t("2026-12-24T11:00:00Z"), t("2026-12-24T11:59:30Z")];
        assert_eq!(plan_runs(&mixed, now_t, "run_once"), (1, 1));
    }
}

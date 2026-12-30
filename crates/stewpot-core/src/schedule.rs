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
//! `1d`) or `cron:<5-field expression>`. Cron times are read in the schedule's time zone:
//! an IANA name such as `Europe/Berlin`, `UTC`, or a fixed offset such as `+05:30`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::tz::{AmbiguousOffset, Offset, TimeZone};
use jiff::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};
use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_policy as policy;
use stewpot_protocol::{
    AfterUntrusted, Budgets, CapabilityDecl, Effect, ErrorCode, EventKind, MatcherSpec, Mode, UntrustedKind, UntrustedSource, ParentKind, RpcError, RuleSpec, ScheduleInfo, ScheduleRun, ScheduleSpec, Scope, SessionId,
    SessionInfo, ToolKind, ToolSpec,
};
use time::OffsetDateTime;

use crate::engine::ClientCtx;
use crate::eventlog::EventMeta;
use crate::ids::{now, parse_time};
use crate::runtime::Runtime;
use crate::session::{lock, IntoProtocol, Session, SessionMeta};
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};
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
    /// The hour field starts with `*`.
    hour_any: bool,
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
            hour_any: f[1].starts_with('*'),
        })
    }

    fn day_matches(&self, d: jiff::civil::Date) -> bool {
        if self.month & (1 << d.month()) == 0 {
            return false;
        }
        let dom = self.dom & (1 << d.day()) != 0;
        let dow = self.dow & (1 << d.weekday().to_sunday_zero_offset()) != 0;
        // Standard cron: when both day fields are restricted, either may match.
        if self.dom_any || self.dow_any {
            dom && dow
        } else {
            dom || dow
        }
    }

    /// The first fire time strictly after `t`, by the clocks of `tz`.
    ///
    /// Where clocks change, this does what cron on Linux and BSD does. A schedule for certain hours
    /// fires once: at the first pass through an hour that comes twice, and as much later as the
    /// clock jumped when its time is skipped (02:30 becomes 03:30). One whose hour field starts
    /// with `*` follows real time: it also fires in the repeated hour, and not for skipped times.
    pub fn next_after(&self, t: OffsetDateTime, tz: &TimeZone) -> Option<OffsetDateTime> {
        let after = Timestamp::from_nanosecond(t.unix_timestamp_nanos()).ok()?;
        let local = tz.to_datetime(after);
        // No clock change is larger than this, except when a place moves across the date line.
        let slack = 3.hours();
        let from = local.checked_sub(slack).ok()?;
        let mut date = from.date();
        let mut best: Option<Timestamp> = None;
        for _ in 0..(366 * 8) {
            if self.day_matches(date) {
                for (h, m) in (0..24).filter(|h| self.hour & (1 << h) != 0).flat_map(|h| (0..60).map(move |m| (h, m))) {
                    if self.minute & (1 << m) == 0 {
                        continue;
                    }
                    let at = date.at(h, m, 0, 0);
                    if at < from {
                        continue;
                    }
                    if let Some(b) = best {
                        if at > tz.to_datetime(b).checked_add(slack).ok()? {
                            return to_time(b);
                        }
                    }
                    let found = tz.to_ambiguous_timestamp(at);
                    let (first, second) = match found.offset() {
                        AmbiguousOffset::Unambiguous { .. } => (found.compatible().ok(), None),
                        AmbiguousOffset::Gap { .. } if self.hour_any => (None, None),
                        AmbiguousOffset::Fold { .. } if self.hour_any => (found.earlier().ok(), found.later().ok()),
                        _ => (found.compatible().ok(), None),
                    };
                    for x in [first, second].into_iter().flatten().filter(|x| *x > after) {
                        best = Some(best.map_or(x, |b| b.min(x)));
                    }
                }
            }
            if best.is_some_and(|b| date > tz.to_datetime(b).date()) {
                break;
            }
            date = date.tomorrow().ok()?;
        }
        best.and_then(to_time)
    }
}

fn to_time(t: Timestamp) -> Option<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp(t.as_second()).ok()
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

/// Parse a time zone: an IANA name such as `Europe/Berlin`, `UTC`, or a fixed offset such as `+05:30`.
pub fn parse_tz(s: &str) -> Result<TimeZone, String> {
    let t = s.trim();
    if matches!(t, "" | "UTC" | "Z") {
        return Ok(TimeZone::UTC);
    }
    let off = t.strip_prefix("UTC").unwrap_or(t);
    let Some(sign) = off.chars().next().filter(|c| matches!(c, '+' | '-')) else {
        // The name is looked up in a folder, so it must not lead out of it.
        let ok = t.len() <= 64 && t.split('/').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+')));
        let found = if ok { TimeZone::get(t).ok() } else { None };
        return found.ok_or_else(|| format!("no time zone is called {t:?}; use a name such as Europe/Berlin, UTC, or an offset such as +05:30"));
    };
    let bad = || format!("bad offset {t:?}");
    let (h, m) = off[1..].split_once(':').unwrap_or((&off[1..], "0"));
    let (h, m): (u8, u8) = (h.parse().map_err(|_| bad())?, m.parse().map_err(|_| bad())?);
    if h > 23 || m > 59 {
        return Err(bad());
    }
    let secs = (i32::from(h) * 60 + i32::from(m)) * 60;
    Offset::from_seconds(if sign == '-' { -secs } else { secs }).map(TimeZone::fixed).map_err(|_| bad())
}

impl When {
    /// The first fire time strictly after `t`.
    pub fn next_after(&self, t: OffsetDateTime, tz: &TimeZone, anchor: OffsetDateTime) -> Option<OffsetDateTime> {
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
    /// Another process asked for a run now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    asked: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default)]
    schedules: Vec<Stored>,
}

/// Scheduler state kept on the runtime.
#[derive(Default)]
pub struct SchedulerState {
    /// The scheduler lock, held while this process runs the scheduler.
    lock: Mutex<Option<Box<dyn store::StoreLock>>>,
    /// Session of each schedule's latest run, for the overlap policy.
    running: Mutex<HashMap<(String, String), SessionId>>,
    /// Held for a schedule from the look at its latest run until the next one has begun. Two that waited for the
    /// same run would else start together.
    starting: Mutex<HashMap<(String, String), Turnstile>>,
}

type Turnstile = Arc<tokio::sync::Mutex<()>>;

const KEY: &str = "schedules.json";
pub(crate) const LOCK: &str = "scheduler";

fn load(rt: &Runtime) -> StoreFile {
    store::get_json(&*rt.store, KEY).unwrap_or_default()
}

/// The sessions that schedules go on with, by owner and name. An error if that cannot be known.
pub(crate) fn go_on_with(rt: &Runtime) -> std::io::Result<Vec<(String, String)>> {
    let f: StoreFile = store::json_if_there(&*rt.store, KEY)?.unwrap_or_default();
    Ok(f.schedules.into_iter().filter_map(|s| Some((s.owner, s.info.spec.resume?))).collect())
}

fn save(rt: &Runtime, f: &StoreFile) -> Result<(), RpcError> {
    store::put_json(&*rt.store, KEY, f).map_err(|e| RpcError::internal(format!("could not save schedules: {e}")))
}

/// Held for a read-modify-write of the schedules, which the service and commands both do.
fn changing(rt: &Runtime) -> Result<(Box<dyn store::StoreLock>, StoreFile), RpcError> {
    store::wait_lock(&*rt.store, "schedules").and_then(|g| Ok((g, store::read_json(&*rt.store, KEY)?))).map_err(|e| {
        tracing::error!("could not change the schedules: {e}");
        RpcError::internal(format!("could not change the schedules: {e}"))
    })
}

/// True when some process runs the scheduler for this store (SCH-8).
pub(crate) fn service_running(rt: &Runtime) -> bool {
    lock(&rt.longrun.scheduler.lock).is_some() || matches!(rt.store.try_lock(LOCK), Ok(None))
}

/// True when this process is the one that runs schedules and sends notifications.
pub(crate) fn is_service(rt: &Runtime) -> bool {
    lock(&rt.longrun.scheduler.lock).is_some()
}

fn record_run(rt: &Runtime, owner: &str, name: &str, run: ScheduleRun) {
    let Ok((_g, mut f)) = changing(rt) else { return };
    if let Some(s) = f.schedules.iter_mut().find(|s| s.owner == owner && s.info.spec.name == name) {
        s.info.history.insert(0, run);
        s.info.history.truncate(HISTORY);
        let _ = save(rt, &f);
    }
}

fn set_outcome(rt: &Runtime, owner: &str, name: &str, session: &SessionId, outcome: &str) {
    let Ok((_g, mut f)) = changing(rt) else { return };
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

/// A run is a session with a prompt, so it takes the scope those take.
fn may_start_work(c: &ClientCtx) -> Result<(), RpcError> {
    match c.has(Scope::SendTurns) {
        true => Ok(()),
        false => Err(RpcError::forbidden("starting work on a schedule needs the send_turns scope too")),
    }
}

/// Allow rules answer approvals in advance, for a session and for a schedule.
fn may_store_rules(c: &ClientCtx, spec: &ScheduleSpec) -> Result<(), RpcError> {
    match spec.allow.is_empty() || c.has(Scope::AnswerApprovals) {
        true => Ok(()),
        false => Err(RpcError::forbidden("allow rules in a schedule need the answer_approvals scope")),
    }
}

/// As for a session.
fn may_set_level(c: &ClientCtx, spec: &ScheduleSpec) -> Result<(), RpcError> {
    match spec.after_untrusted.is_none_or(|v| v == AfterUntrusted::Ask) || c.has(Scope::ChangeMode) {
        true => Ok(()),
        false => Err(RpcError::forbidden("after_untrusted needs the change_mode scope, unless it is ask")),
    }
}

fn named(rt: &Runtime, owner: &str, name: &str) -> Option<SessionMeta> {
    rt.all_meta().into_iter().find(|m| m.owner == owner && m.name.as_deref() == Some(name))
}

/// A session that exists already keeps its own rules, so a schedule that would limit it more cannot
/// use it.
fn same_rules(rt: &Runtime, m: &SessionMeta, spec: &ScheduleSpec, untrusted: &[UntrustedSource]) -> Result<(), RpcError> {
    let p = &m.params;
    let least = spec.after_untrusted.or((!untrusted.is_empty()).then(AfterUntrusted::default));
    // One that is not open may still get a stricter one from the configuration: see `fire`.
    let own = rt.live(&m.session_id).map(|s| s.cfg.after_untrusted).or(p.after_untrusted);
    let fits = spec.deny.iter().all(|r| p.deny.contains(r))
        && spec.tools.as_ref().is_none_or(|t| p.tools.as_ref().is_some_and(|own| own.iter().all(|n| t.contains(n))))
        && (p.review_all || !spec.review_all)
        // Its own already are the lower ones.
        && { let mut both = p.budgets.clone(); both.tighten(&spec.budgets); both == p.budgets }
        && own.is_none_or(|v| least.is_none_or(|l| v >= l));
    match fits {
        true => Ok(()),
        false => Err(RpcError::conflict("the session this schedule goes on with has fewer limits than the schedule; let it start new sessions, or leave its rules out")),
    }
}

/// The next times of a schedule that is not saved yet, so that people see what they wrote.
pub(crate) fn preview(p: &stewpot_protocol::SchedulePreviewParams) -> Result<stewpot_protocol::SchedulePreviewResult, RpcError> {
    let when = parse_when(&p.when).map_err(RpcError::invalid_params)?;
    let tz = parse_tz(&p.time_zone).map_err(RpcError::invalid_params)?;
    let now_t = OffsetDateTime::now_utc();
    let next = std::iter::successors(when.next_after(now_t, &tz, now_t), |t| when.next_after(*t, &tz, now_t));
    Ok(stewpot_protocol::SchedulePreviewResult { next: next.take(5).map(fmt_time).collect() })
}

/// Whether the user's settings have schedules on. Those of a project have no say: schedules are the user's.
fn on(rt: &Runtime) -> bool {
    let cfg = rt.config_for(None);
    let (flags, _) = stewpot_protocol::flags::resolve(&cfg.flags, &cfg.locked_flags);
    stewpot_protocol::flags::is_on(&flags, "schedules")
}

/// Create or update a schedule (SCH-5, SCH-7, SCH-8). `untrusted` is the untrusted content that may be
/// behind it. What a schedule already has of that stays, whoever changes it (SEC-5).
pub(crate) fn put(rt: &Arc<Runtime>, c: &ClientCtx, mut spec: ScheduleSpec, mut untrusted: Vec<UntrustedSource>, create: bool) -> Result<ScheduleInfo, RpcError> {
    if !on(rt) {
        return Err(RpcError::new(ErrorCode::Unavailable, "schedules are turned off"));
    }
    if !service_running(rt) {
        return Err(crate::extras::no_service());
    }
    if !valid_name(&spec.name) {
        return Err(RpcError::invalid_params("name must be 1-64 letters, digits, '-', '_' or '.'"));
    }
    if spec.prompt.trim().is_empty() {
        return Err(RpcError::invalid_params("prompt is empty; it must be a complete instruction"));
    }
    let when = parse_when(&spec.when).map_err(RpcError::invalid_params)?;
    let tz = parse_tz(&spec.time_zone).map_err(RpcError::invalid_params)?;
    if !matches!(spec.missed.as_str(), "skip" | "run_once" | "run_all") {
        return Err(RpcError::invalid_params("missed must be skip, run_once or run_all"));
    }
    if !matches!(spec.overlap.as_str(), "skip" | "queue" | "replace") {
        return Err(RpcError::invalid_params("overlap must be skip, queue or replace"));
    }
    let b = &spec.budgets;
    if b.max_cost_usd.is_some_and(|c| !c.is_finite() || c <= 0.0) || [b.max_tokens, b.max_wall_secs, b.max_steps_per_turn.map(u64::from), b.max_turns.map(u64::from), b.max_age_secs, b.max_idle_secs].contains(&Some(0)) {
        return Err(RpcError::invalid_params("budgets must be more than zero"));
    }
    // They would end all later runs too.
    let of_turn = Budgets { max_wall_secs: b.max_wall_secs, max_steps_per_turn: b.max_steps_per_turn, ..Default::default() };
    if spec.resume.is_some() && *b != of_turn {
        return Err(RpcError::invalid_params("a session that a schedule goes on with adds up over all runs, so only max_wall_secs and max_steps_per_turn can be limited; give an agent daily limits instead"));
    }
    let ws = std::path::Path::new(&spec.workspace);
    if !ws.is_absolute() || !ws.is_dir() {
        return Err(RpcError::invalid_params("workspace must be an existing absolute directory"));
    }
    may_start_work(c)?;
    // A run is never looser than its creator could make a session (SCH-7, POL-16).
    if spec.mode.strictness() < Mode::Manual.strictness() && !c.has(Scope::ChangeMode) {
        return Err(RpcError::forbidden("auto and dangerous schedules need the change_mode scope"));
    }
    may_store_rules(c, &spec)?;
    crate::config::check_rules(spec.deny.iter().chain(&spec.allow)).map_err(RpcError::invalid_params)?;
    if matches!(spec.mode, Mode::Auto | Mode::Dangerous) && !rt.cfg.sandbox.is_enforcing() {
        return Err(RpcError::new(ErrorCode::Conflict, "unattended auto or dangerous runs need an active sandbox"));
    }
    let now_t = OffsetDateTime::now_utc();
    let next = when.next_after(now_t, &tz, now_t);
    if next.is_none() {
        return Err(RpcError::invalid_params("this schedule would never fire"));
    }

    let (_g, mut f) = changing(rt)?;
    let existing = f.schedules.iter().position(|s| s.owner == c.owner && s.info.spec.name == spec.name);
    let mut paused_at = None;
    let history = match (existing, create) {
        (Some(_), true) => return Err(RpcError::conflict(format!("a schedule named {} already exists", spec.name))),
        (None, false) => return Err(RpcError::not_found("no such schedule")),
        (Some(i), false) => {
            let old = f.schedules.remove(i).info;
            // Changing it does not set it going again.
            paused_at = old.paused_at;
            let was = old.spec.after_untrusted;
            if spec.after_untrusted.is_some_and(|v| v < was.unwrap_or_default()) {
                return Err(RpcError::conflict("a change cannot make a schedule less strict after untrusted content; remove it and create a new one"));
            }
            spec.after_untrusted = spec.after_untrusted.or(was);
            untrusted.splice(0..0, old.untrusted);
            old.history
        }
        (None, true) => vec![],
    };
    may_set_level(c, &spec)?;
    if let Some(m) = spec.resume.as_ref().and_then(|n| named(rt, &c.owner, n)) {
        same_rules(rt, &m, &spec, &untrusted)?;
    }
    let info = ScheduleInfo { spec, untrusted, next_fire: next.map(fmt_time), paused_at, history, created_by: format!("{} (client {})", c.owner, c.client_id) };
    f.schedules.push(Stored { owner: c.owner.clone(), info: info.clone(), anchor: fmt_time(now_t), scopes: c.scopes.clone(), asked: false });
    save(rt, &f)?;
    Ok(shown(info))
}

/// As clients see it. The time a paused schedule stopped at is only for resuming it.
fn shown(mut i: ScheduleInfo) -> ScheduleInfo {
    if i.paused_at.is_some() {
        i.next_fire = None;
    }
    i
}

/// Pause or resume a schedule. Doing it twice changes nothing.
///
/// The next time stays where it was, so times that pass meanwhile are missed ones: after resuming,
/// the next look at the schedule treats them by its rule for those, as after a time without the service.
pub(crate) fn set_paused(rt: &Runtime, c: &ClientCtx, name: &str, pause: bool) -> Result<ScheduleInfo, RpcError> {
    may_start_work(c)?;
    let (_g, mut f) = changing(rt)?;
    let s = f.schedules.iter_mut().find(|s| s.owner == c.owner && s.info.spec.name == name).ok_or_else(|| RpcError::not_found("no such schedule"))?;
    if pause == s.info.paused_at.is_some() {
        return Ok(shown(s.info.clone()));
    }
    if !pause && s.info.spec.mode.strictness() < Mode::Manual.strictness() && !c.has(Scope::ChangeMode) {
        return Err(RpcError::forbidden("auto and dangerous schedules need the change_mode scope"));
    }
    if !pause {
        may_set_level(c, &s.info.spec)?;
    }
    if !pause {
        may_store_rules(c, &s.info.spec)?;
    }
    s.info.paused_at = pause.then(now);
    let now_t = OffsetDateTime::now_utc();
    let late = s.info.next_fire.as_deref().and_then(parse_time).filter(|t| *t <= now_t);
    if let (false, Some(late), "skip") = (pause, late, s.info.spec.missed.as_str()) {
        // Even one that passed just now, which would count as on time without the pause.
        if let (Ok(when), Ok(tz)) = (parse_when(&s.info.spec.when), parse_tz(&s.info.spec.time_zone)) {
            let anchor = parse_time(&s.anchor).unwrap_or(late);
            s.info.next_fire = when.next_after(now_t, &tz, anchor).map(fmt_time);
            s.info.history.insert(0, ScheduleRun { at: now(), session_id: SessionId(String::new()), outcome: "skipped".into() });
            s.info.history.truncate(HISTORY);
        }
    }
    let info = s.info.clone();
    save(rt, &f)?;
    Ok(shown(info))
}

/// Schedules of an owner.
pub(crate) fn list(rt: &Runtime, owner: &str) -> Vec<ScheduleInfo> {
    load(rt).schedules.into_iter().filter(|s| s.owner == owner).map(|s| shown(s.info)).collect()
}

/// Delete a schedule.
pub(crate) fn delete(rt: &Runtime, owner: &str, name: &str) -> Result<(), RpcError> {
    let (_g, mut f) = changing(rt)?;
    let before = f.schedules.len();
    f.schedules.retain(|s| !(s.owner == owner && s.info.spec.name == name));
    if f.schedules.len() == before {
        return Err(RpcError::not_found("no such schedule"));
    }
    save(rt, &f)
}

/// Run a schedule now (SCH-5). The service does it, also when another process asks: a command that
/// ends would take the run with it.
pub(crate) async fn run_now(rt: &Arc<Runtime>, client: &ClientCtx, name: &str) -> Result<SessionInfo, RpcError> {
    may_start_work(client)?;
    let none = || RpcError::not_found("no such schedule");
    let find = || load(rt).schedules.into_iter().find(|s| s.owner == client.owner && s.info.spec.name == name);
    let stored = find().ok_or_else(none)?;
    if is_service(rt) {
        return fire_and_record(rt, &stored, true).await;
    }
    if !service_running(rt) {
        return Err(crate::extras::no_service());
    }
    let set = |asked: bool| {
        let (_g, mut f) = changing(rt)?;
        let s = f.schedules.iter_mut().find(|s| s.owner == client.owner && s.info.spec.name == name).ok_or_else(none)?;
        let was = std::mem::replace(&mut s.asked, asked);
        save(rt, &f)?;
        Ok::<_, RpcError>(was)
    };
    if set(true)? {
        return Err(RpcError::conflict("the service was already asked to run it"));
    }
    for _ in 0..150 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let now = find().ok_or_else(none)?;
        let new = |r: &&ScheduleRun| !stored.info.history.iter().any(|old| old.at == r.at && old.session_id == r.session_id);
        let Some(run) = now.info.history.iter().find(new).filter(|_| !now.asked) else { continue };
        return match run.outcome.as_str() {
            "skipped" => Err(RpcError::conflict("skipped: the previous run is still going")),
            _ if run.session_id.0.is_empty() => Err(RpcError::internal("the run could not start; the service's log says why")),
            _ => crate::dispatch::info(rt, client, &run.session_id),
        };
    }
    Err(match set(false)? {
        true => RpcError::new(ErrorCode::Unavailable, "the service did not take it on. Check whether it is still running"),
        false => RpcError::conflict("the service took it on, and it waits for the previous run to end"),
    })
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
///
/// `asked` is a run the user wants now, which a pause does not hold back. Others may have waited
/// for hours, and the schedule may be paused since.
async fn fire(rt: &Arc<Runtime>, st: &Stored, asked: bool) -> Result<SessionInfo, RpcError> {
    let spec = &st.info.spec;
    let key = (st.owner.clone(), spec.name.clone());
    let still = || {
        let paused = !asked && load(rt).schedules.iter().any(|s| s.owner == st.owner && s.info.spec.name == spec.name && s.info.paused_at.is_some());
        if paused { Err(RpcError::conflict("skipped: the schedule was paused")) } else { Ok(()) }
    };
    let client = crate::extras::system_client(&st.owner, &format!("schedule:{}", spec.name), st.scopes.clone());
    let starting = lock(&rt.longrun.scheduler.starting).entry(key.clone()).or_default().clone();
    let _one = match (starting.try_lock(), spec.overlap.as_str()) {
        (Ok(g), _) => g,
        (Err(_), "queue" | "replace") => starting.lock().await,
        _ => return Err(RpcError::conflict("skipped: the previous run is still going")),
    };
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
    still()?;
    let info: SessionInfo = match &spec.resume {
        Some(name) => {
            let v = if let Some(m) = named(rt, &st.owner, name) {
                same_rules(rt, &m, spec, &st.info.untrusted)?;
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
    still()?;
    if !st.info.untrusted.is_empty() || spec.after_untrusted.is_some() {
        let s = rt.live(&info.session_id).ok_or_else(|| RpcError::internal("the session of the run is not open"))?;
        // Now its real level is known.
        let meta = lock(&s.meta).clone();
        same_rules(rt, &meta, spec, &st.info.untrusted)?;
        if !st.info.untrusted.is_empty() {
            s.mark(UntrustedKind::Schedule, &spec.name);
        }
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
        "config_sources": [{"kind": "user_limits"}],
        "tools": spec.tools,
        "allow": spec.allow,
        "deny": spec.deny,
        "review_all": spec.review_all,
        "budgets": spec.budgets,
    });
    if let Some(m) = &spec.model {
        p["model"] = json!(m);
    }
    if let Some(v) = &spec.after_untrusted {
        p["after_untrusted"] = json!(v);
    }
    if let Some(n) = name {
        p["name"] = json!(n);
    }
    crate::extras::call(rt, client, "session/create", p).await
}

/// Fire and record the run in history; a failed run is logged for the owner (SCH-9).
async fn fire_and_record(rt: &Arc<Runtime>, st: &Stored, asked: bool) -> Result<SessionInfo, RpcError> {
    let name = st.info.spec.name.clone();
    match fire(rt, st, asked).await {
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
            if outcome == "failed" {
                crate::notifications::run_failed(rt, &st.owner, &format!("schedule:{name}"), None).await;
            }
            Err(e)
        }
    }
}

/// Mark the run failed if its turn does not end well, and tell the user.
fn watch_outcome(rt: &Arc<Runtime>, owner: String, name: String, session: SessionId) {
    let weak = Arc::downgrade(rt);
    tokio::spawn(async move {
        // Let the turn register before watching it.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let Some(s) = weak.upgrade().and_then(|rt| rt.live(&session)) else { return };
        // After a crash the turn goes on a little later.
        while lock(&s.turn).is_some() || { let m = lock(&s.meta); m.unfinished && !m.closed } {
            if weak.upgrade().is_none_or(|rt| rt.stopping.is_cancelled() && lock(&s.turn).is_none()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let reason = s.log.read_from(1).unwrap_or_default().into_iter().rev().find_map(|e| match e.kind {
            EventKind::TurnFinished { reason, .. } => Some(reason),
            _ => None,
        });
        drop(s);
        // After `shutdown` the next service goes on with the turn, and watches it again.
        let Some(reason) = reason.filter(|r| !matches!(r.as_str(), "end_turn" | "shutdown")) else { return };
        if let Some(rt) = weak.upgrade() {
            tracing::warn!(schedule = %name, owner = %owner, "scheduled run ended with {reason}");
            set_outcome(&rt, &owner, &name, &session, "failed");
            // The user stopped or paused it, or a budget did, which has its own notification. A run also
            // ends as `paused` after three rejected calls: when nobody was there to approve them.
            let by_user = reason == "interrupted" || reason == "paused" && rt.meta(&session).is_some_and(|m| crate::agents::held(&rt, &m));
            if !by_user && reason != "budget" {
                crate::notifications::run_failed(&rt, &owner, &format!("schedule:{name}"), Some(session)).await;
            }
        }
    });
}

/// One scheduler pass: work out what is due, advance next fire times, then fire.
async fn tick(rt: &Arc<Runtime>) {
    crate::messaging::hand_out(rt).await;
    let now_t = OffsetDateTime::now_utc();
    let mut due: Vec<(Stored, usize, bool)> = vec![];
    {
        let Ok((_g, mut f)) = changing(rt) else { return };
        let mut changed = false;
        // Reads the settings, so only when something is due.
        let on = std::cell::LazyCell::new(|| on(rt));
        for s in f.schedules.iter_mut() {
            if std::mem::take(&mut s.asked) {
                changed = true;
                due.push((s.clone(), 1, true));
            }
            if s.info.paused_at.is_some() {
                continue;
            }
            let Some(next) = s.info.next_fire.as_deref().and_then(parse_time) else { continue };
            if next > now_t {
                continue;
            }
            let (Ok(when), Ok(tz)) = (parse_when(&s.info.spec.when), parse_tz(&s.info.spec.time_zone)) else { continue };
            let anchor = parse_time(&s.anchor).unwrap_or(next);
            let mut times = vec![next];
            let mut t = next;
            while let Some(n) = when.next_after(t, &tz, anchor) {
                if n > now_t || times.len() >= 1000 {
                    break;
                }
                times.push(n);
                t = n;
            }
            let (runs, skipped) = if *on { plan_runs(&times, now_t, &s.info.spec.missed) } else { (0, times.len()) };
            if skipped > 0 {
                s.info.history.insert(0, ScheduleRun { at: now(), session_id: SessionId(String::new()), outcome: "skipped".into() });
                s.info.history.truncate(HISTORY);
            }
            s.info.next_fire = when.next_after(now_t, &tz, anchor).map(fmt_time);
            changed = true;
            if runs > 0 {
                due.push((s.clone(), runs, false));
            }
        }
        if changed {
            let _ = save(rt, &f);
        }
    }
    for (s, runs, asked) in due {
        let rt = rt.clone();
        tokio::spawn(async move {
            for _ in 0..runs {
                let _ = fire_and_record(&rt, &s, asked).await;
            }
        });
    }
}

/// Runs whose turn was cut short when the service stopped.
fn unfinished_runs(rt: &Runtime) -> Vec<(String, String, SessionId)> {
    let all = load(rt).schedules;
    let runs = all.iter().flat_map(|s| s.info.history.iter().map(move |r| (s.owner.clone(), s.info.spec.name.clone(), r.session_id.clone())));
    let mut seen = std::collections::HashSet::new();
    runs.filter(|(_, _, id)| seen.insert(id.clone()) && rt.meta(id).is_some_and(|m| m.unfinished)).collect()
}

/// Crashes in a row after which a turn is given up on.
pub(crate) const MAX_CRASHES: u32 = 3;

/// How long a turn waits before it is tried again: not at all after one stop, which may have been meant.
fn crash_pause(crashes: u32) -> Duration {
    Duration::from_secs(if crashes < 2 { 0 } else { 5 << (crashes - 2).min(6) })
}

/// What an agent is told whose turn a restart cut short.
pub(crate) const GO_ON: &str = "[Stewpot restarted while you were working. Continue from where you stopped. A call that was cancelled or \
     whose outcome is unknown may have run: check before you repeat anything that has side effects.]";

/// Continue turns this service was running when it stopped or crashed. Of subagents only those go on that
/// waited for the user: for the others, their parent starts new ones if it still needs them.
async fn continue_turns(rt: &Arc<Runtime>) {
    let all = rt.all_meta();
    let going: Vec<_> = all.iter().filter(|m| crate::subagent::goes_on(rt, m) && !crate::agents::held(rt, m)).cloned().collect();
    let above: std::collections::HashSet<_> = going.iter().filter_map(|m| Some(m.parent.as_ref()?.session_id.clone())).collect();
    // A subagent that goes on is opened by the session above it. One that does not can still have those below it that do.
    let cut_short = |m: &crate::session::SessionMeta| match m.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent) {
        _ if m.closed => false,
        true => above.contains(&m.session_id) && !going.iter().any(|g| g.session_id == m.session_id),
        false => m.unfinished || above.contains(&m.session_id),
    };
    let open: std::collections::HashSet<_> = all.iter().filter(|m| !m.closed).map(|m| m.session_id.clone()).collect();
    for m in all.into_iter().filter(cut_short).filter(|m| !crate::agents::held(rt, m)) {
        let client = crate::extras::system_client(&m.owner, "restart", vec![Scope::SendTurns]);
        let s = match crate::dispatch::live_session(rt, &client, &m.session_id).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(session = %m.session_id, "could not continue after the restart: {}", e.message);
                continue;
            }
        };
        continue_turn(rt, &s).await;
    }
    for m in going.into_iter().filter(|m| m.parent.as_ref().is_some_and(|p| !open.contains(&p.session_id))) {
        crate::subagent::go_on_alone(rt, m).await;
    }
}

/// Go on with one session that a restart cut short, or with subagents of it.
pub(crate) async fn continue_turn(rt: &Arc<Runtime>, s: &Arc<Session>) {
    // It works since then, perhaps on what came in meanwhile.
    let works = lock(&s.turn).is_some();
    if works || !lock(&s.meta).unfinished {
        let below = crate::subagent::reopen(rt, s).await;
        // Those that do not go on are something to hear of.
        if lock(&s.turn).is_none() {
            crate::extras::settle(rt, s, None);
        }
        crate::subagent::let_work(rt, s, below);
        return;
    }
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
        // Those below it did not do that, and one of them may wait for the user.
        let below = crate::subagent::reopen(rt, s).await;
        crate::subagent::let_work(rt, s, below);
        return;
    }
    let below = crate::subagent::reopen(rt, s).await;
    // Its own turn first, then those below it.
    if crate::context::waiting_calls(&s.log.read_from(1).unwrap_or_default()).iter().any(|c| c.waiting) {
        crate::extras::wake(rt, s, crate::context::WAITED.into(), String::new());
        crate::subagent::let_work(rt, s, below);
        return;
    }
    // Whatever took the service down may need a moment to go away (AON-2).
    let pause = crash_pause(crashes);
    if pause.is_zero() {
        crate::extras::wake(rt, s, "restart".into(), GO_ON.into());
    } else {
        let (rt, s) = (rt.clone(), s.clone());
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(pause) => {}
                _ = rt.stopping.cancelled() => return,
            }
            // Unless somebody had it go on, or closed it, meanwhile.
            if lock(&s.turn).is_none() && lock(&s.meta).unfinished {
                crate::extras::wake(&rt, &s, "restart".into(), GO_ON.into());
            }
        });
    }
    crate::subagent::let_work(rt, s, below);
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
    handle.spawn(crate::notifications::run(weak.clone()));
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
            crate::webhooks::recover(&rt).await;
            answer_late_input(&rt).await;
            let runs = unfinished_runs(&rt);
            continue_turns(&rt).await;
            for (owner, name, session) in runs {
                watch_outcome(&rt, owner, name, session);
            }
        }
        tokio::spawn(crate::webhooks::run(weak.clone()));
        tokio::spawn(crate::board::run(weak.clone()));
        loop {
            match weak.upgrade() {
                Some(rt) if rt.stopping.is_cancelled() => return,
                Some(rt) => {
                    crate::repeat::clean(&rt);
                    tick(&rt).await
                }
                None => return,
            }
            tokio::time::sleep(TICK).await;
        }
    });
}

// ------------------------------------------------------------------ proposed by an agent

/// `core.schedule`: an agent proposes a schedule (SCH-6). Whatever the mode and the rules, only the
/// user can approve it: see [`question`].
pub struct ScheduleTool;

pub(crate) const TOOL: &str = "core.schedule";

/// What an agent may write. The rest of the schedule comes from its session.
#[derive(Deserialize)]
struct Proposal {
    name: String,
    when: String,
    #[serde(default = "utc")]
    time_zone: String,
    prompt: String,
    #[serde(default = "manual")]
    mode: Mode,
}

fn utc() -> String {
    "UTC".into()
}

fn manual() -> Mode {
    Mode::Manual
}

/// The rule as it would be written in a request.
fn as_written(r: &policy::Rule) -> RuleSpec {
    use policy::{HostPattern, Matcher, PathPattern};
    let path = |p: &PathPattern| match p {
        PathPattern::Exact(p) | PathPattern::Under(p) | PathPattern::Glob(p) => p.clone(),
    };
    let matcher = match &r.matcher {
        Matcher::Tool(tool) => MatcherSpec::Tool { tool: tool.clone() },
        Matcher::Command { program, args } => MatcherSpec::Command { program: program.clone(), args: args.clone() },
        Matcher::Path(p) => MatcherSpec::Path { path: path(p) },
        Matcher::Read(p) => MatcherSpec::Read { path: path(p) },
        Matcher::Write(p) => MatcherSpec::Write { path: path(p) },
        Matcher::Host(HostPattern::Any) => MatcherSpec::Host { host: "*".into() },
        Matcher::Host(HostPattern::Exact(h)) => MatcherSpec::Host { host: h.clone() },
        Matcher::Host(HostPattern::Domain(d)) => MatcherSpec::Host { host: format!("*.{d}") },
        Matcher::Mcp { server, tool } => MatcherSpec::Mcp { server: server.clone(), tool: tool.clone() },
    };
    RuleSpec { id: r.id.clone(), after_untrusted: r.after_untrusted(), matcher }
}

/// The schedule an agent asks for, with the limits of its session, so that runs can do no more than
/// the session could.
fn proposed(s: &Session, mode: policy::Mode, input: &Value) -> Result<ScheduleSpec, String> {
    let p: Proposal = serde_json::from_value(input.clone()).map_err(|e| e.to_string())?;
    let meta = lock(&s.meta).clone();
    let live = lock(&s.live);
    let current: Mode = mode.into_protocol();
    if p.mode == Mode::Dangerous || p.mode.strictness() < current.strictness() {
        return Err("Runs cannot be in a looser mode than this session, nor in dangerous mode. The user can make such a schedule.".into());
    }
    // Those of the administrator and the user are read again for every run.
    let of_project = live.deny_rules.iter().filter(|r| matches!(r.layer, policy::Layer::Project | policy::Layer::Imported)).map(as_written);
    let tools = live.tools.values().map(|t| t.spec()).filter(|t| t.kind == ToolKind::Builtin && t.name != TOOL).map(|t| t.name).collect();
    Ok(ScheduleSpec {
        name: p.name,
        when: p.when,
        time_zone: p.time_zone,
        prompt: p.prompt,
        workspace: meta.workspace,
        resume: None,
        mode: p.mode,
        missed: "run_once".into(),
        overlap: "skip".into(),
        model: Some(meta.model),
        tools: Some(tools),
        allow: meta.params.allow,
        deny: of_project.chain(meta.params.deny).collect(),
        review_all: live.policy.review_all(),
        // Without it, runs are as strict as the user's configuration says, and never `off`.
        after_untrusted: Some(s.cfg.after_untrusted).filter(|v| *v == AfterUntrusted::Ask),
        budgets: meta.params.budgets,
    })
}

/// Why the user is asked, with what the call itself does not show.
pub(crate) fn question(s: &Session, mode: policy::Mode, input: &Value) -> Result<String, String> {
    let p = proposed(s, mode, input)?;
    let mode = serde_json::to_value(p.mode).ok().and_then(|m| m.as_str().map(String::from)).unwrap_or_default();
    let allow = match p.allow.len() {
        0 => "asking you for what no rule allows".to_string(),
        _ => format!("without asking for what this session's rules allow: {}", p.allow.iter().filter_map(|r| serde_json::to_string(&r.matcher).ok()).collect::<Vec<_>>().join(", ")),
    };
    // With another setting the policy says it, see `untrusted::risk`.
    let untrusted = Some(s).filter(|s| s.cfg.after_untrusted == AfterUntrusted::Off).and_then(crate::untrusted::described);
    let untrusted = untrusted.map(|o| format!(". This session has read untrusted content that may be behind it: {o}")).unwrap_or_default();
    Ok(format!("only you can approve a schedule. Its runs start on their own, in {mode} mode, {allow}{untrusted}"))
}

/// What a call of [`ScheduleTool`] needs before anything else is asked: the user. `mode`: the one the call is judged in.
pub(crate) fn verdict(s: &Session, mode: policy::Mode, spec: &ToolSpec, input: &Value) -> Option<policy::HookVerdict> {
    let mine = spec.name == TOOL && spec.kind == ToolKind::Builtin;
    let outcome = || question(s, mode, input).map_or_else(policy::HookOutcome::Reject, policy::HookOutcome::Ask);
    mine.then(|| policy::HookVerdict { name: spec.name.clone(), outcome: outcome() })
}

#[async_trait]
impl Tool for ScheduleTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: TOOL.into(),
            description: "Propose a schedule: work that starts by itself at set times, each time in a new session that knows \
                          nothing of this one. The user is always asked first. Use it only for work the user wants repeated \
                          or done at a later time; to wait within this session, use core.timer."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Letters, digits, - _ and ."},
                    "when": {"type": "string", "description": "once:<RFC 3339 time>, every:<90s, 15m, 2h or 1d>, or cron:<minute hour day-of-month month day-of-week>"},
                    "time_zone": {"type": "string", "description": "For cron, such as Europe/Berlin. Default UTC"},
                    "prompt": {"type": "string", "description": "Everything the run needs to know. Nobody is there to ask"},
                    "mode": {"type": "string", "enum": ["plan", "manual", "auto"], "description": "Default manual; no looser than this session's"}
                },
                "required": ["name", "when", "prompt"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl { effect: Effect::Mutating, idempotent: false, parallel: false, timeout_ms: Some(30_000), ..CapabilityDecl::read_only() },
            role: None,
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let p: Proposal = serde_json::from_value(input.clone()).map_err(|e| ToolError::InvalidInput(e.to_string()))?;
        parse_when(&p.when).and_then(|_| parse_tz(&p.time_zone)).map_err(ToolError::InvalidInput)?;
        Ok(CallPlan {
            summary: format!("schedule {}: {} ({}) in {}: {}", p.name, p.when, p.time_zone, env.workspace.display(), p.prompt),
            effect: Some(Effect::Mutating),
            ..Default::default()
        })
    }

    async fn run(&self, input: Value, _ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let h = crate::extras::current().ok_or_else(|| ToolError::Failed("schedules are not available here".into()))?;
        let mode = lock(&h.session.live).policy.mode();
        let spec = match proposed(&h.session, mode, &input) {
            Ok(s) => s,
            Err(why) => return Ok(ToolResult::error(why)),
        };
        // What the user granted by approving it.
        let mut scopes = vec![Scope::SendTurns];
        if spec.mode.strictness() < Mode::Manual.strictness() {
            scopes.push(Scope::ChangeMode);
        }
        if !spec.allow.is_empty() {
            scopes.push(Scope::AnswerApprovals);
        }
        let owner = lock(&h.session.meta).owner.clone();
        let client = crate::extras::system_client(&owner, &format!("agent in session {}", h.session.id), scopes);
        let untrusted = lock(&h.session.live).untrusted.clone();
        Ok(match put(&h.rt, &client, spec, untrusted, true) {
            Ok(i) => ToolResult::ok(format!("The user approved the schedule {}. It first runs at {}.", i.spec.name, i.next_fire.unwrap_or_default())),
            Err(e) => ToolResult::error(e.message),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> OffsetDateTime {
        parse_time(s).unwrap()
    }

    /// What people see before they save is what the schedule would do, in its time zone.
    #[test]
    fn each_try_after_a_crash_waits_longer() {
        assert_eq!([1, 2, 3, 4, 40].map(|n| crash_pause(n).as_secs()), [0, 5, 10, 20, 320]);
    }

    #[test]
    fn a_time_that_is_not_saved_yet_can_be_looked_at() {
        let see = |when: &str, tz: &str| preview(&stewpot_protocol::SchedulePreviewParams { when: when.into(), time_zone: tz.into() });
        let next = see("cron:0 9 * * 1-5", "+05:30").unwrap().next;
        assert_eq!(next.len(), 5);
        assert!(next.iter().all(|n| n.contains("T03:30:00")), "{next:?}");
        assert!(next.windows(2).all(|w| t(&w[0]) < t(&w[1])), "{next:?}");
        assert_eq!(see("once:2000-01-01T00:00:00Z", "UTC").unwrap().next, Vec::<String>::new(), "that is over");
        assert!(see("cron:61 * * * *", "UTC").is_err() && see("every:9h", "Nowhere/Town").is_err());
        let every: Vec<_> = see("every:6h", "UTC").unwrap().next.iter().map(|n| t(n)).collect();
        assert!(every.len() == 5 && every.windows(2).all(|w| w[1] - w[0] == time::Duration::hours(6)), "{every:?}");
    }

    #[test]
    fn cron_basics() {
        let c = Cron::parse("*/15 9-17 * * mon-fri").unwrap();
        // Saturday 2026-12-26 → next is Monday 09:00.
        assert_eq!(c.next_after(t("2026-12-26T10:07:00Z"), &TimeZone::UTC), Some(t("2026-12-28T09:00:00Z")));
        // Thursday 10:07 → 10:15.
        assert_eq!(c.next_after(t("2026-12-24T10:07:00Z"), &TimeZone::UTC), Some(t("2026-12-24T10:15:00Z")));
        // Strictly after.
        assert_eq!(c.next_after(t("2026-12-24T10:15:00Z"), &TimeZone::UTC), Some(t("2026-12-24T10:30:00Z")));
        let daily = Cron::parse("@daily").unwrap();
        assert_eq!(daily.next_after(t("2026-12-24T10:07:00Z"), &TimeZone::UTC), Some(t("2026-12-25T00:00:00Z")));
        // Both day fields restricted: either matches (1st of month or a Sunday).
        let either = Cron::parse("0 0 1 * 0").unwrap();
        assert_eq!(either.next_after(t("2026-12-24T10:00:00Z"), &TimeZone::UTC), Some(t("2026-12-27T00:00:00Z")));
        // Time zone offset: 09:00 at +05:30 is 03:30 UTC.
        let tz = parse_tz("+05:30").unwrap();
        let nine = Cron::parse("0 9 * * *").unwrap();
        assert_eq!(nine.next_after(t("2026-12-24T00:00:00Z"), &tz), Some(t("2026-12-24T03:30:00Z")));
        // Feb 30 never happens.
        assert_eq!(Cron::parse("0 0 30 feb *").unwrap().next_after(t("2026-01-01T00:00:00Z"), &TimeZone::UTC), None);
        assert!(Cron::parse("60 * * * *").is_err());
        assert!(Cron::parse("* * *").is_err());
    }

    #[test]
    fn when_and_intervals() {
        let anchor = t("2026-12-24T00:00:00Z");
        let w = parse_when("every:15m").unwrap();
        assert_eq!(w.next_after(t("2026-12-24T00:20:00Z"), &TimeZone::UTC, anchor), Some(t("2026-12-24T00:30:00Z")));
        assert_eq!(w.next_after(t("2026-12-24T00:30:00Z"), &TimeZone::UTC, anchor), Some(t("2026-12-24T00:45:00Z")));
        assert_eq!(parse_when("every:90").unwrap(), When::Every(time::Duration::seconds(90)));
        let once = parse_when("once:2026-12-25T08:00:00Z").unwrap();
        assert_eq!(once.next_after(anchor, &TimeZone::UTC, anchor), Some(t("2026-12-25T08:00:00Z")));
        assert_eq!(once.next_after(t("2026-12-26T00:00:00Z"), &TimeZone::UTC, anchor), None);
        assert!(parse_when("weekly").is_err());
        assert!(parse_when("every:5x").is_err());
        assert_eq!(parse_tz("UTC-03:00").unwrap(), TimeZone::fixed(jiff::tz::offset(-3)));
        for bad in ["Europe/Atlantis", "../../etc/passwd", "/etc/localtime", "Europe/", "+24:00", "+1:99", "+x"] {
            assert!(parse_tz(bad).is_err(), "{bad}");
        }
    }

    fn fires(cron: &str, zone: &str, from: &str, n: usize) -> Vec<String> {
        let (c, tz) = (Cron::parse(cron).unwrap(), parse_tz(zone).unwrap());
        let mut at = t(from);
        (0..n).map(|_| { at = c.next_after(at, &tz).unwrap(); fmt_time(at) }).collect()
    }

    #[test]
    fn named_zones_keep_the_local_time_when_clocks_change() {
        // Berlin is at +1 until 29 March 2026 02:00, then at +2 until 25 October 03:00.
        assert_eq!(fires("0 9 * * *", "Europe/Berlin", "2026-03-27T12:00:00Z", 3), ["2026-03-28T08:00:00Z", "2026-03-29T07:00:00Z", "2026-03-30T07:00:00Z"]);
        assert_eq!(fires("0 9 * * *", "Europe/Berlin", "2026-10-24T00:00:00Z", 2), ["2026-10-24T07:00:00Z", "2026-10-25T08:00:00Z"]);
        // On the other side of the world, and in a zone with an offset of half an hour.
        assert_eq!(fires("0 9 * * *", "Australia/Sydney", "2026-10-02T23:30:00Z", 2), ["2026-10-03T22:00:00Z", "2026-10-04T22:00:00Z"]);
        assert_eq!(fires("0 9 * * *", "Asia/Kolkata", "2026-03-27T12:00:00Z", 1), ["2026-03-28T03:30:00Z"]);
    }

    #[test]
    fn a_skipped_time_runs_once_right_after() {
        // 02:30 does not exist on 29 March: it runs at 03:30, one real hour after 01:30.
        assert_eq!(fires("30 2 * * *", "Europe/Berlin", "2026-03-28T12:00:00Z", 2), ["2026-03-29T01:30:00Z", "2026-03-30T00:30:00Z"]);
        // Two times that fall together run once, and the order stays right.
        assert_eq!(fires("30 2,3 * * *", "Europe/Berlin", "2026-03-28T12:00:00Z", 2), ["2026-03-29T01:30:00Z", "2026-03-30T00:30:00Z"]);
        assert_eq!(fires("0,45 2,3 29 3 *", "Europe/Berlin", "2026-03-28T12:00:00Z", 2), ["2026-03-29T01:00:00Z", "2026-03-29T01:45:00Z"]);
    }

    #[test]
    fn a_repeated_hour_runs_certain_times_once_and_every_hour_twice() {
        // On 25 October 02:30 comes at 00:30 and again at 01:30 UTC.
        assert_eq!(fires("30 2 * * *", "Europe/Berlin", "2026-10-24T12:00:00Z", 2), ["2026-10-25T00:30:00Z", "2026-10-26T01:30:00Z"]);
        // Asked in the middle of the second pass.
        assert_eq!(fires("45 2 * * *", "Europe/Berlin", "2026-10-25T01:15:00Z", 1), ["2026-10-26T01:45:00Z"]);
        assert_eq!(fires("30 * * * *", "Europe/Berlin", "2026-10-24T23:45:00Z", 3), ["2026-10-25T00:30:00Z", "2026-10-25T01:30:00Z", "2026-10-25T02:30:00Z"]);
        assert_eq!(fires("30 * * * *", "Europe/Berlin", "2026-03-29T00:15:00Z", 2), ["2026-03-29T00:30:00Z", "2026-03-29T01:30:00Z"]);
        assert_eq!(fires("*/30 * * * *", "Australia/Lord_Howe", "2026-04-04T14:15:00Z", 4), ["2026-04-04T14:30:00Z", "2026-04-04T15:00:00Z", "2026-04-04T15:30:00Z", "2026-04-04T16:00:00Z"]);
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

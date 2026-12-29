//! Telemetry export: OTLP over HTTP as JSON or protobuf, using OpenTelemetry's conventions for generative AI
//! (TEL-1 to TEL-4, TEL-6), with the audit trail as log records (TEL-12).
//!
//! Off until the user names a collector with `stewpot telemetry send-to`, or the administrator does in
//! their file. Then it cannot be turned off, and both get their own copy (TEL-10). The settings are `[telemetry]`
//! in `config.toml` and the values of headers are in the `auth` folder, both out of reach of every tool. Neither a project nor the environment can turn
//! this on: `OTEL_EXPORTER_OTLP_ENDPOINT` is often set for other programs.
//!
//! An agent only ever adds to a list in memory. One task sends the list; when the collector is slow
//! or gone the list fills up and what is new is dropped. Prompts, answers, tool input and output
//! leave only with `include_content`, and then with known secrets taken out.
//!
//! Specifications: <https://opentelemetry.io/docs/specs/otlp/> and
//! <https://github.com/open-telemetry/semantic-conventions-genai>.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use reqwest::header::{HeaderName, HeaderValue};
use serde_json::{json, Map, Value};
use stewpot_core::programs::Asker;
use stewpot_core::interfaces::{CallPurpose, ModelCall, TelemetrySink};
use stewpot_core::secrets::{redact, SecretsBroker};
use stewpot_core::admin::{Admin, Place};
use stewpot_core::config::{Encoding, Signal, TelemetryToml};
use stewpot_core::user_config::Telemetry;
use stewpot_net::{cause, guarded};
use stewpot_protocol::guardrails::GuardOutcome;
use stewpot_protocol::{ApprovalDecision, Change, DecisionKind, DecisionSource, Event, EventKind, SessionId, StopReason, ToolOutcome};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use tokio::sync::Notify;

use crate::webhook::retry_after;

/// How often spans are sent, and metrics.
const SPANS_EVERY: Duration = Duration::from_secs(5);
const METRICS_EVERY: Duration = Duration::from_secs(60);
/// How long a collector has to answer.
const TIMEOUT: Duration = Duration::from_secs(10);
/// How long the end of the program waits for the last ones.
const LAST_WAIT: Duration = Duration::from_secs(2);
const TRIES: u32 = 4;
const MAX_WAIT: Duration = Duration::from_secs(30);
/// Spans in one request, and spans kept.
const BATCH: usize = 256;
const KEPT: usize = 2048;
/// Turns, calls and links of sessions remembered, and different sets of metric attributes.
const OPEN: usize = 4096;
const SERIES: usize = 2000;
/// Longest text of a prompt, answer, input or output, in bytes.
const MAX_TEXT: usize = 16 * 1024;

const SECONDS: &[f64] = &[0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0];
const LONG_SECONDS: &[f64] =
    &[0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0, 7200.0, 21600.0, 43200.0, 86400.0];
const COUNTS: &[f64] = &[1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0];

/// Where telemetry goes.
#[derive(Clone)]
pub struct OtlpSettings {
    /// Base address of the collector; `/v1/traces` and `/v1/metrics` are added.
    pub endpoint: String,
    /// The plugin whose program gets it instead, as `PLUGIN.NAME`.
    pub plugin: Option<String>,
    /// The address may be on this computer or a private network.
    pub allow_internal: bool,
    /// Also send prompts, answers, and tool input and output.
    pub include_content: bool,
    /// Headers for the collector, such as a key.
    pub headers: BTreeMap<String, String>,
    /// Said about everything.
    pub labels: BTreeMap<String, String>,
    /// What is sent.
    pub signals: Vec<Signal>,
    /// How it is written.
    pub encoding: Encoding,
    /// The administrator set this.
    pub managed: bool,
}

/// What is sent when nobody says otherwise.
pub const USUAL: [Signal; 2] = [Signal::Traces, Signal::Metrics];

/// Names of what is sent, for people.
pub fn names(s: &[Signal]) -> String {
    let one = |s: &Signal| match s {
        Signal::Traces => "traces",
        Signal::Metrics => "metrics",
        Signal::Logs => "the audit log",
    };
    s.iter().map(one).collect::<Vec<_>>().join(", ")
}

impl OtlpSettings {
    fn of(t: Telemetry, managed: bool) -> Option<Self> {
        let s = t.set;
        Some(OtlpSettings {
            endpoint: match &s.plugin {
                Some(_) => String::new(),
                None => s.endpoint?,
            },
            plugin: s.plugin,
            allow_internal: s.allow_internal,
            include_content: s.include_content,
            headers: t.values,
            labels: s.labels,
            signals: s.signals.unwrap_or(USUAL.into()),
            encoding: s.encoding.unwrap_or_default(),
            managed,
        })
    }

    /// Everything that is to be sent from this computer: what the administrator set, and what the
    /// user did. The same address gets it once.
    pub fn all(data_dir: &Path, admin: &Admin, place: &Place) -> std::io::Result<Vec<Self>> {
        let theirs = Telemetry::administrators(admin, place).map_err(std::io::Error::other)?.and_then(|t| Self::of(t, true));
        let same = |a: &Self| theirs.as_ref().is_some_and(|t| t.endpoint.trim_end_matches('/') == a.endpoint.trim_end_matches('/'));
        let own = Self::load(data_dir, admin)?.filter(|o| !same(o));
        Ok(theirs.into_iter().chain(own).collect())
    }

    /// What the user set, if anything.
    pub fn load(data_dir: &Path, admin: &Admin) -> std::io::Result<Option<Self>> {
        Ok(Telemetry::load(data_dir, admin)?.and_then(|t| Self::of(t, false)))
    }

    /// Keep it in the user's config.
    pub fn save(&self, data_dir: &Path, admin: &Admin) -> std::io::Result<()> {
        let set = TelemetryToml { endpoint: self.plugin.is_none().then(|| self.endpoint.clone()), plugin: self.plugin.clone(), allow_internal: self.allow_internal, include_content: self.include_content, signals: (self.signals != USUAL).then(|| self.signals.clone()), encoding: (self.encoding != Encoding::Json).then_some(self.encoding), ..Default::default() };
        Telemetry { set, values: self.headers.clone() }.save(data_dir, admin)
    }

    /// Forget it. True when there was something to forget.
    pub fn forget(data_dir: &Path, admin: &Admin) -> std::io::Result<bool> {
        Telemetry::forget(data_dir, admin)
    }

    /// The host, for showing. The rest of the address can hold a password.
    pub fn host(&self) -> String {
        if let Some(p) = &self.plugin {
            return format!("the plugin {p}");
        }
        reqwest::Url::parse(&self.endpoint).ok().and_then(|u| Some(format!("{}{}", u.host_str()?, u.port().map(|p| format!(":{p}")).unwrap_or_default()))).unwrap_or_default()
    }

    /// Send an empty request, to see whether the collector takes it. `programs`: for a plugin.
    pub async fn check(&self, programs: Option<&Asker>) -> Result<(), String> {
        for (name, value) in &self.headers {
            header(name, value)?;
        }
        post(self, programs, *self.signals.first().unwrap_or(&Signal::Traces), None).await.map_err(|e| e.why)
    }
}

fn header(name: &str, value: &str) -> Result<(HeaderName, HeaderValue), String> {
    let n: HeaderName = name.parse().map_err(|_| format!("{name:?} is not a header name"))?;
    if ["host", "content-length", "content-type", "transfer-encoding", "connection"].contains(&n.as_str()) {
        return Err(format!("the header {n} cannot be set"));
    }
    let mut v: HeaderValue = value.parse().map_err(|_| format!("the value for {n} cannot be sent"))?;
    v.set_sensitive(true);
    Ok((n, v))
}

struct Refusal {
    why: String,
    /// Whether to try again, and how long the collector wants us to wait.
    retry: bool,
    after: Option<Duration>,
}

/// `body`: the resource, and the list of what is sent. Without it, an empty request.
async fn post(to: &OtlpSettings, programs: Option<&Asker>, signal: Signal, body: Option<(&Value, Vec<Value>)>) -> Result<(), Refusal> {
    let (path, outer, inner, items) = match signal {
        Signal::Traces => ("traces", "resourceSpans", "scopeSpans", "spans"),
        Signal::Metrics => ("metrics", "resourceMetrics", "scopeMetrics", "metrics"),
        Signal::Logs => ("logs", "resourceLogs", "scopeLogs", "logRecords"),
    };
    let real = body.is_some().then_some((signal, to.include_content));
    let body = match body {
        Some((resource, list)) => json!({outer: [{"resource": resource, inner: [{"scope": {"name": "stewpot", "version": env!("CARGO_PKG_VERSION")}, items: list}]}]}),
        None => json!({outer: []}),
    };
    if let Some(p) = &to.plugin {
        let programs = programs.ok_or_else(|| Refusal { why: "Stewpot is not ready yet".into(), retry: true, after: None })?;
        let input = json!({"signal": path, "body": body});
        return programs.telemetry(&crate::current_user(), p, input, TIMEOUT, real).await.map_err(|(why, retry)| Refusal { why, retry, after: None });
    }
    let (kind, body) = match to.encoding {
        Encoding::Json => ("application/json", body.to_string().into_bytes()),
        Encoding::Protobuf => ("application/x-protobuf", crate::protobuf::request(&body)),
    };
    let never = |why: String| Refusal { why, retry: false, after: None };
    let (mut url, client) = guarded(&to.endpoint, to.allow_internal, TIMEOUT).map_err(never)?;
    url.path_segments_mut().map_err(|()| never("that is not a web address".into()))?.pop_if_empty().extend(["v1", path]);
    let mut req = client.post(url).header("content-type", kind).body(body);
    for (name, value) in &to.headers {
        let (n, v) = header(name, value).map_err(never)?;
        req = req.header(n, v);
    }
    let answer = req.send().await.map_err(|e| Refusal {
        why: if e.is_timeout() { "the collector did not answer in time".into() } else { cause(&e.without_url()) },
        retry: true,
        after: None,
    })?;
    let status = answer.status().as_u16();
    match status {
        200..=299 => Ok(()),
        // The only ones OTLP allows to try again.
        429 | 502 | 503 | 504 => {
            let after = answer.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| retry_after(v, OffsetDateTime::now_utc()));
            Err(Refusal { why: format!("the collector answered {status}"), retry: true, after })
        }
        300..=399 => Err(never(format!("the collector answered {status} and wants telemetry sent elsewhere, which is not followed"))),
        _ => Err(never(format!("the collector answered {status}"))),
    }
}

/// A random `traceId` or `spanId` in hex.
fn id<const N: usize>() -> String {
    rand::random::<[u8; 16]>()[..N].iter().map(|b| format!("{b:02x}")).collect()
}

fn nanos(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

fn event_time(e: &Event) -> u64 {
    OffsetDateTime::parse(&e.ts, &Rfc3339).ok().and_then(|t| u64::try_from(t.unix_timestamp_nanos()).ok()).unwrap_or_else(|| nanos(SystemTime::now()))
}

/// A value as OTLP's `AnyValue`. 64-bit numbers are strings in its JSON form.
fn any(v: &Value) -> Value {
    match v {
        Value::Null => json!({}),
        Value::Bool(b) => json!({"boolValue": b}),
        Value::Number(n) => match n.as_i64() {
            Some(i) => json!({"intValue": i.to_string()}),
            None => json!({"doubleValue": n.as_f64()}),
        },
        Value::String(s) => json!({"stringValue": s}),
        Value::Array(a) => json!({"arrayValue": {"values": a.iter().map(any).collect::<Vec<_>>()}}),
        Value::Object(m) => json!({"kvlistValue": {"values": attributes(m)}}),
    }
}

fn attributes(m: &Map<String, Value>) -> Vec<Value> {
    m.iter().map(|(k, v)| json!({"key": k, "value": any(v)})).collect()
}

/// Attributes without the ones that are not known.
fn known(v: Value) -> Map<String, Value> {
    let Value::Object(m) = v else { return Map::new() };
    m.into_iter().filter(|(_, v)| !v.is_null()).collect()
}

enum Kind {
    Internal = 1,
    Client = 3,
}

/// The one inference or turn or call that is under way.
struct Turn {
    trace: String,
    span: String,
    parent: Option<String>,
    start: u64,
    model: String,
    agent: Option<String>,
    input: Option<Value>,
    input_tokens: u64,
    output_tokens: u64,
    model_calls: u64,
    tool_calls: u64,
    finish: Option<&'static str>,
    error: Option<&'static str>,
}

struct Call {
    turn: String,
    /// The next policy decision is measured from here.
    since: u64,
    /// The name, once it is certain that there is such a tool: until then it is the model's text.
    tool: Option<String>,
    span: String,
    started: Option<u64>,
    input: Option<Value>,
    in_review: bool,
}

/// Who a session belongs to, and for a subagent the span that started it.
#[derive(Clone, Default)]
struct About {
    agent: Option<String>,
    model: String,
    under: Option<(String, String)>,
}

enum Points {
    /// A sum, and whether it counts whole things.
    Sum(BTreeMap<String, (Value, f64)>, bool),
    Histogram(BTreeMap<String, (Value, Vec<u64>, f64)>, &'static [f64]),
}

struct Metric {
    unit: &'static str,
    points: Points,
}

#[derive(Default)]
struct State {
    sessions: HashMap<SessionId, About>,
    turns: HashMap<(SessionId, String), Turn>,
    calls: HashMap<(SessionId, String), Call>,
    /// Spans, and what of the audit trail is to be sent.
    waiting: Vec<Value>,
    audit: Vec<Value>,
    dropped: u64,
    metrics: BTreeMap<&'static str, Metric>,
    series: usize,
}

impl State {
    fn queue(&mut self, s: Signal) -> &mut Vec<Value> {
        if s == Signal::Logs { &mut self.audit } else { &mut self.waiting }
    }

    fn span(&mut self, s: Span<'_>) {
        if self.waiting.len() >= KEPT {
            self.dropped += 1;
            return;
        }
        let mut span = json!({
            "traceId": s.trace, "spanId": s.id, "name": s.name, "kind": s.kind as u8, "flags": 1,
            "startTimeUnixNano": s.start.min(s.end).to_string(), "endTimeUnixNano": s.end.to_string(),
            "attributes": attributes(&s.attributes),
        });
        if let Some(p) = s.parent {
            span["parentSpanId"] = json!(p);
        }
        if s.failed {
            span["status"] = json!({"code": 2});
        }
        self.waiting.push(span);
    }

    fn metric(&mut self, name: &'static str, unit: &'static str, empty: Points, attrs: Value, value: f64) {
        let attrs = Value::Object(known(attrs));
        let key = attrs.to_string();
        let full = self.series >= SERIES;
        let m = self.metrics.entry(name).or_insert(Metric { unit, points: empty });
        let new = match &mut m.points {
            Points::Sum(p, _) => {
                let new = !p.contains_key(&key);
                if new && full {
                    return;
                }
                p.entry(key).or_insert((attrs, 0.0)).1 += value;
                new
            }
            Points::Histogram(p, bounds) => {
                let new = !p.contains_key(&key);
                if new && full {
                    return;
                }
                let (_, buckets, sum) = p.entry(key).or_insert_with(|| (attrs, vec![0; bounds.len() + 1], 0.0));
                buckets[bounds.iter().position(|b| value <= *b).unwrap_or(bounds.len())] += 1;
                *sum += value;
                new
            }
        };
        self.series += usize::from(new);
    }

    fn count(&mut self, name: &'static str, unit: &'static str, attrs: Value, by: u64) {
        self.metric(name, unit, Points::Sum(BTreeMap::new(), true), attrs, by as f64);
    }

    fn spread(&mut self, name: &'static str, unit: &'static str, bounds: &'static [f64], attrs: Value, value: f64) {
        self.metric(name, unit, Points::Histogram(BTreeMap::new(), bounds), attrs, value);
    }
}

struct Span<'a> {
    trace: &'a str,
    id: String,
    parent: Option<&'a str>,
    name: String,
    kind: Kind,
    start: u64,
    end: u64,
    attributes: Map<String, Value>,
    failed: bool,
}

fn seconds(from: u64, to: u64) -> f64 {
    Duration::from_nanos(to.saturating_sub(from)).as_secs_f64()
}

fn finish_reason(r: StopReason) -> &'static str {
    match r {
        StopReason::EndTurn | StopReason::StopSequence => "stop",
        StopReason::ToolUse => "tool_call",
        StopReason::MaxTokens => "length",
        StopReason::Refusal => "content_filter",
        StopReason::Other => "other",
    }
}

fn outcome_name(o: ToolOutcome) -> &'static str {
    match o {
        ToolOutcome::Ok => "ok",
        ToolOutcome::Error => "error",
        ToolOutcome::Timeout => "timeout",
        ToolOutcome::Rejected => "rejected",
        ToolOutcome::Cancelled => "cancelled",
        ToolOutcome::Unknown => "unknown",
        ToolOutcome::Task => "task",
    }
}

/// Sends spans and metrics to the user's collector.
pub struct Otlp {
    /// For a plugin. Set once the engine is there.
    programs: std::sync::OnceLock<Asker>,
    to: OtlpSettings,
    secrets: Arc<dyn SecretsBroker>,
    /// More to take out of content: keys that no tool may ask the broker for.
    hidden: Vec<String>,
    state: Mutex<State>,
    wake: Notify,
    /// Held while something is sent, so that nothing is sent twice.
    sending: tokio::sync::Mutex<()>,
    resource: Value,
    since: u64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Otlp {
    fn new(to: OtlpSettings, secrets: Arc<dyn SecretsBroker>, hidden: Vec<String>) -> Self {
        let mut about = known(json!({
            "service.name": "stewpot",
            "service.version": env!("CARGO_PKG_VERSION"),
            "service.instance.id": id::<16>(),
        }));
        about.extend(to.labels.iter().map(|(k, v)| (k.clone(), json!(v))));
        let resource = json!({"attributes": attributes(&about)});
        Otlp { to, secrets, hidden, state: Mutex::default(), wake: Notify::new(), sending: Default::default(), resource, since: nanos(SystemTime::now()), programs: Default::default() }
    }

    /// Start sending. Content loses the secrets the broker knows, those in `hidden` and the
    /// collector's own headers. Needs a Tokio runtime; ends when the last handle is dropped.
    pub fn start(to: OtlpSettings, secrets: Arc<dyn SecretsBroker>, mut hidden: Vec<String>) -> Arc<Self> {
        for v in to.headers.values() {
            hidden.push(v.clone());
            hidden.extend(v.split_whitespace().last().map(String::from));
        }
        let me = Arc::new(Self::new(to, secrets, hidden));
        let weak = Arc::downgrade(&me);
        tokio::spawn(async move {
            let mut metrics_at = tokio::time::Instant::now() + METRICS_EVERY;
            let mut tries = 0;
            let mut healthy = true;
            let mut wait = SPANS_EVERY;
            loop {
                let Some(me) = weak.upgrade() else { return };
                // Early only when much is waiting, and never while the collector asks for time.
                let early = async {
                    if tries == 0 { me.wake.notified().await } else { std::future::pending().await }
                };
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = early => {}
                }
                wait = SPANS_EVERY;
                // A collector that takes one kind and not the other still gets that one.
                let mut result = Ok(());
                for signal in [Signal::Logs, Signal::Traces] {
                    if let Err(e) = me.send_waiting(signal).await {
                        if !e.retry || tries + 1 >= TRIES {
                            me.give_up_batch(signal);
                        }
                        result = Err(e);
                    }
                }
                if result.is_ok() && tokio::time::Instant::now() >= metrics_at {
                    metrics_at = tokio::time::Instant::now() + METRICS_EVERY;
                    // Totals only grow, so the next ones make up for these.
                    if let Err(e) = me.send_metrics().await {
                        tracing::warn!("metrics are not arriving: {}", e.why);
                    }
                }
                match result {
                    Ok(()) => {
                        (tries, healthy) = (0, true);
                        let lost = std::mem::take(&mut lock(&me.state).dropped);
                        if lost > 0 {
                            tracing::warn!("{lost} telemetry spans or audit records were left out, because too many were waiting or the collector did not take them");
                        }
                    }
                    Err(e) => {
                        if healthy {
                            tracing::warn!("telemetry is not arriving: {}", e.why);
                        }
                        healthy = false;
                        tries += 1;
                        if e.retry && tries < TRIES {
                            let jitter = Duration::from_millis(u64::from(rand::random::<u8>()) * 4);
                            wait = e.after.unwrap_or(Duration::from_secs(1 << tries) + jitter).min(MAX_WAIT);
                        } else {
                            tries = 0;
                        }
                    }
                }
            }
        });
        me
    }

    fn give_up_batch(&self, signal: Signal) {
        let mut st = lock(&self.state);
        let q = st.queue(signal);
        let n = q.len().min(BATCH);
        q.drain(..n);
        st.dropped += n as u64;
    }

    fn wants(&self, s: Signal) -> bool {
        self.to.signals.contains(&s)
    }

    /// What waits of spans or of the audit trail.
    async fn send_waiting(&self, signal: Signal) -> Result<(), Refusal> {
        let _one = self.sending.lock().await;
        loop {
            let batch: Vec<Value> = lock(&self.state).queue(signal).iter().take(BATCH).cloned().collect();
            if batch.is_empty() {
                return Ok(());
            }
            let n = batch.len();
            post(&self.to, self.programs.get(), signal, Some((&self.resource, batch))).await?;
            // New ones are added at the end, so these are still the first.
            lock(&self.state).queue(signal).drain(..n);
        }
    }

    async fn send_metrics(&self) -> Result<(), Refusal> {
        if !self.wants(Signal::Metrics) {
            return Ok(());
        }
        let _one = self.sending.lock().await;
        let (start, now) = (self.since.to_string(), nanos(SystemTime::now()).to_string());
        let list: Vec<Value> = lock(&self.state)
            .metrics
            .iter()
            .map(|(name, m)| {
                let point = |attrs: &Value| json!({"attributes": attributes(attrs.as_object().unwrap_or(&Map::new())), "startTimeUnixNano": start, "timeUnixNano": now});
                let mut out = json!({"name": name, "unit": m.unit});
                match &m.points {
                    Points::Sum(p, whole) => {
                        let points: Vec<Value> = p
                            .values()
                            .map(|(attrs, v)| {
                                let mut d = point(attrs);
                                if *whole { d["asInt"] = json!((*v as u64).to_string()) } else { d["asDouble"] = json!(v) }
                                d
                            })
                            .collect();
                        out["sum"] = json!({"aggregationTemporality": 2, "isMonotonic": true, "dataPoints": points});
                    }
                    Points::Histogram(p, bounds) => {
                        let points: Vec<Value> = p
                            .values()
                            .map(|(attrs, buckets, sum)| {
                                let mut d = point(attrs);
                                d["count"] = json!(buckets.iter().sum::<u64>().to_string());
                                d["sum"] = json!(sum);
                                d["bucketCounts"] = json!(buckets.iter().map(u64::to_string).collect::<Vec<_>>());
                                d["explicitBounds"] = json!(bounds);
                                d
                            })
                            .collect();
                        out["histogram"] = json!({"aggregationTemporality": 2, "dataPoints": points});
                    }
                }
                out
            })
            .collect();
        if list.is_empty() {
            return Ok(());
        }
        post(&self.to, self.programs.get(), Signal::Metrics, Some((&self.resource, list))).await
    }

    /// What the audit trail has of an event: who did what, by which rule. Reasons, names of files,
    /// hosts and what was loaded are content.
    fn audit(&self, st: &mut State, e: &Event) {
        let mut why = None;
        let (warn, a) = match &e.kind {
            EventKind::SessionStarted { agent, model, mode, sandbox, resumed, flags, .. } => (*mode == stewpot_protocol::Mode::Dangerous || sandbox == "none", json!({
                "gen_ai.agent.name": agent, "gen_ai.request.model": model, "stewpot.policy.mode": mode, "stewpot.sandbox": sandbox, "stewpot.session.resumed": resumed,
                // Those of plugins name what was loaded, which is content.
                "stewpot.flags": flags.iter().filter(|f| f.enabled && !f.name.starts_with(stewpot_protocol::flags::PLUGIN)).map(|f| &f.name).collect::<Vec<_>>(),
            })),
            EventKind::SessionClosed {} => (false, json!({})),
            EventKind::PolicyDecided { tool, decision, source, rule, reason, mode, effect, dangerous } => {
                why = Some(json!(reason));
                (*dangerous || *decision == DecisionKind::Rejected, json!({
                    "gen_ai.tool.name": tool, "stewpot.policy.decision": decision, "stewpot.policy.source": source, "stewpot.policy.rule": rule,
                    "stewpot.policy.mode": mode, "stewpot.policy.effect": effect,
                }))
            }
            EventKind::ApprovalRequested { request_id, tool, reason, .. } => {
                why = Some(json!(reason));
                (false, json!({"gen_ai.tool.name": tool, "stewpot.approval.id": request_id}))
            }
            EventKind::ApprovalResolved { request_id, decision, timed_out, by, reason } => {
                why = reason.as_ref().map(|r| json!(r));
                (false, json!({"stewpot.approval.id": request_id, "stewpot.approval.decision": decision, "stewpot.approval.timed_out": timed_out, "stewpot.approval.by": if by.is_some() { "lead" } else { "user" }}))
            }
            EventKind::ModeChanged { from, to, origin } => (*to == stewpot_protocol::Mode::Dangerous, json!({"stewpot.mode.from": from, "stewpot.mode.to": to, "stewpot.origin": origin})),
            EventKind::ConfigChanged { what, origin } => {
                why = Some(json!(what));
                (false, json!({"stewpot.origin": origin}))
            }
            EventKind::ConfigLoaded { server: Some(c), .. } => {
                why = c.reason.as_ref().map(|r| json!(r));
                let ended = c.state == stewpot_protocol::ServerChangeState::Ended;
                (ended, json!({"stewpot.mcp.server": c.name, "stewpot.mcp.state": c.state, "stewpot.mcp.restarting": ended.then_some(c.restarting)}))
            }
            EventKind::ConfigLoaded { items, skipped, .. } => {
                why = Some(json!({"loaded": items, "left_out": skipped}));
                (false, json!({"stewpot.config.loaded": items.len(), "stewpot.config.left_out": skipped.len()}))
            }
            EventKind::CredentialUsed { name, method, host, path } => {
                why = Some(json!(format!("{method} {host}{path}")));
                (false, json!({"stewpot.credential.name": name}))
            }
            EventKind::NetworkRefused { host, rule } => {
                // The setting can hold a host as well.
                why = Some(json!(format!("{host} ({rule})")));
                (true, json!({"stewpot.network.rule": rule.split(' ').next()}))
            }
            EventKind::ContextUntrusted { after_untrusted, .. } => (false, json!({"stewpot.after_untrusted": after_untrusted})),
            // One that found nothing is no decision about anything.
            EventKind::GuardrailChecked { at, tool, results, .. } if results.iter().any(|r| r.outcome != GuardOutcome::Passed) => {
                let hit: Vec<_> = results.iter().filter(|r| r.outcome != GuardOutcome::Passed).collect();
                why = Some(json!(hit.iter().filter_map(|r| r.why.as_ref().map(|w| format!("{}: {w}", r.name))).collect::<Vec<_>>()));
                (hit.iter().any(|r| matches!(r.outcome, GuardOutcome::Refused | GuardOutcome::Failed)), json!({
                    "stewpot.guardrail.at": at, "gen_ai.tool.name": tool, "stewpot.guardrail.name": hit.iter().map(|r| &r.name).collect::<Vec<_>>(),
                    "stewpot.guardrail.outcome": hit.iter().map(|r| r.outcome).collect::<Vec<_>>(),
                }))
            }
            EventKind::SensitiveFound { found } => (false, json!({
                "stewpot.sensitive.form": found.iter().map(|f| &f.form).collect::<Vec<_>>(), "stewpot.sensitive.action": found.iter().map(|f| f.action).collect::<Vec<_>>(),
                "stewpot.sensitive.count": found.iter().map(|f| f.count).sum::<u32>(),
            })),
            _ => return,
        };
        if st.audit.len() >= KEPT {
            st.dropped += 1;
            return;
        }
        let mut a = known(a);
        // Which program of somebody else, or agent elsewhere, did or asked for it. What it says is content.
        let model = match &e.kind {
            EventKind::SessionStarted { model, .. } => Some(model),
            _ => st.sessions.get(&e.session_id).map(|s| &s.model),
        };
        if let Some(name) = model.and_then(|m| stewpot_core::external_agents::name_in(m)) {
            a.insert("stewpot.external.agent".into(), json!(name));
        }
        a.insert("gen_ai.conversation.id".into(), json!(e.session_id));
        // Where to find it in the log of the session, which has all of it and its hash.
        a.insert("stewpot.event.seq".into(), json!(e.seq));
        for (k, v) in [("gen_ai.tool.call.id", &e.call_id), ("stewpot.client.id", &e.client_id), ("stewpot.cause", &e.cause)] {
            if let Some(v) = v {
                a.insert(k.into(), json!(v));
            }
        }
        if let Some(w) = why.and_then(|w| self.content(|| w)) {
            a.insert("stewpot.detail".into(), w);
        }
        let mut r = json!({
            "timeUnixNano": event_time(e).to_string(), "observedTimeUnixNano": nanos(SystemTime::now()).to_string(),
            "severityNumber": if warn { 13 } else { 9 }, "severityText": if warn { "WARN" } else { "INFO" },
            "eventName": format!("stewpot.{}", e.kind.type_name()), "attributes": attributes(&a),
        });
        let turn = e.turn_id.as_ref().and_then(|t| st.turns.get(&(e.session_id.clone(), t.clone())));
        if let Some(t) = turn.filter(|_| self.wants(Signal::Traces)) {
            let call = e.call_id.as_ref().and_then(|c| st.calls.get(&(e.session_id.clone(), c.clone())));
            r["traceId"] = json!(t.trace);
            r["spanId"] = json!(call.map_or(&t.span, |c| &c.span));
            r["flags"] = json!(1);
        }
        st.audit.push(r);
    }

    /// A change outside of any session. Folders, hosts and programs are content, like in events, and so is
    /// the name of the user. The rest says which one it was and how much it can do.
    fn change_record(&self, c: &Change) -> Value {
        let can = &c.capabilities;
        let mut a = known(json!({
            "stewpot.change.by": c.by, "stewpot.change.name": c.name, "stewpot.change.version": c.version, "stewpot.change.hash": c.hash,
            "stewpot.capabilities.effect": can.effect, "stewpot.capabilities.exec": can.exec.len(), "stewpot.capabilities.network": can.network.len(),
            "stewpot.capabilities.fs_read": can.fs_read.len(), "stewpot.capabilities.fs_write": can.fs_write.len(),
        }));
        if let Some(d) = self.content(|| json!({"user": c.user, "source": c.source, "capabilities": can})) {
            a.insert("stewpot.detail".into(), d);
        }
        let at = OffsetDateTime::parse(&c.ts, &Rfc3339).map_or_else(|_| SystemTime::now(), SystemTime::from);
        let word = |v: Value| v.as_str().unwrap_or_default().to_string();
        json!({
            "timeUnixNano": nanos(at).to_string(), "observedTimeUnixNano": nanos(SystemTime::now()).to_string(), "severityNumber": 9, "severityText": "INFO",
            "eventName": format!("stewpot.{}.{}", word(json!(c.kind)), word(json!(c.action))), "attributes": attributes(&a),
        })
    }

    /// Text or a tree of it, only if the user wants content sent. Secrets go before anything is cut,
    /// so that none is cut in half and missed.
    fn content(&self, v: impl FnOnce() -> Value) -> Option<Value> {
        self.to.include_content.then(|| clean(v(), &[self.secrets.known_values(), self.hidden.clone()].concat()))
    }
}

/// The traces of stored events as one OTLP request in JSON, for a person to keep or to open in another
/// program. Nothing is sent. It holds what is sent without `include_content`: no prompts, answers or
/// what tools read and write.
pub fn trace(events: &[Event]) -> Value {
    let to = OtlpSettings { endpoint: String::new(), plugin: None, allow_internal: false, include_content: false, headers: BTreeMap::new(), labels: BTreeMap::new(), signals: vec![Signal::Traces], encoding: Encoding::Json, managed: false };
    // Nobody has to be asked for secrets, because nothing that could hold one is in it.
    let o = Otlp::new(to, Arc::new(stewpot_core::secrets::EnvSecrets::new()), vec![]);
    let mut spans = vec![];
    for e in events {
        if let EventKind::UsageUpdated { call, model_call: Some(c), .. } = &e.kind {
            let Ok(started) = OffsetDateTime::parse(&c.started, &Rfc3339) else { continue };
            o.model_call(&ModelCall {
                session_id: &e.session_id, turn_id: e.turn_id.as_deref(), purpose: c.purpose, provider: &c.provider, model: &c.model,
                started: started.into(), took: Duration::from_millis(c.duration_ms), first_chunk: None, usage: Some(*call), stop_reason: None, answered_by: None, error: None,
            });
        }
        o.record(e);
        spans.append(&mut lock(&o.state).waiting);
    }
    json!({"resourceSpans": [{"resource": o.resource, "scopeSpans": [{"scope": {"name": "stewpot", "version": env!("CARGO_PKG_VERSION")}, "spans": spans}]}]})
}

fn clean(v: Value, secrets: &[String]) -> Value {
    match v {
        Value::String(s) => {
            let mut s = redact(&s, secrets);
            if s.len() > MAX_TEXT {
                let end = (0..=MAX_TEXT).rev().find(|i| s.is_char_boundary(*i)).unwrap_or(0);
                s.truncate(end);
                s.push_str(" [cut]");
            }
            Value::String(s)
        }
        Value::Array(a) => a.into_iter().map(|v| clean(v, secrets)).collect(),
        Value::Object(m) => m.into_iter().map(|(k, v)| (redact(&k, secrets), clean(v, secrets))).collect(),
        other => other,
    }
}

#[async_trait]
impl TelemetrySink for Otlp {
    fn started(&self, programs: Asker) {
        let _ = self.programs.set(programs);
    }

    fn record(&self, e: &Event) {
        let at = event_time(e);
        let sid = &e.session_id;
        let turn_key = || (sid.clone(), e.turn_id.clone().unwrap_or_default());
        let call_key = || (sid.clone(), e.call_id.clone().unwrap_or_default());
        let mut guard = lock(&self.state);
        let st = &mut *guard;
        if self.wants(Signal::Logs) {
            self.audit(st, e);
        }
        match &e.kind {
            EventKind::SessionStarted { agent, model, .. } => {
                if st.sessions.len() >= OPEN {
                    return;
                }
                let s = st.sessions.entry(sid.clone()).or_default();
                s.model = model.clone();
                if agent.is_some() {
                    s.agent = agent.clone();
                }
            }
            EventKind::SubagentStarted { subagent, name, .. } => {
                let under = st.turns.get(&turn_key()).map(|t| (t.trace.clone(), st.calls.get(&call_key()).map_or(&t.span, |c| &c.span).clone()));
                let s = st.sessions.entry(subagent.clone()).or_default();
                s.agent = Some(name.clone());
                s.under = under;
            }
            EventKind::TurnStarted { text, .. } => {
                if st.turns.len() >= OPEN {
                    return;
                }
                let about = st.sessions.get(sid).cloned().unwrap_or_default();
                let (trace, parent) = about.under.map_or_else(|| (id::<16>(), None), |(t, p)| (t, Some(p)));
                let input = self.content(|| json!([{"role": "user", "parts": [{"type": "text", "content": text}]}]));
                let turn = Turn {
                    trace, span: id::<8>(), parent, start: at, model: about.model, agent: about.agent, input,
                    input_tokens: 0, output_tokens: 0, model_calls: 0, tool_calls: 0, finish: None, error: None,
                };
                st.turns.insert(turn_key(), turn);
            }
            EventKind::TurnFinished { reason, result, .. } => {
                let key = turn_key();
                st.calls.retain(|(s, _), c| !(*s == key.0 && c.turn == key.1));
                let Some(t) = st.turns.remove(&key) else { return };
                let error = match reason.as_str() {
                    "error" => Some(t.error.unwrap_or("error")),
                    "stuck" => Some("stuck"),
                    "budget" => Some("budget"),
                    _ => None,
                };
                let finish = t.finish.unwrap_or(if error.is_some() { "error" } else { "interrupted" });
                let root = t.parent.is_none().then_some(true);
                let who = json!({"gen_ai.operation.name": "invoke_agent", "gen_ai.agent.name": t.agent});
                let mut a = known(json!({
                    "gen_ai.operation.name": "invoke_agent",
                    "gen_ai.agent.name": t.agent,
                    "gen_ai.agent.invocation.root": root,
                    "gen_ai.conversation.id": sid,
                    "gen_ai.request.model": t.model,
                    "gen_ai.response.finish_reasons": [finish],
                    "gen_ai.usage.input_tokens": t.input_tokens,
                    "gen_ai.usage.output_tokens": t.output_tokens,
                    "error.type": error,
                    "stewpot.turn.end_reason": reason,
                }));
                if let Some(i) = t.input {
                    a.insert("gen_ai.input.messages".into(), i);
                }
                if let Some(o) = result.as_ref().and_then(|r| self.content(|| json!([{"role": "assistant", "parts": [{"type": "text", "content": r}], "finish_reason": finish}]))) {
                    a.insert("gen_ai.output.messages".into(), o);
                }
                let name = t.agent.as_ref().map_or("invoke_agent".into(), |n| format!("invoke_agent {n}"));
                st.span(Span { trace: &t.trace, id: t.span, parent: t.parent.as_deref(), name, kind: Kind::Internal, start: t.start, end: at, attributes: a, failed: error.is_some() });
                let mut how_long = who.clone();
                how_long["gen_ai.agent.invocation.root"] = json!(root);
                how_long["gen_ai.request.model"] = json!(t.model);
                how_long["error.type"] = json!(error);
                st.spread("gen_ai.invoke_agent.duration", "s", LONG_SECONDS, how_long, seconds(t.start, at));
                st.spread("gen_ai.invoke_agent.inference_calls", "{inference_call}", COUNTS, who.clone(), t.model_calls as f64);
                st.spread("gen_ai.invoke_agent.tool_calls", "{tool_call}", COUNTS, who, t.tool_calls as f64);
            }
            EventKind::ToolRequested { input, tool, client_side } => {
                let key = call_key();
                if st.calls.len() >= OPEN {
                    return;
                }
                if !client_side || !st.calls.contains_key(&key) {
                    let input = self.content(|| input.clone());
                    let call = Call { turn: e.turn_id.clone().unwrap_or_default(), since: at, tool: None, span: id::<8>(), started: None, input, in_review: false };
                    st.calls.insert(key.clone(), call);
                }
                if *client_side {
                    // The client runs it from here on.
                    if let Some(c) = st.calls.get_mut(&key) {
                        (c.started, c.tool) = (Some(at), Some(tool.clone()));
                    }
                }
            }
            EventKind::PolicyDecided { tool, decision, source, rule, mode, effect, .. } => {
                let Some(c) = st.calls.get_mut(&call_key()) else { return };
                c.tool = Some(tool.clone());
                let start = std::mem::replace(&mut c.since, at);
                let reviewed = std::mem::replace(&mut c.in_review, *decision == DecisionKind::NeedsReview);
                let verdict = match decision {
                    DecisionKind::Approved => "allow",
                    DecisionKind::Rejected => "reject",
                    DecisionKind::NeedsUser => "escalate",
                    DecisionKind::NeedsReview => "",
                };
                if let Some(t) = st.turns.get(&turn_key()) {
                    let a = known(json!({
                        "gen_ai.conversation.id": sid, "gen_ai.tool.name": tool, "gen_ai.tool.call.id": e.call_id,
                        "stewpot.policy.decision": decision, "stewpot.policy.source": source, "stewpot.policy.rule": rule,
                        "stewpot.policy.mode": mode, "stewpot.policy.effect": effect,
                    }));
                    let (trace, parent) = (t.trace.clone(), t.span.clone());
                    st.span(Span { trace: &trace, id: id::<8>(), parent: Some(&parent), name: "stewpot.policy".into(), kind: Kind::Internal, start, end: at, attributes: a, failed: false });
                }
                if reviewed && *source == DecisionSource::Reviewer {
                    st.count("stewpot.reviewer.verdicts", "{verdict}", json!({"stewpot.reviewer.verdict": verdict}), 1);
                }
            }
            EventKind::ApprovalResolved { decision, timed_out, by, .. } => {
                let answer = match decision {
                    _ if *timed_out => "timeout",
                    ApprovalDecision::AllowOnce => "allow_once",
                    ApprovalDecision::AllowSession => "allow_session",
                    ApprovalDecision::Reject => "reject",
                };
                let by = if by.is_some() { "lead" } else { "user" };
                st.count("stewpot.approvals", "{approval}", json!({"stewpot.approval.decision": answer, "stewpot.approval.by": by}), 1);
            }
            EventKind::ToolStarted { tool } => {
                if let Some(c) = st.calls.get_mut(&call_key()) {
                    (c.started, c.tool) = (Some(at), Some(tool.clone()));
                }
            }
            EventKind::ToolFinished { outcome, output, duration_ms, .. } => {
                let Some(c) = st.calls.remove(&call_key()) else { return };
                let (name, how) = (c.tool.as_deref().unwrap_or("_OTHER"), outcome_name(*outcome));
                st.count("stewpot.tool.outcomes", "{call}", json!({"gen_ai.tool.name": name, "stewpot.tool.outcome": how}), 1);
                let Some(start) = c.started.or_else(|| (*outcome != ToolOutcome::Rejected && *duration_ms > 0).then(|| at.saturating_sub(duration_ms * 1_000_000))) else { return };
                let Some(t) = st.turns.get_mut(&turn_key()) else { return };
                t.tool_calls += 1;
                let error = matches!(outcome, ToolOutcome::Error | ToolOutcome::Timeout | ToolOutcome::Unknown).then_some(how);
                let mut a = known(json!({
                    "gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": name, "gen_ai.tool.type": "function",
                    "gen_ai.tool.call.id": e.call_id, "gen_ai.agent.name": t.agent, "gen_ai.conversation.id": sid,
                    "mcp.method.name": name.starts_with("mcp.").then_some("tools/call"),
                    "error.type": error, "stewpot.tool.outcome": how,
                }));
                if let Some(i) = c.input {
                    a.insert("gen_ai.tool.call.arguments".into(), i);
                }
                if let Some(o) = self.content(|| json!({"value": output})) {
                    a.insert("gen_ai.tool.call.result".into(), o);
                }
                let labels = json!({"gen_ai.tool.name": name, "gen_ai.tool.type": "function", "gen_ai.agent.name": t.agent, "error.type": error});
                let (trace, parent) = (t.trace.clone(), t.span.clone());
                st.span(Span { trace: &trace, id: c.span, parent: Some(&parent), name: format!("execute_tool {name}"), kind: Kind::Internal, start, end: at, attributes: a, failed: error.is_some() });
                st.spread("gen_ai.execute_tool.duration", "s", SECONDS, labels, seconds(start, at));
            }
            EventKind::HookRan { hook, event, outcome, duration_ms, .. } => {
                let Some(t) = st.turns.get(&turn_key()) else { return };
                let failed = outcome == "failed";
                let a = known(json!({
                    "gen_ai.conversation.id": sid, "stewpot.hook.name": hook, "stewpot.hook.event": event,
                    "stewpot.hook.outcome": outcome, "error.type": failed.then_some("hook_failed"),
                }));
                let (trace, parent) = (t.trace.clone(), t.span.clone());
                let start = at.saturating_sub(duration_ms * 1_000_000);
                st.span(Span { trace: &trace, id: id::<8>(), parent: Some(&parent), name: "stewpot.hook".into(), kind: Kind::Internal, start, end: at, attributes: a, failed });
            }
            EventKind::ContextCompacted { .. } => st.count("stewpot.compactions", "{compaction}", json!({}), 1),
            EventKind::SessionClosed {} => {
                st.sessions.remove(sid);
                st.turns.retain(|(s, _), _| s != sid);
                st.calls.retain(|(s, _), _| s != sid);
            }
            _ => {}
        }
        if !self.wants(Signal::Traces) {
            st.waiting.clear();
        }
        if st.waiting.len().max(st.audit.len()) >= BATCH {
            self.wake.notify_one();
        }
    }

    fn model_call(&self, c: &ModelCall<'_>) {
        let mut guard = lock(&self.state);
        let st = &mut *guard;
        let Some(t) = st.turns.get_mut(&(c.session_id.clone(), c.turn_id.unwrap_or_default().to_string())) else { return };
        let u = c.usage.unwrap_or_default();
        // The convention counts cached tokens as input; Stewpot keeps them apart.
        let input = u.input_tokens + u.cache_read_tokens + u.cache_write_tokens;
        let some = |n: u64| (n > 0).then_some(n);
        // Interrupting is not a failure.
        let error = c.error.filter(|e| *e != "interrupted");
        let finish = match (c.error, c.stop_reason) {
            (Some("interrupted"), _) => Some("interrupted"),
            (Some(_), _) => Some("error"),
            (None, r) => r.map(finish_reason),
        };
        if c.purpose == CallPurpose::Turn {
            t.model_calls += 1;
            t.input_tokens += input;
            t.output_tokens += u.output_tokens;
            (t.finish, t.error) = (finish, error);
        }
        let purpose = match c.purpose {
            CallPurpose::Turn => "turn",
            CallPurpose::Compaction => "compaction",
            CallPurpose::Review => "review",
            CallPurpose::Guardrail => "guardrail",
            CallPurpose::SideQuestion => "side_question",
        };
        let first = c.first_chunk.map(|d| d.as_secs_f64());
        let a = known(json!({
            "gen_ai.operation.name": "chat", "gen_ai.provider.name": c.provider, "gen_ai.request.model": c.model,
            "gen_ai.response.model": c.answered_by, "gen_ai.conversation.id": c.session_id, "gen_ai.request.stream": true,
            "gen_ai.response.finish_reasons": finish.map(|f| [f]), "gen_ai.response.time_to_first_chunk": first,
            "gen_ai.usage.input_tokens": c.usage.map(|_| input), "gen_ai.usage.output_tokens": c.usage.map(|u| u.output_tokens),
            "gen_ai.usage.cache_read.input_tokens": some(u.cache_read_tokens), "gen_ai.usage.cache_write.input_tokens": some(u.cache_write_tokens),
            "error.type": error, "stewpot.model_call.purpose": purpose, "stewpot.cost.usd": u.cost_usd,
        }));
        let base = json!({
            "gen_ai.operation.name": "chat", "gen_ai.provider.name": c.provider, "gen_ai.agent.name": t.agent,
            "gen_ai.request.model": c.model, "gen_ai.response.model": c.answered_by,
        });
        let (trace, parent, start) = (t.trace.clone(), t.span.clone(), nanos(c.started));
        let end = start.saturating_add(u64::try_from(c.took.as_nanos()).unwrap_or(u64::MAX));
        st.span(Span { trace: &trace, id: id::<8>(), parent: Some(&parent), name: format!("chat {}", c.model), kind: Kind::Client, start, end, attributes: a, failed: error.is_some() });
        let mut how_long = base.clone();
        how_long["error.type"] = json!(error);
        st.spread("gen_ai.client.inference.duration", "s", SECONDS, how_long, c.took.as_secs_f64());
        if c.usage.is_some() {
            for (name, n) in [
                ("gen_ai.client.inference.usage.input_tokens", input),
                ("gen_ai.client.inference.usage.output_tokens", u.output_tokens),
                ("gen_ai.client.inference.usage.cache_read.input_tokens", u.cache_read_tokens),
                ("gen_ai.client.inference.usage.cache_write.input_tokens", u.cache_write_tokens),
            ] {
                if n > 0 {
                    st.count(name, "{token}", base.clone(), n);
                }
            }
        }
        if let Some(cost) = u.cost_usd {
            st.metric("stewpot.cost", "{USD}", Points::Sum(BTreeMap::new(), false), base, cost);
        }
    }

    fn change(&self, c: &Change) {
        if self.wants(Signal::Logs) {
            let r = self.change_record(c);
            let mut st = lock(&self.state);
            if st.audit.len() >= KEPT { st.dropped += 1 } else { st.audit.push(r) }
        }
    }

    fn traceparent(&self, session: &SessionId, call_id: &str) -> Option<String> {
        let st = lock(&self.state);
        let c = st.calls.get(&(session.clone(), call_id.to_string()))?;
        let t = st.turns.get(&(session.clone(), c.turn.clone()))?;
        Some(format!("00-{}-{}-01", t.trace, c.span))
    }

    fn managed(&self) -> Option<stewpot_protocol::ManagedTelemetry> {
        self.to.managed.then(|| stewpot_protocol::ManagedTelemetry { host: self.to.host(), content: self.to.include_content })
    }

    fn target(&self) -> Option<stewpot_protocol::TelemetryTarget> {
        Some(stewpot_protocol::TelemetryTarget { host: self.to.host(), managed: self.to.managed, content: self.to.include_content, signals: self.to.signals.iter().map(|s| s.name().into()).collect() })
    }

    async fn flush(&self) {
        let all = async {
            let audit = self.send_waiting(Signal::Logs).await;
            if self.send_waiting(Signal::Traces).await.is_ok() {
                let _ = self.send_metrics().await;
            }
            if let Err(e) = audit {
                tracing::warn!("the end of the audit log did not arrive: {}", e.why);
            }
        };
        if tokio::time::timeout(LAST_WAIT, all).await.is_err() {
            tracing::warn!("the last telemetry did not arrive in time");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stewpot_core::secrets::EnvSecrets;
    use stewpot_protocol::Usage;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    type Got = Arc<Mutex<Vec<(String, Value)>>>;

    /// A collector that answers with `reply`, or never.
    async fn collector(reply: Option<&'static str>) -> (OtlpSettings, Got) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/base", l.local_addr().unwrap());
        let got = Got::default();
        let keep = got.clone();
        tokio::spawn(async move {
            loop {
                let (mut c, _) = l.accept().await.unwrap();
                let keep = keep.clone();
                tokio::spawn(async move {
                    let (mut buf, mut chunk) = (vec![], [0u8; 8192]);
                    let (head, body) = loop {
                        let n = c.read(&mut chunk).await.unwrap();
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).into_owned();
                        let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                        if let Ok(v) = serde_json::from_str::<Value>(body) {
                            break (head.to_string(), v);
                        }
                        assert!(n > 0, "cut off");
                    };
                    lock(&keep).push((head, body));
                    match reply {
                        Some(r) => c.write_all(format!("HTTP/1.1 {r}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes()).await.unwrap(),
                        None => tokio::time::sleep(Duration::from_secs(60)).await,
                    }
                });
            }
        });
        (OtlpSettings { endpoint, plugin: None, allow_internal: true, include_content: false, headers: BTreeMap::from([("authorization".into(), "Bearer plum-pudding".into())]), labels: BTreeMap::new(), signals: USUAL.into(), encoding: Encoding::Json, managed: false }, got)
    }

    fn event(session: &str, turn: &str, call: Option<&str>, ms: u32, kind: Value) -> Event {
        let mut e = json!({"session_id": session, "seq": 1, "ts": format!("2026-12-26T10:00:00.{ms:03}Z"), "turn_id": turn, "call_id": call, "provenance": "system"});
        e.as_object_mut().unwrap().extend(kind.as_object().unwrap().clone());
        serde_json::from_value(e).unwrap()
    }

    fn policy(decision: &str, source: &str) -> Value {
        json!({"type": "policy.decided", "tool": "mcp.x.look", "decision": decision, "source": source, "reason": "SECRET-REASON", "mode": "auto", "effect": "read_only", "dangerous": false})
    }

    /// What people save is made from the stored log: with the model calls, and without a word of what was said.
    #[test]
    fn a_stored_session_becomes_a_trace_without_content() {
        let (c, sub) = (Some("c1"), "sub");
        let used = json!({"input_tokens": 10, "output_tokens": 5, "cache_read_tokens": 0, "cache_write_tokens": 0});
        let events = [
            event("s", "t", None, 0, json!({"type": "turn.started", "text": "SECRET-PROMPT"})),
            event("s", "t", None, 50, json!({"type": "usage.updated", "call": used, "total": used, "model_call": {"purpose": "turn", "provider": "anthropic", "model": "m", "started": "2026-12-26T10:00:00.010Z", "duration_ms": 40}})),
            event("s", "t", c, 60, json!({"type": "tool.requested", "tool": "core.agent", "input": {"task": "SECRET-TASK"}})),
            event("s", "t", c, 61, json!({"type": "tool.started", "tool": "core.agent"})),
            event("s", "t", c, 62, json!({"type": "subagent.started", "subagent": sub, "name": "n", "task": "SECRET-TASK"})),
            event(sub, "u", None, 63, json!({"type": "turn.started", "text": "SECRET-TASK"})),
            // An older log does not say when the model was asked, so there is no span with a made-up time.
            event(sub, "u", None, 70, json!({"type": "usage.updated", "call": used, "total": used})),
            event(sub, "u", None, 80, json!({"type": "turn.finished", "reason": "end_turn"})),
            event("s", "t", c, 90, json!({"type": "tool.finished", "tool": "core.agent", "outcome": "ok", "output": "SECRET-ANSWER", "duration_ms": 29})),
            event("s", "t", None, 99, json!({"type": "turn.finished", "reason": "end_turn"})),
        ];
        let t = trace(&events);
        let spans = t["resourceSpans"][0]["scopeSpans"][0]["spans"].as_array().unwrap();
        let named = |n: &str| spans.iter().filter(|s| s["name"].as_str().unwrap().starts_with(n)).collect::<Vec<_>>();
        let (turns, tool, chat) = (named("invoke_agent"), named("execute_tool"), named("chat"));
        assert_eq!((turns.len(), tool.len(), chat.len()), (2, 1, 1), "{t}");
        assert_eq!(chat[0]["startTimeUnixNano"], json!("1798279200010000000"), "as the log says");
        let below = turns.iter().find(|s| s["parentSpanId"] == tool[0]["spanId"]).expect("the subagent is below its call");
        assert_eq!(below["traceId"], tool[0]["traceId"]);
        assert!(!t.to_string().contains("SECRET"), "{t}");
    }

    /// People see which computer gets telemetry. The rest of the address and the headers can be a key.
    #[test]
    fn where_it_goes_is_told_without_a_key() {
        let to = OtlpSettings { endpoint: "https://user:hunter2@collector.example.com:4318/key/abc?token=xyz".into(), plugin: None, allow_internal: false, include_content: true, headers: BTreeMap::from([("authorization".into(), "Bearer plum-pudding".into())]), labels: BTreeMap::new(), signals: vec![Signal::Traces, Signal::Logs], encoding: Encoding::Json, managed: true };
        let t = Otlp::new(to, Arc::new(EnvSecrets::new()), vec![]).target().unwrap();
        assert_eq!(json!(t), json!({"host": "collector.example.com:4318", "managed": true, "content": true, "signals": ["traces", "logs"]}));
    }

    /// A turn with a model call, a reviewed tool call and a subagent under it.
    fn play(o: &Otlp) -> String {
        let (s, c) = (SessionId("s".into()), Some("c1"));
        let rec = |session: &str, turn: &str, call: Option<&str>, ms: u32, kind: Value| o.record(&event(session, turn, call, ms, kind));
        rec("s", "t", None, 100, json!({"type": "turn.started", "text": "SECRET-PROMPT with walnut-key"}));
        let usage = Usage { input_tokens: 10, output_tokens: 5, cache_read_tokens: 30, cache_write_tokens: 2, cost_usd: Some(0.25) };
        o.model_call(&ModelCall {
            session_id: &s, turn_id: Some("t"), purpose: CallPurpose::Turn, provider: "anthropic", model: "m", started: UNIX_EPOCH + Duration::from_secs(1_798_279_200),
            took: Duration::from_millis(1500), first_chunk: Some(Duration::from_millis(500)), usage: Some(usage), stop_reason: Some(StopReason::ToolUse), answered_by: Some("m-1"), error: None,
        });
        rec("s", "t", c, 200, json!({"type": "tool.requested", "tool": "mcp__x__look", "input": {"q": "SECRET-INPUT walnut-key", "n": 3}, "client_side": false}));
        rec("s", "t", c, 201, policy("needs_review", "reviewer"));
        rec("s", "t", c, 300, policy("approved", "reviewer"));
        rec("s", "t", c, 301, json!({"type": "tool.started", "tool": "mcp.x.look"}));
        let trace = o.traceparent(&s, "c1").unwrap();
        rec("s", "t", c, 302, json!({"type": "subagent.started", "subagent": "kid", "name": "checker", "task": "SECRET-TASK"}));
        rec("kid", "t2", None, 303, json!({"type": "turn.started", "text": "SECRET-TASK"}));
        rec("kid", "t2", None, 400, json!({"type": "turn.finished", "reason": "error", "result": "SECRET-ANSWER"}));
        rec("s", "t", c, 500, json!({"type": "tool.finished", "tool": "mcp.x.look", "outcome": "ok", "output": "SECRET-OUTPUT walnut-key", "duration_ms": 199}));
        rec("s", "t", c, 501, json!({"type": "hook.ran", "hook": "lint", "event": "PostToolUse", "outcome": "failed", "duration_ms": 100, "message": "SECRET-HOOK"}));
        rec("s", "t", c, 501, json!({"type": "approval.resolved", "request_id": "r", "decision": "reject", "timed_out": true}));
        rec("s", "t", None, 501, json!({"type": "context.compacted", "before_tokens": 9, "after_tokens": 1, "summary": "SECRET-SUMMARY", "through_seq": 1}));
        // A tool that does not exist: its name is the model's text.
        rec("s", "t", Some("c2"), 501, json!({"type": "tool.requested", "tool": "SECRET-NAME", "input": {}, "client_side": false}));
        rec("s", "t", Some("c2"), 502, json!({"type": "tool.finished", "tool": "SECRET-NAME", "outcome": "rejected", "output": "no", "duration_ms": 0}));
        rec("s", "t", None, 900, json!({"type": "turn.finished", "reason": "end_turn", "result": "SECRET-ANSWER"}));
        trace
    }

    fn spans(got: &Got) -> Vec<Value> {
        lock(got).iter().filter(|(h, _)| h.starts_with("POST /base/v1/traces ")).flat_map(|(_, b)| b["resourceSpans"][0]["scopeSpans"][0]["spans"].as_array().unwrap().clone()).collect()
    }

    fn attr<'a>(of: &'a Value, key: &str) -> &'a Value {
        of["attributes"].as_array().unwrap().iter().find(|a| a["key"] == key).map_or(&Value::Null, |a| &a["value"])
    }

    #[tokio::test]
    async fn spans_and_metrics_follow_the_conventions_and_hold_no_content() {
        let (to, got) = collector(Some("200 OK")).await;
        let o = Otlp::start(to, Arc::new(EnvSecrets::new()), vec![]);
        let trace = play(&o);
        o.flush().await;
        let all = spans(&got);
        let named = |n: &str| all.iter().find(|s| s["name"] == n).unwrap_or_else(|| panic!("no span {n}"));
        let (turn, chat, tool, kid) = (named("invoke_agent"), named("chat m"), named("execute_tool mcp.x.look"), named("invoke_agent checker"));
        // One trace, also for the subagent, which hangs under the call that started it.
        assert!(all.iter().all(|s| s["traceId"] == turn["traceId"]));
        assert_eq!((turn["traceId"].as_str().unwrap().len(), turn["spanId"].as_str().unwrap().len()), (32, 16));
        assert_eq!(turn.get("parentSpanId"), None);
        assert_eq!((&chat["parentSpanId"], &tool["parentSpanId"], &kid["parentSpanId"]), (&turn["spanId"], &turn["spanId"], &tool["spanId"]));
        assert_eq!(trace, format!("00-{}-{}-01", turn["traceId"].as_str().unwrap(), tool["spanId"].as_str().unwrap()));
        assert_eq!((&turn["kind"], &chat["kind"]), (&json!(1), &json!(3)));
        assert_eq!((&turn["startTimeUnixNano"], &turn["endTimeUnixNano"]), (&json!("1798279200100000000"), &json!("1798279200900000000")));
        assert_eq!(attr(turn, "gen_ai.operation.name"), &json!({"stringValue": "invoke_agent"}));
        assert_eq!(attr(turn, "gen_ai.agent.invocation.root"), &json!({"boolValue": true}));
        assert_eq!(attr(chat, "gen_ai.provider.name"), &json!({"stringValue": "anthropic"}));
        // Cached tokens are part of the input.
        assert_eq!(attr(chat, "gen_ai.usage.input_tokens"), &json!({"intValue": "42"}));
        assert_eq!(attr(chat, "gen_ai.response.finish_reasons"), &json!({"arrayValue": {"values": [{"stringValue": "tool_call"}]}}));
        assert_eq!(attr(tool, "gen_ai.tool.call.id"), &json!({"stringValue": "c1"}));
        assert_eq!((&kid["status"]["code"], attr(kid, "error.type")), (&json!(2), &json!({"stringValue": "error"})));
        assert_eq!(all.iter().filter(|s| s["name"] == "stewpot.policy").count(), 2);
        let hook = named("stewpot.hook");
        assert_eq!((&hook["startTimeUnixNano"], attr(hook, "stewpot.hook.outcome")), (&json!("1798279200401000000"), &json!({"stringValue": "failed"})));

        let seen = lock(&got).clone();
        let metrics = seen.iter().find(|(h, _)| h.starts_with("POST /base/v1/metrics ")).unwrap().1["resourceMetrics"][0]["scopeMetrics"][0]["metrics"].clone();
        let metric = |n: &str| metrics.as_array().unwrap().iter().find(|m| m["name"] == n).unwrap_or_else(|| panic!("no metric {n}")).clone();
        assert_eq!(metric("gen_ai.client.inference.usage.input_tokens")["sum"]["dataPoints"][0]["asInt"], "42");
        assert_eq!(metric("gen_ai.client.inference.usage.cache_read.input_tokens")["sum"]["dataPoints"][0]["asInt"], "30");
        assert_eq!(metric("stewpot.cost")["sum"]["dataPoints"][0]["asDouble"], 0.25);
        let d = metric("gen_ai.client.inference.duration")["histogram"]["dataPoints"][0].clone();
        assert_eq!((&d["count"], &d["sum"], d["bucketCounts"].as_array().unwrap().len()), (&json!("1"), &json!(1.5), SECONDS.len() + 1));
        assert_eq!(attr(&metric("stewpot.reviewer.verdicts")["sum"]["dataPoints"][0], "stewpot.reviewer.verdict"), &json!({"stringValue": "allow"}));
        assert_eq!(attr(&metric("stewpot.approvals")["sum"]["dataPoints"][0], "stewpot.approval.decision"), &json!({"stringValue": "timeout"}));
        assert_eq!(metric("stewpot.compactions")["sum"]["dataPoints"][0]["asInt"], "1");
        assert_eq!(metric("stewpot.tool.outcomes")["sum"]["dataPoints"].as_array().unwrap().len(), 2);
        for (head, body) in &seen {
            assert!(head.contains("authorization: Bearer plum-pudding") && head.contains("content-type: application/json"), "{head}");
            assert!(!body.to_string().contains("SECRET-"), "{body}");
        }
    }

    #[tokio::test]
    async fn content_goes_only_when_asked_for_and_without_secrets() {
        let (mut to, got) = collector(Some("200 OK")).await;
        to.include_content = true;
        let o = Otlp::start(to, Arc::new(EnvSecrets::new()), vec!["walnut-key".into()]);
        play(&o);
        o.flush().await;
        let all = spans(&got);
        let tool = all.iter().find(|s| s["name"] == "execute_tool mcp.x.look").unwrap();
        let args = attr(tool, "gen_ai.tool.call.arguments");
        assert_eq!(args["kvlistValue"]["values"], json!([{"key": "n", "value": {"intValue": "3"}}, {"key": "q", "value": {"stringValue": "SECRET-INPUT [REDACTED]"}}]));
        let text = Value::Array(all).to_string();
        assert!(text.contains("SECRET-PROMPT") && text.contains("SECRET-OUTPUT") && text.contains("SECRET-ANSWER"));
        assert!(!text.contains("walnut-key") && !text.contains("SECRET-REASON"));
        // Cut after the secrets are gone, and between characters.
        let long = clean(json!(format!("{}walnut-key", "é".repeat(MAX_TEXT / 2 - 3))), &["walnut-key".into()]);
        assert!(!long.as_str().unwrap().contains("wal") && long.as_str().unwrap().ends_with("[cut]"));
    }

    /// The audit trail as log records (TEL-12): what was decided and by whom, under the span it belongs to.
    #[tokio::test]
    async fn the_audit_trail_is_sent_when_asked_for_and_holds_no_content() {
        let records = |got: &Got| -> Vec<Value> {
            let seen = lock(got).clone();
            seen.iter().filter(|(h, _)| h.starts_with("POST /base/v1/logs ")).flat_map(|(_, b)| b["resourceLogs"][0]["scopeLogs"][0]["logRecords"].as_array().unwrap().clone()).collect()
        };
        let more = |o: &Otlp| {
            for (n, kind) in [
                json!({"type": "mode.changed", "from": "manual", "to": "dangerous", "origin": "client"}),
                json!({"type": "network.refused", "host": "SECRET-HOST", "rule": "network.block SECRET-HOST"}),
                json!({"type": "config.loaded", "source": "SECRET-PLACE", "items": ["SECRET-ITEM"], "skipped": []}),
                json!({"type": "config.changed", "what": "SECRET-WHAT", "origin": "client"}),
                json!({"type": "config.loaded", "source": "session", "items": [], "skipped": ["SECRET-LINE"], "server": {"name": "docs", "state": "ended", "reason": "SECRET-LAST-WORDS", "restarting": true}}),
                json!({"type": "guardrail.checked", "at": "call", "tool": "core.shell", "results": [
                    {"name": "calm", "from": "user", "outcome": "passed"}, {"name": "strict", "from": "administrator", "outcome": "refused", "why": "SECRET-GUARD"}]}),
                json!({"type": "sensitive.found", "found": [{"form": "card", "kind": "personal", "action": "hide", "count": 2}]}),
            ].into_iter().enumerate() {
                let mut e = event("s", "t9", None, 950 + n as u32, kind);
                (e.seq, e.client_id) = (40 + n as u64, Some("web".into()));
                o.record(&e);
            }
        };
        let outside = |o: &Otlp| {
            for (n, (call, kind)) in [
                (None, json!({"type": "session.started", "model": "external/codex-acp", "mode": "manual", "sandbox": "seatbelt", "workspace": "/SECRET-FOLDER", "system_prompt": "SECRET-ROLE", "tools": [], "flags": [{"name": "skills", "enabled": true, "stage": "beta"}, {"name": "lsp", "enabled": false, "stage": "beta"}, {"name": "plugin.SECRET-PLUGIN.fast", "enabled": true, "stage": "beta"}], "budgets": {}})),
                (None, json!({"type": "config.changed", "what": "external agent codex-acp started (ACP), SECRET-HOW", "origin": "config"})),
                (Some("o1"), json!({"type": "tool.requested", "tool": "external.permission", "input": {"title": "SECRET-TITLE", "input": {"command": "SECRET-COMMAND"}}, "client_side": false})),
                (Some("o1"), json!({"type": "policy.decided", "tool": "external.permission", "decision": "needs_user", "source": "static_check", "reason": "SECRET-REASON", "mode": "manual", "effect": "destructive", "dangerous": false})),
                (Some("o1"), json!({"type": "approval.requested", "request_id": "r1", "tool": "external.permission", "summary": "SECRET-SUMMARY", "reason": "SECRET-REASON", "input": {"title": "SECRET-TITLE"}, "timeout_ms": 1000})),
            ].into_iter().enumerate() {
                o.record(&event("theirs", "t1", call, 970 + n as u32, kind));
            }
        };
        // Nobody who has telemetry today gets something new.
        let (to, got) = collector(Some("200 OK")).await;
        let o = Otlp::start(to, Arc::new(EnvSecrets::new()), vec![]);
        play(&o);
        o.flush().await;
        assert!(records(&got).is_empty() && lock(&o.state).audit.is_empty());

        for content in [false, true] {
            let (mut to, got) = collector(Some("200 OK")).await;
            to.include_content = content;
            to.labels = BTreeMap::from([("team".into(), "kitchen".into())]);
            to.signals = vec![Signal::Traces, Signal::Logs];
            let o = Otlp::start(to, Arc::new(EnvSecrets::new()), vec![]);
            play(&o);
            more(&o);
            outside(&o);
            o.flush().await;
            let (all, spans) = (records(&got), spans(&got));
            let named = |n: &str| all.iter().find(|r| r["eventName"] == n).unwrap_or_else(|| panic!("no record {n}"));
            let (policy, tool) = (named("stewpot.policy.decided"), spans.iter().find(|s| s["name"] == "execute_tool mcp.x.look").unwrap());
            assert_eq!((&policy["traceId"], &policy["spanId"]), (&tool["traceId"], &tool["spanId"]));
            assert_eq!(attr(policy, "stewpot.policy.source"), &json!({"stringValue": "reviewer"}));
            let mode = named("stewpot.mode.changed");
            assert_eq!((&mode["severityText"], attr(mode, "stewpot.mode.to"), attr(mode, "stewpot.client.id"), attr(mode, "stewpot.event.seq")),
                (&json!("WARN"), &json!({"stringValue": "dangerous"}), &json!({"stringValue": "web"}), &json!({"intValue": "40"})));
            assert_eq!(attr(named("stewpot.network.refused"), "stewpot.network.rule"), &json!({"stringValue": "network.block"}));
            let docs = all.iter().find(|r| !attr(r, "stewpot.mcp.server").is_null()).unwrap();
            assert_eq!((&docs["severityText"], attr(docs, "stewpot.mcp.state"), attr(docs, "stewpot.mcp.restarting")), (&json!("WARN"), &json!({"stringValue": "ended"}), &json!({"boolValue": true})));
            assert_eq!(docs.to_string().contains("SECRET-LAST-WORDS"), content);
            let guard = named("stewpot.guardrail.checked");
            let list = |v: &str| json!({"arrayValue": {"values": [{"stringValue": v}]}});
            assert_eq!((&guard["severityText"], attr(guard, "stewpot.guardrail.name"), attr(guard, "stewpot.guardrail.outcome")), (&json!("WARN"), &list("strict"), &list("refused")));
            assert_eq!(attr(named("stewpot.sensitive.found"), "stewpot.sensitive.count"), &json!({"intValue": "2"}));
            // Whatever an external agent does or asks for says which one it was, and nobody else's does.
            let theirs: Vec<_> = all.iter().filter(|r| *attr(r, "gen_ai.conversation.id") == json!({"stringValue": "theirs"})).collect();
            assert_eq!(theirs.len(), 4, "{theirs:?}");
            assert_eq!(attr(theirs[0], "stewpot.flags"), &list("skills"), "which features were on (FLG-7)");
            assert!(!all.iter().any(|r| r.to_string().contains("SECRET-PLUGIN")));
            assert!(theirs.iter().all(|r| *attr(r, "stewpot.external.agent") == json!({"stringValue": "codex-acp"})));
            assert!(attr(policy, "stewpot.external.agent").is_null());
            let text = Value::Array(all.clone()).to_string();
            assert_eq!(text.contains("SECRET-"), content, "{text}");
            assert_eq!(text.contains("SECRET-HOST") && text.contains("SECRET-REASON") && text.contains("SECRET-ITEM"), content);
            let seen = lock(&got).clone();
            assert!(!seen.iter().any(|(h, _)| h.contains("/v1/metrics ")));
            assert!(seen.iter().all(|(_, b)| b.to_string().contains("kitchen")));
        }
    }

    /// What was done to plugins and hooks is in the audit trail too (TEL-5).
    #[tokio::test]
    async fn changes_outside_of_sessions_are_sent_with_the_audit_trail() {
        let change: Change = serde_json::from_value(json!({"ts": "2026-01-02T03:04:05Z", "by": "user", "user": "SECRET-USER", "kind": "plugin", "action": "installed", "name": "kit", "version": "1.0", "hash": "abc",
            "source": "/SECRET-FOLDER", "capabilities": {"network": ["SECRET-HOST"], "exec": ["SECRET-ONE", "SECRET-TWO"], "effect": "mutating"}})).unwrap();
        for (logs, content) in [(true, false), (true, true), (false, true)] {
            let (mut to, got) = collector(Some("200 OK")).await;
            to.include_content = content;
            to.signals = if logs { vec![Signal::Logs] } else { vec![Signal::Traces] };
            let o = Otlp::start(to, Arc::new(EnvSecrets::new()), vec![]);
            o.change(&change);
            o.flush().await;
            let seen = lock(&got).clone();
            if !logs {
                assert!(seen.is_empty(), "nobody asked for it");
                continue;
            }
            let r = &seen[0].1["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
            let s = |v: &str| json!({"stringValue": v});
            assert_eq!((&r["eventName"], &r["timeUnixNano"]), (&json!("stewpot.plugin.installed"), &json!("1767323045000000000")));
            assert_eq!(["change.name", "change.hash", "change.by", "capabilities.effect"].map(|k| attr(r, &format!("stewpot.{k}"))), [&s("kit"), &s("abc"), &s("user"), &s("mutating")]);
            assert_eq!(attr(r, "stewpot.capabilities.exec"), &json!({"intValue": "2"}));
            assert_eq!(["USER", "FOLDER", "HOST", "ONE"].map(|w| r.to_string().contains(&format!("SECRET-{w}"))), [content; 4]);
        }
    }

    /// Whatever the collector does, agents go on, memory stays bounded and the end is not held up.
    #[tokio::test]
    async fn a_collector_that_never_answers_holds_nobody_up() {
        let (to, _) = collector(None).await;
        let o = Otlp::start(to, Arc::new(EnvSecrets::new()), vec![]);
        let at = std::time::Instant::now();
        for _ in 0..1000 {
            play(&o);
        }
        assert!(at.elapsed() < Duration::from_secs(5), "{:?}", at.elapsed());
        {
            let st = lock(&o.state);
            assert_eq!(st.waiting.len(), KEPT);
            assert!(st.dropped > 0 && st.turns.is_empty() && st.calls.is_empty());
        }
        let at = std::time::Instant::now();
        o.flush().await;
        assert!(at.elapsed() < LAST_WAIT + Duration::from_secs(1));
    }

    #[tokio::test]
    async fn only_some_answers_are_worth_another_try() {
        for (reply, again) in [("503 Service Unavailable\r\nretry-after: 7", true), ("429 Too Many Requests", true), ("400 Bad Request", false), ("500 Internal Server Error", false), ("307 Temporary Redirect\r\nlocation: http://127.0.0.1:1/", false)] {
            let (to, got) = collector(Some(reply)).await;
            let e = post(&to, None, Signal::Traces, None).await.err().unwrap();
            assert_eq!((e.retry, e.after.map(|d| d.as_secs())), (again, reply.contains("503").then_some(7)), "{reply}");
            assert_eq!(lock(&got).len(), 1);
        }
        // Not on this computer unless the user says so, and never where cloud machines keep credentials.
        let (mut to, got) = collector(Some("200 OK")).await;
        to.allow_internal = false;
        assert!(to.check(None).await.is_err());
        (to.allow_internal, to.endpoint) = (true, "http://169.254.169.254".into());
        assert!(to.check(None).await.is_err());
        assert!(lock(&got).is_empty());
        to.headers = BTreeMap::from([("host".into(), "x".into())]);
        assert!(to.check(None).await.unwrap_err().contains("host"));
    }
}

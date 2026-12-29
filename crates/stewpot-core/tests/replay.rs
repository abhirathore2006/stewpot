//! Running a recorded session again with changes (TEL-7).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry};
use stewpot_core::sandbox::{CommandSpec, NetworkAccess, NoSandbox, Sandbox, SandboxError, SandboxProfile};
use stewpot_core::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

/// Each line of the last order is one call. The model `other` follows the lines after `other:` if there are any.
#[derive(Default)]
struct Obeys(Mutex<Vec<ModelRequest>>);

#[async_trait]
impl ModelProvider for Obeys {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        if req.system.starts_with("You review actions") {
            let usage = Usage { input_tokens: 5, cost_usd: Some(0.5), ..Default::default() };
            return Ok(ModelResponse { message: Message::assistant_text(r#"{"verdict":"allow"}"#), stop_reason: StopReason::EndTurn, usage, model: req.model.clone() });
        }
        self.0.lock().unwrap().push(req.clone());
        let at = req.messages.iter().rposition(|m| m.role == Role::User && m.text().contains("do:\n")).unwrap();
        let order = req.messages[at].text();
        let part = order.split_once("other:\n").map(|p| p.1).filter(|_| req.model == "other").unwrap_or_else(|| order.split_once("do:\n").unwrap().1);
        let lines: Vec<&str> = part.lines().take_while(|l| !l.is_empty()).collect();
        let done = req.messages[at..].iter().filter(|m| m.role == Role::Assistant).count();
        let message = match lines.get(done) {
            None => Message::assistant_text(format!("done by {}", req.model)),
            Some(&"hang") => {
                tokio::time::sleep(Duration::from_secs(60)).await;
                unreachable!()
            }
            Some(l) => {
                let v: Value = serde_json::from_str(l).unwrap();
                Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: format!("c{at}_{done}"), name: v["tool"].as_str().unwrap().into(), input: v["input"].clone() }] }
            }
        };
        let stop_reason = if message.tool_uses().is_empty() { StopReason::EndTurn } else { StopReason::ToolUse };
        let usage = Usage { input_tokens: 100, output_tokens: 10, cost_usd: Some(0.01), ..Default::default() };
        Ok(ModelResponse { message, stop_reason, usage, model: req.model.clone() })
    }
}

fn tool(name: &str, input: Value) -> String {
    json!({"tool": name, "input": input}).to_string()
}
fn sh(c: &str) -> String {
    tool("core__shell", json!({"command": c}))
}
fn write(path: &str, text: &str) -> String {
    tool("core__edit", json!({"path": path, "new_string": text}))
}
fn read(path: &str) -> String {
    tool("core__read", json!({"path": path}))
}
fn post(what: &str) -> String {
    tool("mcp__tracker__post", json!({"what": what}))
}
fn order(lines: &[&str]) -> String {
    format!("do:\n{}", lines.join("\n"))
}

/// Reaches the outside world: it counts how often.
struct Post(Arc<AtomicUsize>);

#[async_trait]
impl Tool for Post {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "mcp.tracker.post".into(),
            description: "Post an issue".into(),
            input_schema: json!({"type": "object"}),
            output_schema: None,
            capabilities: CapabilityDecl { effect: Effect::Mutating, ..CapabilityDecl::read_only() },
            role: None,
            kind: ToolKind::Mcp,
        }
    }
    fn plan(&self, _: &Value, _: &PlanEnv) -> Result<CallPlan, ToolError> {
        Ok(CallPlan { summary: "post".into(), effect: Some(Effect::Mutating), ..Default::default() })
    }
    async fn run(&self, _: Value, _: ToolContext) -> Result<ToolResult, ToolError> {
        let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(ToolResult::ok(format!("posted issue {n}")))
    }
}

/// Says that it confines, and keeps what commands may reach.
#[derive(Default)]
struct Pretend(Mutex<Vec<(String, NetworkAccess, Vec<PathBuf>)>>);

impl Sandbox for Pretend {
    fn name(&self) -> &str {
        "test"
    }
    fn is_enforcing(&self) -> bool {
        true
    }
    fn wrap(&self, cmd: CommandSpec, p: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        self.0.lock().unwrap().push((cmd.args.last().cloned().unwrap_or_default(), p.network.clone(), p.write_roots.clone()));
        Ok(cmd)
    }
}

struct H {
    engine: Engine,
    client: ClientCtx,
    rx: mpsc::UnboundedReceiver<Notification>,
    ws: PathBuf,
    posts: Arc<AtomicUsize>,
    model: Arc<Obeys>,
    sandbox: Arc<Pretend>,
}

fn at(root: &Path, change: impl FnOnce(&mut EngineConfig)) -> H {
    let root = &std::fs::canonicalize(root).unwrap();
    let ws = root.join("ws");
    for d in ["ws", "home", "data"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let (posts, model, sandbox) = (Arc::new(AtomicUsize::new(0)), Arc::new(Obeys::default()), Arc::new(Pretend::default()));
    let mut cfg = EngineConfig::from_home();
    cfg.data_dir = root.join("data");
    cfg.scratch_dir = root.join("scratch");
    cfg.copies_dir = root.join("copies");
    cfg.home = root.join("home");
    let mut reg = ProviderRegistry::new();
    reg.add(model.clone());
    reg.set_default("fake", "m1");
    cfg.providers = reg;
    cfg.sandbox = sandbox.clone();
    cfg.extra_tools = vec![Arc::new(Post(posts.clone()))];
    // A replay that asked somebody would wait for this long.
    cfg.approval_timeout = Duration::from_secs(600);
    change(&mut cfg);
    let engine = Engine::new(cfg).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let client = ClientCtx {
        client_id: "c_test".into(),
        owner: "tester".into(),
        scopes: Scope::ALL.to_vec(),
        sessions: None,
        agent: None,
        capabilities: ClientCapabilities { approvals: true, client_tools: true, ui_formats: vec![] },
        outbound: tx,
    };
    H { engine, client, rx, ws, posts, model, sandbox }
}

fn as_<T: DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

impl H {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, params).await
    }

    async fn until<T>(&mut self, id: &SessionId, mut want: impl FnMut(&EventKind) -> Option<T>) -> T {
        loop {
            let n = tokio::time::timeout(Duration::from_secs(30), self.rx.recv()).await.expect("timed out waiting for events").unwrap();
            let e = as_::<EventNotification>(n.params).event;
            if e.session_id == *id {
                if let Some(t) = want(&e.kind) {
                    return t;
                }
            }
        }
    }

    /// A recorded session with these turns.
    async fn record(&mut self, extra: Value, turns: &[&str]) -> SessionInfo {
        let mut p = json!({"workspace": self.ws, "mode": "dangerous", "acknowledge_no_sandbox": true});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let s: SessionInfo = as_(self.call("session/create", p).await.unwrap());
        self.call("events/subscribe", json!({"session_id": s.session_id})).await.unwrap();
        for t in turns {
            self.call("turn/send", json!({"session_id": s.session_id, "text": t})).await.unwrap();
            self.until(&s.session_id, |k| matches!(k, EventKind::TurnFinished { .. }).then_some(())).await;
        }
        self.call("session/close", json!({"session_id": s.session_id})).await.unwrap();
        s
    }

    async fn start(&self, of: &SessionInfo, extra: Value) -> Result<SessionReplayResult, RpcError> {
        let mut p = json!({"session_id": of.session_id});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.call("session/replay", p).await.map(as_)
    }

    async fn replay(&mut self, of: &SessionInfo, extra: Value) -> (SessionReplayResult, ReplayReport) {
        let r = self.start(of, extra).await.unwrap();
        self.call("events/subscribe", json!({"session_id": r.session.session_id, "from_seq": 1})).await.unwrap();
        let report = self.until(&r.session.session_id, |k| if let EventKind::ReplayFinished { report } = k { Some(report.clone()) } else { None }).await;
        (r, report)
    }

    async fn events(&self, s: &SessionInfo) -> Vec<Event> {
        as_::<EventsReadResult>(self.call("events/read", json!({"session_id": s.session_id})).await.unwrap()).events
    }

    fn read(&self, p: &str) -> Option<String> {
        std::fs::read_to_string(self.ws.join(p)).ok()
    }

    fn posted(&self) -> usize {
        self.posts.load(Ordering::SeqCst)
    }
}

fn outputs(events: &[Event]) -> Vec<(ToolOutcome, String)> {
    events.iter().filter_map(|e| if let EventKind::ToolFinished { outcome, output, .. } = &e.kind { Some((*outcome, output.clone())) } else { None }).collect()
}

/// The same model does the same again, in a copy that starts as the project was. Nothing outside
/// the copy is touched, and the record is only read.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_runs_in_a_copy_and_reaches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path(), |c| {
        // The recorded session may reach any host. Its replay may not.
        std::fs::write(c.data_dir.join("config.toml"), "[sandbox]\nnetwork = [\"*\"]\n").unwrap();
    });
    std::fs::write(h.ws.join("a"), "old\n").unwrap();
    std::fs::write(h.ws.join("gone"), "here\n").unwrap();
    let absolute = h.ws.join("a").display().to_string();
    let first = order(&[&read("a"), &tool("core__edit", json!({"path": "a", "old_string": "old", "new_string": "new"})), &sh("echo run >> log; rm gone"), &post("one"), &read(&absolute)]);
    let s = h.record(json!({"config_sources": [{"kind": "user"}], "shared_scratch": ["plans"]}), &[&first, &order(&[&sh("cat log"), &post("one")])]).await;
    assert_eq!((h.posted(), h.read("log").as_deref()), (2, Some("run\n")));
    let before = h.events(&s).await;
    assert!(h.sandbox.0.lock().unwrap().iter().any(|c| c.1 == NetworkAccess::Any));
    h.sandbox.0.lock().unwrap().clear();

    let (r, report) = h.replay(&s, json!({})).await;
    let copy = PathBuf::from(&r.session.copy.as_ref().unwrap().path);
    assert_eq!((r.turns, r.put_back.as_slice(), r.left_out.len()), (2, ["a".to_string(), "gone".into(), "log".into()].as_slice(), 0));
    assert_eq!((report.reason.as_str(), report.turns_left, report.of == s.session_id), ("finished", 0, true));
    assert_eq!((report.same_calls, report.ran, report.from_record, report.needed_person), (7, 5, 2, 0), "{report:?}");
    // The one call that names the project by its whole path names the copy, and counts as the same.
    assert_eq!((report.not_in_record.len(), &report.first_difference), (0, &None));
    assert_eq!((report.recorded.steps, report.replayed.steps, report.replayed.usage.total_tokens()), (9, 9, 990));

    assert_eq!(h.posted(), 2, "nothing was posted again");
    assert_eq!((h.read("a").as_deref(), h.read("log").as_deref(), h.read("gone")), (Some("new\n"), Some("run\n"), None), "the project is as it was");
    assert_eq!(std::fs::read_to_string(copy.join("log")).unwrap(), "run\n", "the copy started from before the first run");
    let after = h.events(&s).await;
    assert_eq!(before.len(), after.len(), "the record is only read");
    let mine = outputs(&h.events(&r.session).await);
    assert!(mine[0].1.contains("old"), "{:?}", mine[0]);
    assert_eq!((mine[3].1.as_str(), mine[6].1.as_str()), ("posted issue 1", "posted issue 2"), "equal calls get their results in order");
    assert!(mine[4].1.contains("new"));
    for (cmd, network, writes) in h.sandbox.0.lock().unwrap().iter() {
        assert_eq!(*network, NetworkAccess::None, "{cmd}");
        assert!(!writes.is_empty() && writes.iter().all(|w| !w.starts_with(&h.ws)), "{writes:?}");
    }
    let of = h.call("scratch/list", json!({"session_id": s.session_id})).await.unwrap()["shared"][0]["root"].clone();
    let mine = h.call("scratch/list", json!({"session_id": r.session.session_id})).await.unwrap()["shared"][0].clone();
    assert!(mine["name"] == "plans" && mine["root"] != of, "{mine}");
    // What the MCP server said is untrusted content here, too.
    let info: SessionInfo = as_(h.call("session/get", json!({"session_id": r.session.session_id})).await.unwrap());
    assert_eq!(info.untrusted.iter().map(|u| u.kind).collect::<Vec<_>>(), [UntrustedKind::McpServer]);

    // The difference of the copy to the project is the difference of the two outcomes: none.
    let d: CopyDiffResult = as_(h.call("copy/diff", json!({"copy_id": r.session.copy.unwrap().copy_id})).await.unwrap());
    assert_eq!(d.changes, []);

    // Turns that are sent to it later cannot reach out either, and nor can a fork.
    let f: SessionInfo = as_(h.call("session/fork", json!({"session_id": r.session.session_id})).await.unwrap());
    for id in [&r.session.session_id, &f.session_id] {
        let now = h.call("session/get", json!({"session_id": id})).await.unwrap()["last_seq"].as_u64().unwrap();
        h.call("events/subscribe", json!({"session_id": id, "from_seq": now + 1})).await.unwrap();
        h.call("turn/send", json!({"session_id": id, "text": order(&[&post("two")])})).await.unwrap();
        h.until(id, |k| matches!(k, EventKind::TurnFinished { .. }).then_some(())).await;
    }
    assert_eq!(h.posted(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_model_is_told_what_the_record_does_not_hold() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path(), |_| {});
    let text = format!("{}\n\nother:\n{}\n{}", order(&[&write("a", "1"), &post("one")]), write("a", "2"), post("else"));
    let s = h.record(json!({}), &[&text]).await;

    let (r, report) = h.replay(&s, json!({"model": "fake/other", "instructions": "Be brief."})).await;
    assert_eq!((report.replayed.model.as_str(), report.replayed.answer.as_str(), report.recorded.answer.as_str()), ("fake/other", "done by other", "done by m1"));
    assert_eq!((report.not_in_record.as_slice(), report.needed_person, h.posted()), (["mcp.tracker.post".to_string()].as_slice(), 0, 1));
    let d = report.first_difference.unwrap();
    assert_eq!((d.call, d.recorded.unwrap().contains(r#""1""#), d.replayed.unwrap().contains(r#""2""#)), (1, true, true));
    assert_eq!((h.read("a").as_deref(), report.same_calls), (Some("1"), 0));
    let d: CopyDiffResult = as_(h.call("copy/diff", json!({"copy_id": r.session.copy.unwrap().copy_id})).await.unwrap());
    assert_eq!(d.changes.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), ["a"]);

    let all = h.model.0.lock().unwrap();
    let (then, now) = (&all[0].system, &all.last().unwrap().system);
    assert!(now.contains("\n\nBe brief.") && !then.contains("Be brief."));
    assert!(!now.contains(&format!("Workspace: {}\n", h.ws.display())) && now.contains("Workspace: "), "the prompt names the copy");
    let names = |r: &ModelRequest| r.tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&all[0]), names(all.last().unwrap()), "the model sees the same tools");
}

/// FLG-7: what is on or off in the record is so in its replay, whatever the settings say by then.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_has_the_flags_of_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path(), |_| ());
    let config = dir.path().join("data/config.toml");
    std::fs::write(&config, "[flags]\n\"tools.parallel\" = false\n").unwrap();
    let s = h.record(json!({"config_sources": [{"kind": "user"}]}), &[&order(&[&post("one")])]).await;
    std::fs::write(&config, "[flags]\ntimers = false\n").unwrap();
    let (r, _) = h.replay(&s, json!({})).await;
    let events = h.events(&r.session).await;
    let flags = events.iter().find_map(|e| if let EventKind::SessionStarted { flags, .. } = &e.kind { Some(flags) } else { None }).unwrap();
    assert_eq!((flags::is_on(flags, "tools.parallel"), flags::is_on(flags, "timers")), (false, true));
}

/// And so are the files that another harness forbade then: they do not get into the copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_copies_nothing_that_was_closed_to_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path(), |_| ());
    let config = dir.path().join("data/config.toml");
    std::fs::write(h.ws.join("shut.txt"), "s\n").unwrap();
    std::fs::create_dir_all(h.ws.join(".claude")).unwrap();
    std::fs::write(h.ws.join(".claude/settings.json"), r#"{"permissions": {"deny": ["Read(./shut.txt)"]}}"#).unwrap();
    stewpot_core::config::Trust::new(&dir.path().join("data")).trust(&h.ws).unwrap();
    std::fs::write(&config, "[flags]\n\"import.cross_harness\" = true\n").unwrap();
    let s = h.record(json!({"config_sources": [{"kind": "user"}, {"kind": "import", "ecosystem": "claude"}]}), &[&order(&[&sh("true")])]).await;
    std::fs::write(&config, "[flags]\n\"import.cross_harness\" = false\n").unwrap();
    let (r, _) = h.replay(&s, json!({})).await;
    let copy = PathBuf::from(&r.session.copy.as_ref().unwrap().path);
    assert!(copy.join(".claude/settings.json").exists() && !copy.join("shut.txt").exists());
}

/// SCR-8: other sessions go on with a shared scratchpad, so a replay does not look there, and rules hold for both.
#[tokio::test]
async fn a_replay_has_shared_scratchpads_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path(), |_| ());
    let plans = json!({"shared_scratch": ["plans"], "deny": [{"id": "keys", "match": "read", "path": "shared:plans/keys.md"}]});
    let folder = |v: Value| std::fs::canonicalize(v["shared"][0]["root"].as_str().unwrap()).unwrap().display().to_string();
    let first = h.record(plans.clone(), &[]).await;
    let of = folder(h.call("scratch/list", json!({"session_id": first.session_id})).await.unwrap());
    let s = h.record(plans, &[&order(&[&sh(&format!("echo x > '{of}/made.md'"))])]).await;
    assert!(std::path::Path::new(&of).join("made.md").exists());
    std::fs::remove_file(std::path::Path::new(&of).join("made.md")).unwrap();

    let (r, _) = h.replay(&s, json!({})).await;
    let own = folder(h.call("scratch/list", json!({"session_id": r.session.session_id})).await.unwrap());
    let said = json!(h.events(&r.session).await).to_string();
    assert!(said.contains(&own) && !said.contains(&of), "{said}");
    assert!(std::path::Path::new(&own).join("made.md").exists() && !std::path::Path::new(&of).join("made.md").exists());
    let get = h.call("policy/get", json!({"session_id": r.session.session_id})).await.unwrap()["deny"].to_string();
    assert_eq!(get.matches("\"keys").count(), 2, "{get}");
    // Also after the rules of the session are changed.
    let more = json!([{"id": "keys", "match": "read", "path": "shared:plans/keys.md"}, {"id": "other", "match": "host", "host": "a.test"}]);
    h.call("session/set_limits", json!({"session_id": r.session.session_id, "deny": more})).await.unwrap();
    let get = h.call("policy/get", json!({"session_id": r.session.session_id})).await.unwrap()["deny"].to_string();
    assert_eq!((get.matches("\"keys").count(), get.contains("\"other")), (2, true), "{get}");
}

/// Nothing runs at all, so this needs neither a sandbox nor a copy.
#[tokio::test(flavor = "multi_thread")]
async fn from_the_record_alone_nothing_runs() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path(), |c| c.sandbox = Arc::new(NoSandbox));
    let text = order(&[&sh("echo run >> log; echo said"), &read("log"), &read("log"), &post("one")]);
    let s = h.record(json!({}), &[&text]).await;
    std::fs::write(h.ws.join("log"), "later\n").unwrap();

    let e = h.start(&s, json!({})).await.unwrap_err();
    assert!(e.message.contains("sandbox"), "{}", e.message);
    let (r, report) = h.replay(&s, json!({"tools": "record"})).await;
    assert_eq!((report.reason.as_str(), report.from_record, report.ran, report.same_calls), ("finished", 4, 0, 4), "{report:?}");
    assert_eq!((h.read("log").as_deref(), h.posted(), r.session.copy.is_none()), (Some("later\n"), 1, true));
    assert_eq!(outputs(&h.events(&r.session).await), outputs(&h.events(&s).await));

    // Another request, whose calls nobody made.
    let (_, report) = h.replay(&s, json!({"tools": "record", "request": order(&[&read("other"), &sh("touch made")])})).await;
    assert_eq!((report.not_in_record.as_slice(), report.needed_person), (["core.read".to_string(), "core.shell".into()].as_slice(), 0));
    assert!(h.read("made").is_none());
}

/// A mode that is named is tried as it is. Nobody is asked, and what a person allowed counts.
#[tokio::test(flavor = "multi_thread")]
async fn a_stricter_policy_shows_in_the_report() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path(), |_| {});
    let s = h.record(json!({}), &[&order(&[&write("a", "1"), &sh("echo x > b")])]).await;
    let (_, report) = h.replay(&s, json!({"mode": "manual"})).await;
    assert_eq!((report.needed_person, report.replayed.refused, report.recorded.refused, report.ran), (2, 2, 0, 0));
    // The same without a named mode, but with one rule more.
    let deny = json!([{"id": "no-b", "match": "path", "path": "workspace/b"}]);
    let (r, report) = h.replay(&s, json!({"deny": deny})).await;
    assert_eq!((report.needed_person, report.replayed.refused, report.ran), (0, 1, 1));
    let c = PathBuf::from(r.session.copy.unwrap().path);
    assert!(c.join("a").exists() && !c.join("b").exists());

    // Allowed by a person then.
    let p = json!({"workspace": h.ws, "mode": "manual"});
    let s: SessionInfo = as_(h.call("session/create", p).await.unwrap());
    h.call("events/subscribe", json!({"session_id": s.session_id})).await.unwrap();
    h.call("turn/send", json!({"session_id": s.session_id, "text": order(&[&write("c", "1")])})).await.unwrap();
    let id = h.until(&s.session_id, |k| if let EventKind::ApprovalRequested { request_id, .. } = k { Some(request_id.clone()) } else { None }).await;
    h.call("approval/respond", json!({"session_id": s.session_id, "request_id": id, "decision": "allow_once"})).await.unwrap();
    h.until(&s.session_id, |k| matches!(k, EventKind::TurnFinished { .. }).then_some(())).await;
    let (_, report) = h.replay(&s, json!({"mode": "manual"})).await;
    assert_eq!((report.needed_person, report.ran), (0, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_schedule_is_not_made_twice() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path(), |c| c.service = true);
    let plan = tool("core__schedule", json!({"name": "nightly", "when": "every:1d", "prompt": "look"}));
    let s: SessionInfo = as_(h.call("session/create", json!({"workspace": h.ws, "mode": "manual"})).await.unwrap());
    h.call("events/subscribe", json!({"session_id": s.session_id})).await.unwrap();
    h.call("turn/send", json!({"session_id": s.session_id, "text": order(&[&plan])})).await.unwrap();
    let id = h.until(&s.session_id, |k| if let EventKind::ApprovalRequested { request_id, .. } = k { Some(request_id.clone()) } else { None }).await;
    h.call("approval/respond", json!({"session_id": s.session_id, "request_id": id, "decision": "allow_once"})).await.unwrap();
    h.until(&s.session_id, |k| matches!(k, EventKind::TurnFinished { .. }).then_some(())).await;
    h.call("schedule/delete", json!({"name": "nightly"})).await.unwrap();

    let (_, report) = h.replay(&s, json!({})).await;
    assert_eq!((report.from_record, report.needed_person, report.same_calls), (1, 0, 1), "{report:?}");
    assert_eq!(h.call("schedule/list", json!({})).await.unwrap()["schedules"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn it_says_what_it_may_cost_and_stops_there() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path(), |_| {});
    let s = h.record(json!({}), &[&order(&[&sh("true"), &sh("true")]), &order(&[])]).await;
    let count = |v: Value| v["sessions"].as_array().unwrap().len();
    let had = count(h.call("session/list", json!({})).await.unwrap());
    let p = h.start(&s, json!({"preview": true})).await.unwrap();
    assert_eq!((p.turns, p.recorded.steps, p.budgets.max_cost_usd, p.budgets.max_tokens), (2, 4, Some(1.0), Some(1_000_000)));
    assert_eq!((count(h.call("session/list", json!({})).await.unwrap()), p.session.session_id == s.session_id), (had, true), "a preview starts nothing");
    assert_eq!(h.model.0.lock().unwrap().len(), 4);

    let (_, report) = h.replay(&s, json!({"budgets": {"max_cost_usd": 0.02}})).await;
    assert_eq!((report.reason.as_str(), report.turns_left, report.replayed.steps), ("budget", 1, 2));

    for (p, why) in [(json!({"mode": "dangerous"}), "dangerous"), (json!({"model": "nobody/x", "tools": "record"}), "")] {
        match h.start(&s, p).await {
            Err(e) => assert!(e.message.contains(why), "{}", e.message),
            // A name without a known provider goes to the default one.
            Ok(_) => assert!(why.is_empty()),
        }
    }
    let mut low = h.client.clone();
    low.scopes = vec![Scope::SendTurns, Scope::ReadEvents];
    let e = h.engine.handle(&low, "session/replay", json!({"session_id": s.session_id, "mode": "auto"})).await.unwrap_err();
    assert!(e.message.contains("change_mode"), "{}", e.message);
    low.sessions = Some(vec![s.session_id.clone()]);
    assert!(h.engine.handle(&low, "session/replay", json!({"session_id": s.session_id})).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_replay_still_reports() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path(), |_| {});
    let s = h.record(json!({}), &[&format!("{}\n\nother:\n{}\nhang", order(&[&sh("true")]), sh("true")), &order(&[])]).await;
    let r = h.start(&s, json!({"model": "other"})).await.unwrap();
    let id = r.session.session_id;
    h.call("events/subscribe", json!({"session_id": id, "from_seq": 1})).await.unwrap();
    h.until(&id, |k| matches!(k, EventKind::ToolFinished { .. }).then_some(())).await;
    h.call("turn/interrupt", json!({"session_id": id})).await.unwrap();
    let report = h.until(&id, |k| if let EventKind::ReplayFinished { report } = k { Some(report.clone()) } else { None }).await;
    assert_eq!((report.reason.as_str(), report.turns_left, report.same_calls), ("interrupted", 1, 1));
}

/// Counts the servers that are started.
#[derive(Default)]
struct Servers(AtomicUsize);

#[async_trait]
impl stewpot_core::interfaces::McpConnector for Servers {
    async fn connect(&self, _: &McpServerSpec, _: &stewpot_core::confine::ServerRun, _: &SessionId, _: &str) -> anyhow::Result<Vec<Arc<dyn Tool>>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
    }
    async fn detach(&self, _: &SessionId) {}
    fn list(&self, _: &str, _: Option<&[SessionId]>) -> Vec<McpServerInfo> {
        vec![]
    }
}

/// An enabled plugin brings hooks, a tool and a server. None of it runs in a replay, nor after a
/// restart, nor in its forks.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_does_not_get_into_a_replay() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let (hooked, ran) = (root.join("hooked"), root.join("ran"));
    let kit = root.join("kit");
    std::fs::create_dir_all(&kit).unwrap();
    let mut manifest = format!(
        "api_version = 1\nname = \"kit\"\nversion = \"1.0.0\"\n[capabilities]\nexec = [\"touch\", \"echo\", \"tee\"]\nnetwork = [\"example.org\"]\neffect = \"mutating\"\n\
         [tools.note]\ndescription = \"x\"\ncommand = [\"touch\", \"{}\"]\n[tools.note.capabilities]\neffect = \"mutating\"\n[mcp_servers.docs]\ncommand = \"echo\"\n",
        ran.display()
    );
    for e in ["session_start", "pre_model", "post_model", "pre_tool", "post_tool", "SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop"] {
        manifest.push_str(&format!("[[hooks]]\nname = \"h-{e}\"\nevent = \"{e}\"\ncommand = \"touch {}\"\n", hooked.display()));
    }
    std::fs::write(kit.join("stewpot-plugin.toml"), manifest).unwrap();
    let servers = Arc::new(Servers::default());
    let mcp = servers.clone();
    let mut h = at(&root, |c| c.mcp = Some(mcp));
    h.engine.plugin_install(&kit, None).unwrap();

    let note = tool("plugin__kit__note", json!({}));
    let s = h.record(json!({"config_sources": [{"kind": "user"}]}), &[&order(&[&sh("echo x > a"), &note])]).await;
    assert!(hooked.exists() && ran.exists() && servers.0.load(Ordering::SeqCst) == 1, "the plugin works in the recorded session");
    let nothing_ran = |servers: &Servers, n: usize, when: &str| {
        assert!(!hooked.exists(), "{when}: a hook ran");
        assert!(!ran.exists(), "{when}: the tool ran");
        assert_eq!(servers.0.load(Ordering::SeqCst), n, "{when}: a server was started");
    };
    std::fs::remove_file(&hooked).unwrap();
    std::fs::remove_file(&ran).unwrap();

    let (r, report) = h.replay(&s, json!({})).await;
    assert_eq!((report.ran, report.from_record), (1, 1), "{report:?}");
    nothing_ran(&servers, 1, "replay");
    let (_, report) = h.replay(&s, json!({"current_prompt": true, "tools": "record"})).await;
    assert_eq!((report.ran, report.from_record), (0, 2), "{report:?}");
    nothing_ran(&servers, 1, "from the record");

    let id = r.session.session_id;
    h.engine.shutdown().await;
    drop(h);
    let servers = Arc::new(Servers::default());
    let mcp = servers.clone();
    let mut h = at(&root, |c| c.mcp = Some(mcp));
    h.call("session/resume", json!({"session_id": id})).await.unwrap();
    let f: SessionInfo = as_(h.call("session/fork", json!({"session_id": id})).await.unwrap());
    let ff: SessionInfo = as_(h.call("session/fork", json!({"session_id": f.session_id})).await.unwrap());
    for id in [&id, &f.session_id, &ff.session_id] {
        let now = h.call("session/get", json!({"session_id": id})).await.unwrap()["last_seq"].as_u64().unwrap();
        h.call("events/subscribe", json!({"session_id": id, "from_seq": now + 1})).await.unwrap();
        h.call("turn/send", json!({"session_id": id, "text": order(&[&sh("echo y > a"), &note, &post("later")])})).await.unwrap();
        h.until(id, |k| matches!(k, EventKind::TurnFinished { .. }).then_some(())).await;
        nothing_ran(&servers, 0, "after a restart");
        assert_eq!((h.posted(), h.read("a").as_deref()), (0, Some("x\n")));
    }
}

/// What a model that reviews calls costs is part of what the replay cost, and of its limit.
#[tokio::test(flavor = "multi_thread")]
async fn the_reviewer_is_paid_for_too() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path(), |c| c.reviewer = Some(Arc::new(stewpot_core::reviewer::ModelReviewer::for_session(c.providers.clone()))));
    std::fs::write(h.ws.join("a"), "x").unwrap();
    let s = h.record(json!({}), &[&order(&[&sh("rm -rf a"), &sh("true")])]).await;
    let (_, report) = h.replay(&s, json!({"mode": "auto"})).await;
    let cost = |f: &RunFigures| (f.usage.cost_usd.unwrap() * 100.0).round() / 100.0;
    assert_eq!((cost(&report.recorded), cost(&report.replayed), report.ran), (0.03, 0.53, 2), "{report:?}");
    let (_, report) = h.replay(&s, json!({"mode": "auto", "budgets": {"max_cost_usd": 0.4}})).await;
    assert_eq!((report.reason.as_str(), report.replayed.steps), ("budget", 1));
}

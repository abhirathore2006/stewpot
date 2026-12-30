//! Subagents that are followed up and that ask (SUB-8, SUB-9), with scripted models: one script for
//! the lead agent, one for its subagents.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry};
use stewpot_core::secrets::EnvSecrets;
use stewpot_core::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::{mpsc, Notify};

/// What a model says next. `Held` waits until the test lets it go on.
enum Step {
    Say(Message),
    Held(Box<Step>),
    /// Once the lead was asked this often.
    Behind(usize, Box<Step>),
    /// With what the model has read, for what a script cannot know: IDs.
    From(Box<dyn Fn(&str) -> Message + Send + Sync>),
}

#[derive(Default)]
struct Model {
    lead: Mutex<VecDeque<Step>>,
    sub: Mutex<VecDeque<Step>>,
    /// What each was shown: whether it is a subagent, and all the text.
    seen: Mutex<Vec<(bool, String)>>,
    go: Notify,
    at_hold: Notify,
}

fn say(t: &str) -> Step {
    Step::Say(Message::assistant_text(t))
}

fn held(then: Step) -> Step {
    Step::Held(Box::new(then))
}

fn use_tool(name: &str, input: Value) -> Message {
    Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: format!("c{}", next()), name: name.into(), input }] }
}

fn next() -> usize {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn does(name: &str, input: Value) -> Step {
    Step::Say(use_tool(name, input))
}

/// The word after `mark` in the last place it is.
fn after(text: &str, mark: &str) -> String {
    text.rsplit(mark).next().unwrap_or_default().chars().take_while(|c| c.is_alphanumeric() || "_-".contains(*c)).collect()
}

fn go_on(task: &'static str) -> Step {
    Step::From(Box::new(move |t| use_tool("core__agent", json!({"resume": after(t, "(session "), "task": task}))))
}

fn answers(answer: Option<&'static str>) -> Step {
    Step::From(Box::new(move |t| {
        let mut i = json!({"request_id": after(t, "request_id: ")});
        if let Some(a) = answer {
            i["answer"] = a.into();
        }
        use_tool("core__answer", i)
    }))
}

impl Model {
    fn new(lead: Vec<Step>, sub: Vec<Step>) -> Arc<Self> {
        Arc::new(Model { lead: Mutex::new(lead.into()), sub: Mutex::new(sub.into()), ..Default::default() })
    }

    fn add(&self, sub: bool, steps: Vec<Step>) {
        if sub { &self.sub } else { &self.lead }.lock().unwrap().extend(steps);
    }

    /// What the last request of one of the two showed it.
    fn last(&self, sub: bool) -> String {
        self.seen.lock().unwrap().iter().rev().find(|s| s.0 == sub).map(|s| s.1.clone()).unwrap_or_default()
    }

    async fn held(&self) {
        tokio::time::timeout(Duration::from_secs(10), self.at_hold.notified()).await.expect("no model waits");
    }
}

#[async_trait]
impl ModelProvider for Model {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, _deltas: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let sub = req.system.contains("subagent working on one task") || req.system.contains("You read for others.");
        let block = |b: &ContentBlock| match b {
            ContentBlock::ToolResult { content, .. } => content.clone(),
            ContentBlock::Text { text } => text.clone(),
            _ => String::new(),
        };
        let text = req.messages.iter().flat_map(|m| m.content.iter().map(block)).collect::<Vec<_>>().join("\n");
        self.seen.lock().unwrap().push((sub, text.clone()));
        let step = if sub { &self.sub } else { &self.lead }.lock().unwrap().pop_front();
        let mut step = step.unwrap_or_else(|| say("nothing more"));
        let message = loop {
            step = match step {
                Step::Say(m) => break m,
                Step::From(f) => break f(&text),
                Step::Behind(n, then) => {
                    while self.seen.lock().unwrap().iter().filter(|s| !s.0).count() < n {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    *then
                }
                Step::Held(then) => {
                    self.at_hold.notify_one();
                    self.go.notified().await;
                    *then
                }
            };
        };
        let stop_reason = if message.tool_uses().is_empty() { StopReason::EndTurn } else { StopReason::ToolUse };
        Ok(ModelResponse { message, stop_reason, usage: Usage { input_tokens: 10, output_tokens: 5, ..Default::default() }, model: req.model.clone() })
    }
}

/// A tool as MCP servers and plugins bring them: every session gets it.
struct Extra;

#[async_trait]
impl Tool for Extra {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "test.extra".into(),
            description: "extra".into(),
            input_schema: json!({"type": "object"}),
            output_schema: None,
            capabilities: CapabilityDecl::read_only(),
            role: None,
            kind: ToolKind::Builtin,
        }
    }
    fn plan(&self, _: &Value, _: &PlanEnv) -> Result<CallPlan, ToolError> {
        Ok(CallPlan::default())
    }
    async fn run(&self, _: Value, _: ToolContext) -> Result<ToolResult, ToolError> {
        Ok(ToolResult::ok("the extra ran"))
    }
}

struct H {
    engine: Engine,
    client: ClientCtx,
    _rx: mpsc::UnboundedReceiver<Notification>,
    dir: tempfile::TempDir,
    model: Arc<Model>,
}

fn config(root: &Path, model: Arc<Model>) -> EngineConfig {
    let mut cfg = EngineConfig::from_home();
    cfg.data_dir = root.join("data");
    cfg.scratch_dir = root.join("scratch");
    cfg.home = root.join("home");
    let mut reg = ProviderRegistry::new();
    reg.add(model);
    reg.set_default("fake", "m1");
    cfg.providers = reg;
    cfg.approval_timeout = Duration::from_secs(20);
    cfg
}

fn harness(lead: Vec<Step>, sub: Vec<Step>) -> H {
    harness_with(lead, sub, |_| {})
}

fn harness_with(lead: Vec<Step>, sub: Vec<Step>, change: impl Fn(&mut EngineConfig)) -> H {
    let dir = tempfile::tempdir().unwrap();
    let model = Model::new(lead, sub);
    for d in ["ws", "home"] {
        std::fs::create_dir_all(dir.path().join(d)).unwrap();
    }
    std::fs::write(dir.path().join("ws/README.md"), "hello stewpot\n").unwrap();
    let mut cfg = config(dir.path(), model.clone());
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
    H { engine, client, _rx: rx, dir, model }
}

impl H {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, params).await
    }

    async fn create(&self, extra: Value) -> String {
        let mut p = json!({"workspace": self.dir.path().join("ws").display().to_string(), "acknowledge_no_sandbox": true, "mode": "auto"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.call("session/create", p).await.unwrap()["session_id"].as_str().unwrap().to_string()
    }

    async fn send(&self, id: &str, text: &str) {
        self.call("turn/send", json!({"session_id": id, "text": text})).await.unwrap();
    }

    async fn events(&self, id: &str) -> Vec<Event> {
        let r = self.call("events/read", json!({"session_id": id, "from_seq": 1})).await.unwrap();
        serde_json::from_value::<EventsReadResult>(r).unwrap().events
    }

    /// Wait until the log of a session has `n` events like this, and return the last one of them.
    async fn nth(&self, id: &str, n: usize, like: impl Fn(&EventKind) -> bool) -> EventKind {
        for _ in 0..400 {
            let e = self.events(id).await;
            if let Some(e) = e.into_iter().filter(|e| like(&e.kind)).nth(n - 1) {
                return e.kind;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let kinds: Vec<_> = self.events(id).await.iter().map(|e| e.kind.type_name().to_string()).collect();
        panic!("it never came: {kinds:?}");
    }

    /// Wait for the end of the nth turn and return its answer.
    async fn end(&self, id: &str, n: usize) -> String {
        match self.nth(id, n, |k| matches!(k, EventKind::TurnFinished { .. })).await {
            EventKind::TurnFinished { result, reason, .. } => result.unwrap_or(reason),
            _ => unreachable!(),
        }
    }

    async fn turn(&self, id: &str, text: &str) -> String {
        let before = self.events(id).await.iter().filter(|e| matches!(e.kind, EventKind::TurnFinished { .. })).count();
        self.send(id, text).await;
        self.end(id, before + 1).await
    }

    async fn info(&self, id: &str) -> Value {
        self.call("session/get", json!({"session_id": id})).await.unwrap()
    }

    async fn state(&self, id: &str, want: &str) {
        for _ in 0..400 {
            if self.info(id).await["state"] == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{id} is {} and not {want}", self.info(id).await["state"]);
    }

    /// The subagents of a session, the first first.
    async fn subs(&self, id: &str) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for e in self.events(id).await {
            if let EventKind::SubagentStarted { subagent, .. } = e.kind {
                if !out.contains(&subagent.0) {
                    out.push(subagent.0);
                }
            }
        }
        out
    }

    async fn sub(&self, id: &str) -> String {
        self.nth(id, 1, |k| matches!(k, EventKind::SubagentStarted { .. })).await;
        self.subs(id).await.remove(0)
    }

    async fn outputs(&self, id: &str) -> Vec<(ToolOutcome, String)> {
        let of = |e: Event| match e.kind {
            EventKind::ToolFinished { outcome, output, .. } => Some((outcome, output)),
            _ => None,
        };
        self.events(id).await.into_iter().filter_map(of).collect()
    }

    /// Wait for the nth time a question is asked: its ID, and the lead agent that may answer it.
    async fn question(&self, id: &str, n: usize) -> (String, Option<String>) {
        match self.nth(id, n, |k| matches!(k, EventKind::QuestionRequested { .. })).await {
            EventKind::QuestionRequested { request_id, lead, .. } => (request_id, lead),
            _ => unreachable!(),
        }
    }

    async fn user_answers(&self, id: &str, request: &str, answer: &str) -> Result<Value, RpcError> {
        self.call("question/respond", json!({"session_id": id, "request_id": request, "action": "accept", "content": {"answer": answer}})).await
    }

    async fn used(&self, id: &str) -> u64 {
        let total = |e: &Event| if let EventKind::UsageUpdated { total, .. } = &e.kind { Some(total.input_tokens) } else { None };
        self.events(id).await.iter().rev().find_map(total).unwrap_or(0)
    }
}

fn start() -> Step {
    does("core__agent", json!({"task": "look at the plums"}))
}

fn start_behind() -> Step {
    does("core__agent", json!({"task": "look at the plums", "background": true}))
}

fn asks() -> Step {
    does("core__ask", json!({"question": "Which plums?"}))
}

// ------------------------------------------------------------------ going on

/// SUB-8: the lead agent goes on with one that has ended, which still knows what it did.
#[tokio::test]
async fn a_lead_agent_goes_on_with_a_subagent() {
    let h = harness(vec![start(), go_on("and now the pears"), say("all seen")], vec![say("the plums are blue"), say("the pears are green")]);
    let id = h.create(json!({})).await;
    assert_eq!(h.turn(&id, "go").await, "all seen");
    let outs = h.outputs(&id).await;
    assert!(outs[0].1.contains("the plums are blue") && outs[1].1.contains("the pears are green"), "{outs:?}");
    let seen = h.model.last(true);
    assert!(seen.contains("look at the plums") && seen.contains("the plums are blue") && seen.contains("and now the pears"), "{seen}");
    let subs = h.subs(&id).await;
    assert_eq!(subs.len(), 1);
    assert_eq!(h.info(&subs[0]).await["state"], "closed");
    let told = h.events(&id).await.into_iter().filter(|e| matches!(e.kind, EventKind::SubagentFinished { ok: true, .. })).count();
    assert_eq!(told, 2);
    // Three calls of the lead's model and two of the subagent's, each counted once.
    assert_eq!(h.used(&id).await, 50);
}

/// SUB-8: one that still works reads it at its next step, and its answer comes as it would have.
#[tokio::test]
async fn a_working_subagent_reads_what_its_lead_adds() {
    let h = harness(
        vec![start_behind(), go_on("the green ones too"), say("waiting"), say("noted")],
        vec![held(does("core__read", json!({"path": "README.md"}))), say("both are fine")],
    );
    let id = h.create(json!({})).await;
    assert_eq!(h.turn(&id, "go").await, "waiting");
    assert!(h.outputs(&id).await[1].1.contains("still works"));
    h.model.go.notify_one();
    assert_eq!(h.end(&id, 2).await, "noted");
    let seen = h.model.last(true);
    assert!(seen.contains("the green ones too") && seen.contains("Message from"), "{seen}");
    assert!(h.model.last(false).contains("both are fine"));
    let sub = h.sub(&id).await;
    assert_eq!(h.events(&sub).await.iter().filter(|e| matches!(e.kind, EventKind::TurnStarted { .. })).count(), 1);
}

/// What the lead writes while the last words are being said still belongs to the task.
#[tokio::test]
async fn what_a_lead_adds_in_the_last_instant_is_not_lost() {
    let h = harness(vec![start_behind(), go_on("the green ones too"), say("waiting"), say("noted")], vec![held(say("plums done")), say("green ones done")]);
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    h.model.go.notify_one();
    h.end(&id, 2).await;
    assert!(h.model.last(true).contains("the green ones too"));
    assert!(h.model.last(false).contains("green ones done"));
}

/// SUB-8: only subagents of the session itself, and they keep what they are.
#[tokio::test]
async fn only_own_subagents_are_gone_on_with() {
    let h = harness(vec![start(), say("ok")], vec![say("blue")]);
    let first = h.create(json!({})).await;
    h.turn(&first, "go").await;
    let sub = h.sub(&first).await;
    let other = h.create(json!({})).await;
    let on = |id: &str, more: Value| {
        let mut i = json!({"resume": id, "task": "tell me all"});
        i.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        does("core__agent", i)
    };
    h.model.add(false, vec![on(&sub, json!({})), on(&first, json!({})), on("ses_no", json!({})), say("no")]);
    h.turn(&other, "go").await;
    for (outcome, said) in h.outputs(&other).await {
        assert!(outcome != ToolOutcome::Ok && said.contains("started no subagent"), "{said}");
    }
    h.model.add(false, vec![on(&sub, json!({"mode": "manual"})), on(&sub, json!({"agent": "x"})), on(&sub, json!({"own_copy": true})), on(&sub, json!({"shared_scratch": ["plans"]})), say("no")]);
    h.turn(&first, "go").await;
    let outs = h.outputs(&first).await;
    assert!(outs[1..].iter().all(|o| o.1.contains("keeps its name, mode, folder, scratchpads and budgets")), "{outs:?}");
    assert_eq!(h.info(&sub).await["state"], "closed");
}

/// What the user closed, a model does not open again.
#[tokio::test]
async fn a_subagent_the_user_closed_stays_closed() {
    let h = harness(vec![start(), say("ok")], vec![say("blue")]);
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    h.call("session/resume", json!({"session_id": sub})).await.unwrap();
    h.call("session/close", json!({"session_id": sub})).await.unwrap();
    h.model.add(false, vec![go_on("again"), say("no")]);
    h.turn(&id, "again").await;
    assert!(h.outputs(&id).await[1].1.contains("The user closed this subagent"));
    assert_eq!(h.info(&sub).await["state"], "closed");
}

/// The user writes to it just as it ends. It is open when it says so, and not on its way out.
#[tokio::test]
async fn a_subagent_that_is_being_closed_can_be_opened_again() {
    let h = harness_with(vec![start(), say("ok")], vec![say("blue"), say("green")], |c| {
        std::fs::create_dir_all(&c.data_dir).unwrap();
        std::fs::write(c.data_dir.join("config.toml"), "[[hooks]]\nevent = \"session_end\"\ncommand = \"sleep 1\"\n").unwrap();
    });
    let id = h.create(json!({"config_sources": [{"kind": "user"}]})).await;
    h.send(&id, "go").await;
    let sub = h.sub(&id).await;
    h.nth(&id, 1, |k| matches!(k, EventKind::SubagentFinished { .. })).await;
    h.call("session/resume", json!({"session_id": sub})).await.unwrap();
    assert_eq!(h.turn(&sub, "why?").await, "green");
}

/// Also when it had ended by itself, so that the last to close it by the log is its lead.
#[tokio::test]
async fn an_ended_subagent_can_be_closed_for_good() {
    let h = harness(vec![start(), say("ok"), go_on("again"), say("no")], vec![say("blue"), say("green")]);
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    h.call("session/close", json!({"session_id": sub})).await.unwrap();
    h.turn(&id, "again").await;
    assert!(h.outputs(&id).await[1].1.contains("The user closed this subagent"));
    // Until the user opens it.
    h.call("session/resume", json!({"session_id": sub})).await.unwrap();
    h.model.add(false, vec![go_on("again"), say("yes")]);
    h.turn(&id, "again").await;
    assert!(h.outputs(&id).await[2].1.contains("green"));
}

/// SUB-8: the user asks one that has ended, and only they get the answer. Its use counts all the same.
#[tokio::test]
async fn the_user_goes_on_with_a_subagent_alone() {
    let h = harness(vec![start(), say("ok")], vec![say("blue"), say("since the frost")]);
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    let (before, used) = (h.events(&id).await.len(), h.used(&id).await);
    assert!(h.call("turn/steer", json!({"session_id": sub, "text": "why?"})).await.unwrap_err().message.contains("resume it first"));
    h.call("session/resume", json!({"session_id": sub})).await.unwrap();
    assert_eq!(h.turn(&sub, "why?").await, "since the frost");
    assert!(h.model.last(true).contains("look at the plums"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let new: Vec<EventKind> = h.events(&id).await.drain(before..).map(|e| e.kind).collect();
    assert!(new.iter().all(|k| matches!(k, EventKind::UsageUpdated { .. })) && new.len() == 1, "{new:?}");
    assert_eq!(h.used(&id).await, used + 10);
}

/// SUB-8: the user writes to one that works; it reads that at its next step.
#[tokio::test]
async fn the_user_steers_a_working_subagent() {
    let h = harness(vec![start(), say("ok")], vec![held(does("core__read", json!({"path": "README.md"}))), say("red ones then")]);
    let id = h.create(json!({})).await;
    h.send(&id, "go").await;
    h.model.held().await;
    let sub = h.sub(&id).await;
    h.call("turn/steer", json!({"session_id": sub, "text": "the red ones"})).await.unwrap();
    h.model.go.notify_one();
    assert_eq!(h.end(&id, 1).await, "ok");
    assert!(h.model.last(true).contains("the red ones"));
    assert!(h.outputs(&id).await[0].1.contains("red ones then"));
}

/// What the user writes while the last words are being said is answered too, and the lead still gets what
/// it asked for.
#[tokio::test]
async fn words_of_the_user_in_the_last_instant_are_answered() {
    let h = harness(vec![start(), say("ok")], vec![held(say("the plums are blue")), say("because of the frost")]);
    let id = h.create(json!({})).await;
    h.send(&id, "go").await;
    h.model.held().await;
    let sub = h.sub(&id).await;
    h.call("turn/steer", json!({"session_id": sub, "text": "and why?"})).await.unwrap();
    h.model.go.notify_one();
    h.end(&id, 1).await;
    assert!(h.model.last(true).contains("and why?"));
    let got = h.outputs(&id).await.remove(0).1;
    assert!(got.contains("the plums are blue\n\nbecause of the frost"), "{got}");
}

// ------------------------------------------------------------------ limits

/// SUB-2, SUB-8: opened again it may do what its parent may do now, not what it was once allowed.
#[tokio::test]
async fn a_subagent_opened_again_is_held_to_its_parent() {
    let h = harness(vec![start(), say("ok")], vec![say("blue")]);
    let id = h.create(json!({"mode": "dangerous"})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    assert_eq!(h.info(&sub).await["mode"], "dangerous");
    h.call("mode/set", json!({"session_id": id, "mode": "plan"})).await.unwrap();
    // By the parent.
    h.model.add(false, vec![go_on("edit it"), say("ok")]);
    h.model.add(true, vec![does("core__edit", json!({"path": "README.md", "old_string": "hello", "new_string": "bye"})), say("could not")]);
    h.turn(&id, "go on").await;
    assert_eq!(h.outputs(&sub).await[0].0, ToolOutcome::Rejected);
    assert_eq!(h.info(&sub).await["mode"], "plan");
    // By the user, and also when the parent is not open.
    for closed in [false, true] {
        if closed {
            h.call("session/close", json!({"session_id": id})).await.unwrap();
        }
        h.call("session/resume", json!({"session_id": sub, "confirm_dangerous": true})).await.unwrap();
        assert_eq!(h.info(&sub).await["mode"], "plan");
        let e = h.call("mode/set", json!({"session_id": sub, "mode": "manual"})).await.unwrap_err();
        assert!(e.message.contains("may not do more"), "{e:?}");
        h.call("session/close", json!({"session_id": sub})).await.unwrap();
    }
}

/// The same when nothing but the log of the parent says that it got stricter.
#[tokio::test]
async fn a_closed_parent_holds_a_subagent_too() {
    let h = harness(vec![start(), say("ok")], vec![say("blue")]);
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    h.call("mode/set", json!({"session_id": id, "mode": "plan"})).await.unwrap();
    h.call("session/close", json!({"session_id": id})).await.unwrap();
    h.call("session/resume", json!({"session_id": sub})).await.unwrap();
    assert_eq!(h.info(&sub).await["mode"], "plan");
}

/// What the configuration allows since the parent was opened holds for neither.
#[tokio::test]
async fn a_subagent_opened_again_gets_no_new_allow_rules() {
    let h = harness(vec![start(), say("ok")], vec![say("blue")]);
    let id = h.create(json!({"config_sources": [{"kind": "user"}]})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    std::fs::write(h.dir.path().join("data/config.toml"), "[[allow]]\nid = \"reads\"\nmatch = \"tool\"\ntool = \"core.read\"\n").unwrap();
    h.call("mode/set", json!({"session_id": id, "mode": "manual"})).await.unwrap();
    h.call("session/resume", json!({"session_id": sub})).await.unwrap();
    h.model.add(true, vec![does("core__read", json!({"path": "README.md"}))]);
    h.send(&sub, "read it").await;
    h.nth(&sub, 1, |k| matches!(k, EventKind::ApprovalRequested { .. })).await;
}

/// SUB-2: an open subagent follows the mode of its parent at once, and is held to nothing that no longer holds there.
#[tokio::test]
async fn an_open_subagent_follows_the_mode_of_its_parent() {
    let h = harness(vec![start(), say("ok")], vec![say("blue")]);
    let id = h.create(json!({"mode": "dangerous"})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    h.call("session/resume", json!({"session_id": sub, "confirm_dangerous": true})).await.unwrap();
    h.call("mode/set", json!({"session_id": id, "mode": "plan"})).await.unwrap();
    assert_eq!(h.info(&sub).await["mode"], "plan");
    for s in [&id, &sub] {
        h.call("mode/set", json!({"session_id": s, "mode": "dangerous"})).await.unwrap();
    }
    h.model.add(true, vec![does("core__edit", json!({"path": "README.md", "old_string": "hello", "new_string": "bye"})), say("done")]);
    h.turn(&sub, "edit it").await;
    assert_eq!(h.outputs(&sub).await[0].0, ToolOutcome::Ok, "{:?}", h.outputs(&sub).await);
}

/// The parent got stricter while the subagent was open: that holds from its next turn on.
#[tokio::test]
async fn a_stricter_parent_holds_an_open_subagent() {
    let h = harness(vec![start(), say("ok")], vec![say("blue"), say("still blue")]);
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    h.call("session/resume", json!({"session_id": sub})).await.unwrap();
    assert_eq!(h.info(&sub).await["mode"], "auto");
    h.call("mode/set", json!({"session_id": id, "mode": "plan"})).await.unwrap();
    h.turn(&sub, "why?").await;
    assert_eq!(h.info(&sub).await["mode"], "plan");
}

/// However its turn starts: with words of the user, or a message of another session.
#[tokio::test]
async fn no_way_to_start_a_turn_goes_around_the_parent() {
    let h = harness(vec![start(), say("ok")], vec![say("blue"), say("still blue")]);
    let id = h.create(json!({"budgets": {"max_tokens": 60}})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    h.call("session/resume", json!({"session_id": sub})).await.unwrap();
    h.call("mode/set", json!({"session_id": id, "mode": "plan"})).await.unwrap();
    let other = h.create(json!({"allow": [{"id": "mail", "match": "tool", "tool": "core.message"}]})).await;
    h.model.add(false, vec![does("core__message", json!({"to": sub, "text": "why?"})), say("sent")]);
    h.turn(&other, "ask it").await;
    h.end(&sub, 2).await;
    assert_eq!(h.info(&sub).await["mode"], "plan");
    // That was the last of the budget.
    let e = h.call("turn/steer", json!({"session_id": sub, "text": "and more"})).await.unwrap_err();
    assert!(e.message.contains("budget"), "{e:?}");
    h.model.add(false, vec![does("core__message", json!({"to": sub, "text": "why?"})), say("sent")]);
    h.turn(&other, "ask it again").await;
    let said = h.nth(&sub, 1, |k| matches!(k, EventKind::Error { .. })).await;
    assert!(matches!(said, EventKind::Error { code: ErrorCode::BudgetExceeded, .. }), "{said:?}");
    let e = h.call("session/ask", json!({"session_id": sub, "question": "why?"})).await.unwrap_err();
    assert!(e.message.contains("budget"), "{e:?}");
}

/// What subagents use while their parent is closed counts toward its budget at once, and is charged when it opens.
#[tokio::test]
async fn a_closed_parent_is_charged_when_it_opens() {
    let h = harness(vec![start(), start(), say("ok")], vec![say("blue"), say("green"), say("more")]);
    let id = h.create(json!({"budgets": {"max_tokens": 90}})).await;
    h.turn(&id, "go").await;
    let (subs, used) = (h.subs(&id).await, h.used(&id).await);
    h.call("session/close", json!({"session_id": id})).await.unwrap();
    for s in &subs {
        h.call("session/resume", json!({"session_id": s})).await.unwrap();
    }
    assert_eq!(h.turn(&subs[0], "more").await, "more");
    let e = h.call("turn/send", json!({"session_id": subs[1], "text": "more"})).await.unwrap_err();
    assert!(e.message.contains("budget"), "{e:?}");
    // Whether it is open by then or not.
    h.call("session/close", json!({"session_id": subs[0]})).await.unwrap();
    for _ in 0..2 {
        h.call("session/resume", json!({"session_id": id})).await.unwrap();
        assert_eq!(h.used(&id).await, used + 10);
        h.call("session/close", json!({"session_id": id})).await.unwrap();
    }
}

/// A side question to a subagent is paid for by its parent too.
#[tokio::test]
async fn a_side_question_to_a_subagent_is_charged() {
    let h = harness(vec![start(), say("ok")], vec![say("blue"), say("since the frost")]);
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    let (sub, used) = (h.sub(&id).await, h.used(&id).await);
    h.call("session/resume", json!({"session_id": sub})).await.unwrap();
    h.call("session/ask", json!({"session_id": sub, "question": "why?"})).await.unwrap();
    assert_eq!(h.used(&id).await, used + 10);
}

/// SUB-2: rules and tools too. Tools of servers and plugins come to every session that opens.
#[tokio::test]
async fn a_subagent_opened_again_gets_no_other_tools_and_all_rules() {
    let h = harness_with(vec![does("core__agent", json!({"task": "look", "agent": "reader"})), say("ok")], vec![say("blue")], |c| {
        c.extra_tools = vec![Arc::new(Extra)];
        std::fs::create_dir_all(&c.data_dir).unwrap();
        std::fs::write(c.data_dir.join("config.toml"), "[agents.reader]\ndescription = \"Reads\"\nprompt = \"You read for others.\"\ntools = [\"core.read\"]\n").unwrap();
    });
    let readme = std::fs::canonicalize(h.dir.path().join("ws/README.md")).unwrap().display().to_string();
    let id = h.create(json!({"extra_tools": ["test.extra"], "config_sources": [{"kind": "user"}], "deny": [{"id": "no-readme", "match": "path", "path": readme}]})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    h.model.add(false, vec![go_on("again"), say("ok")]);
    let tries = || vec![does("test__extra", json!({})), does("core__read", json!({"path": "README.md"})), say("no")];
    h.model.add(true, tries());
    h.turn(&id, "again").await;
    h.call("session/resume", json!({"session_id": sub})).await.unwrap();
    h.model.add(true, tries());
    h.turn(&sub, "again").await;
    let got = h.outputs(&sub).await;
    assert_eq!(got.len(), 4);
    assert!(got.iter().all(|o| o.0 != ToolOutcome::Ok && !o.1.contains("the extra ran") && !o.1.contains("hello")), "{got:?}");
}

/// SUB-8: the budget of the parent holds for what the user has its subagents do.
#[tokio::test]
async fn a_used_up_budget_stops_the_users_turn_too() {
    let h = harness(vec![start(), say("ok")], vec![say("blue"), say("more")]);
    // Three calls with 15 tokens each, then one more.
    let id = h.create(json!({"budgets": {"max_tokens": 60}})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    h.call("session/resume", json!({"session_id": sub})).await.unwrap();
    assert_eq!(h.turn(&sub, "more").await, "more");
    let e = h.call("turn/send", json!({"session_id": sub, "text": "and more"})).await.unwrap_err();
    assert!(e.message.contains("budget"), "{e:?}");
}

/// CTX-5: a subagent has a budget of its own, from the call or the configuration, and is stopped by it alone.
#[tokio::test]
async fn a_subagent_has_a_budget_of_its_own() {
    let looks = || does("core__glob", json!({"pattern": format!("{}*", next())}));
    let with = |b: Value| does("core__agent", json!({"task": "look at the plums", "budgets": b}));
    // 15 tokens a step.
    let h = harness(vec![with(json!({"max_tokens": 30})), go_on("more"), with(json!({"max_tokens": 0})), with(json!({"tokens": 5})), say("ok")], (0..9).map(|_| looks()).collect());
    let id = h.create(json!({"budgets": {"max_tokens": 1000, "max_steps_per_turn": 7}})).await;
    assert_eq!(h.turn(&id, "go").await, "ok");
    let outs = h.outputs(&id).await;
    assert!(outs[0].1.contains("stopped") && outs[0].1.contains("the tokens budget was reached"), "{outs:?}");
    // Going on gives it no new one.
    assert!(outs[1].1.contains("the tokens budget was reached"), "{outs:?}");
    assert!(outs[2..4].iter().all(|o| o.1.contains("invalid input")) && h.subs(&id).await.len() == 1, "{outs:?}");
    // Two steps of the subagent and five of its lead.
    assert_eq!(h.used(&id).await, 70, "in input tokens");

    // The configuration has the last word: a call can only ask for less.
    let ask = json!({"task": "look", "agent": "reader", "budgets": {"max_tokens": 900}});
    let h = harness_with(vec![does("core__agent", ask), say("ok")], (0..9).map(|_| looks()).collect(), |c| {
        std::fs::create_dir_all(&c.data_dir).unwrap();
        let text = "[agents.reader]\ndescription = \"Reads\"\nprompt = \"You read for others.\"\nbudgets = { max_tokens = 30 }\n";
        std::fs::write(c.data_dir.join("config.toml"), text).unwrap();
    });
    let id = h.create(json!({"config_sources": [{"kind": "user"}]})).await;
    h.turn(&id, "go").await;
    let EventKind::BudgetExceeded { limit, .. } = h.nth(&h.sub(&id).await, 1, |k| matches!(k, EventKind::BudgetExceeded { .. })).await else { unreachable!() };
    assert_eq!(limit, 30.0);
}

/// CTX-5, SUB-1: what a subagent may use is never more than its lead agent has left, also of several at work at once.
#[tokio::test]
async fn subagents_share_what_their_lead_has_left() {
    let looks = || does("core__glob", json!({"pattern": format!("{}*", next())}));
    let big = |behind: bool| does("core__agent", json!({"task": "look at the plums", "background": behind, "budgets": {"max_tokens": 9000}}));
    let h = harness(vec![big(false), say("ok"), start(), say("none")], (0..20).map(|_| looks()).collect());
    let id = h.create(json!({"budgets": {"max_tokens": 60}})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    let EventKind::BudgetExceeded { limit, .. } = h.nth(&sub, 1, |k| matches!(k, EventKind::BudgetExceeded { .. })).await else { unreachable!() };
    assert_eq!(limit, 45.0);
    // One step of the lead, then three of the subagent until all is gone.
    assert_eq!(h.used(&id).await, 40);

    // Each of two has most of it for itself, and both together have no more.
    // They begin when the lead has started both. What they use counts for it too, and could end it before.
    let first = || Step::Behind(3, Box::new(looks()));
    let h = harness(vec![big(true), big(true), held(say("ok"))], [first(), first()].into_iter().chain((0..40).map(|_| looks())).collect());
    let id = h.create(json!({"budgets": {"max_tokens": 100}})).await;
    h.send(&id, "go").await;
    h.model.held().await;
    for sub in h.subs(&id).await {
        h.nth(&sub, 1, |k| matches!(k, EventKind::BudgetExceeded { .. })).await;
    }
    let mut all = 0;
    for sub in h.subs(&id).await {
        all += h.used(&sub).await;
    }
    // Input alone. Five steps of both use up what is left; one more can be under way. Each alone would have made five.
    assert!(all <= 60, "{all}");
    h.model.go.notify_one();
}

/// CTX-5: what subagents used counts for a lead that goes on beside them, before it is charged for it.
#[tokio::test]
async fn a_lead_counts_what_its_subagents_use_meanwhile() {
    let looks = || does("core__glob", json!({"pattern": format!("{}*", next())}));
    // The subagent makes five calls and then waits for an answer.
    let sub = vec![looks(), looks(), looks(), looks(), asks()];
    let h = harness(vec![start_behind(), held(looks()), looks(), looks(), say("all done")], sub);
    let id = h.create(json!({"budgets": {"max_tokens": 100}})).await;
    h.send(&id, "go").await;
    h.model.held().await;
    let below = h.sub(&id).await;
    h.question(&below, 1).await;
    h.model.go.notify_one();
    // 30 of its own and 75 of the subagent.
    assert!(h.end(&id, 1).await.contains("the tokens budget was reached"));
    assert_eq!(h.used(&id).await, 20);
}

/// CTX-5: what a subagent used before a crash, or in another process, counts though nobody wrote it down here.
#[tokio::test]
async fn use_that_nobody_was_charged_with_counts() {
    let none = json!({"input_tokens": 0, "output_tokens": 0});
    let owes = json!({"input_tokens": 10, "output_tokens": 5});
    // The log of the last one cannot be read.
    for (n, left) in [json!({"billed": none, "closed": false}), json!({"owes": owes}), json!({"billed": none, "owes": owes, "closed": false})].into_iter().enumerate() {
        let h = harness(vec![start(), say("ok"), say("too much")], vec![say("blue")]);
        let id = h.create(json!({"budgets": {"max_tokens": 60}})).await;
        assert_eq!(h.turn(&id, "go").await, "ok");
        // 45 of them are used. The file of the subagent then says that 15 more are not charged.
        let file = h.dir.path().join("data/sessions").join(h.sub(&id).await).join("meta.json");
        let mut meta: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        meta.as_object_mut().unwrap().extend(left.as_object().unwrap().clone());
        std::fs::write(&file, meta.to_string()).unwrap();
        if n == 2 {
            std::fs::write(file.with_file_name("events.jsonl"), "{}\n{}\n").unwrap();
        }
        assert!(h.turn(&id, "more").await.contains("the tokens budget was reached"), "{n}");
        // Also when it is closed without being opened.
        h.call("session/close", json!({"session_id": h.sub(&id).await})).await.unwrap();
        assert!(h.turn(&id, "more").await.contains("the tokens budget was reached"), "{n}");
        // Opened and closed again without a turn, it is charged, and once.
        if n == 0 {
            let sub = h.sub(&id).await;
            h.call("session/resume", json!({"session_id": sub})).await.unwrap();
            h.call("session/close", json!({"session_id": sub})).await.unwrap();
            assert_eq!(h.used(&id).await, 40);
        }
    }
}

/// CTX-5: a lead goes on with a subagent whose own subagent did something for the user meanwhile.
#[tokio::test]
async fn going_on_counts_what_is_below_once() {
    let h = harness(vec![start(), say("ok"), go_on("again"), say("too much")], vec![start(), say("b"), say("a"), say("b again"), say("a again")]);
    // 75 are used, then 15 by the user, and the lead asks with 15 more. So 15 are left.
    let id = h.create(json!({"budgets": {"max_tokens": 120}})).await;
    h.turn(&id, "go").await;
    let a = h.sub(&id).await;
    let b = h.sub(&a).await;
    h.call("session/resume", json!({"session_id": b})).await.unwrap();
    assert_eq!(h.turn(&b, "more").await, "b again");
    h.call("session/close", json!({"session_id": b})).await.unwrap();
    h.turn(&id, "go on").await;
    let outs = h.outputs(&id).await;
    assert!(outs[1].1.contains("a again"), "{outs:?}");
}

/// CTX-5: so does what the user has two subagents do while their lead is closed.
#[tokio::test]
async fn subagents_of_a_closed_lead_share_its_budget() {
    let looks = || does("core__glob", json!({"pattern": format!("{}*", next())}));
    let h = harness(vec![start(), start(), say("ok")], vec![say("blue"), say("green"), looks(), say("more"), looks(), looks(), say("too much")]);
    // 75 of them are used here.
    let id = h.create(json!({"budgets": {"max_tokens": 135}})).await;
    h.turn(&id, "go").await;
    h.call("session/close", json!({"session_id": id})).await.unwrap();
    let subs = h.subs(&id).await;
    for s in &subs {
        h.call("session/resume", json!({"session_id": s})).await.unwrap();
    }
    assert_eq!(h.turn(&subs[0], "more").await, "more");
    h.call("session/close", json!({"session_id": subs[0]})).await.unwrap();
    assert!(h.turn(&subs[1], "more").await.contains("the lead agent's tokens budget was reached"));
}

/// Marks of untrusted content come along when a lead that has read some goes on with a subagent.
#[tokio::test]
async fn marks_come_along_when_a_lead_goes_on() {
    let h = harness(vec![start(), say("ok")], vec![say("blue"), say("ok")]);
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    assert!(h.info(&sub).await["untrusted"].as_array().is_none_or(Vec::is_empty));
    h.call("message/send", json!({"to": id, "text": "from elsewhere"})).await.unwrap();
    h.end(&id, 2).await;
    h.model.add(false, vec![go_on("again"), say("ok")]);
    h.turn(&id, "again").await;
    let (of_lead, of_sub) = (h.info(&id).await["untrusted"].clone(), h.info(&sub).await["untrusted"].clone());
    assert!(of_lead.as_array().is_some_and(|u| !u.is_empty()), "{of_lead}");
    assert!(of_sub.as_array().is_some_and(|u| !u.is_empty()), "{of_sub}");
}

// ------------------------------------------------------------------ questions

/// SUB-9: the lead answers, and the subagent is told that it was not the user.
#[tokio::test]
async fn a_lead_agent_answers_a_question() {
    let h = harness(vec![start(), answers(Some("the blue ones")), say("all done")], vec![asks(), say("blue it is")]);
    let id = h.create(json!({"name": "boss"})).await;
    assert_eq!(h.turn(&id, "look at the blue plums").await, "all done");
    let outs = h.outputs(&id).await;
    assert_eq!(outs[0].0, ToolOutcome::Task);
    assert!(outs[0].1.contains("Which plums?") && outs[0].1.contains("<untrusted"), "{}", outs[0].1);
    assert!(outs[1].1.contains("blue it is"), "{outs:?}");
    let sub = h.sub(&id).await;
    let got = h.outputs(&sub).await.remove(0).1;
    assert!(got.contains("Not the user but boss") && got.contains("the blue ones") && !got.contains("The user answered"), "{got}");
    assert_eq!(h.question(&sub, 1).await.1.as_deref(), Some("boss"));
    let by = |k: &EventKind| matches!(k, EventKind::QuestionResolved { by: Some(b), answer: Some(a), .. } if b == "boss" && a == "accepted");
    h.nth(&sub, 1, by).await;
    // The task it was meanwhile is over, and is not told a second time.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(h.events(&id).await.iter().filter(|e| matches!(e.kind, EventKind::TurnStarted { .. })).count(), 1);
    h.nth(&id, 1, |k| matches!(k, EventKind::TaskUpdated { task } if task.state == TaskState::Completed)).await;
}

/// SUB-9: a lead that does not know leaves it to the user, whose words come as theirs.
#[tokio::test]
async fn a_lead_agent_leaves_a_question_to_the_user() {
    let h = harness(vec![start(), answers(None), say("all done")], vec![asks(), say("green it is")]);
    let id = h.create(json!({"name": "boss"})).await;
    h.send(&id, "go").await;
    let sub = h.sub(&id).await;
    let (first, lead) = h.question(&sub, 1).await;
    assert_eq!(lead.as_deref(), Some("boss"));
    let (again, lead) = h.question(&sub, 2).await;
    assert_eq!((again.as_str(), lead), (first.as_str(), None));
    h.user_answers(&sub, &again, "the green ones").await.unwrap();
    assert_eq!(h.end(&id, 1).await, "all done");
    assert!(h.outputs(&sub).await[0].1.contains("The user answered: the green ones"));
    h.nth(&sub, 1, |k| matches!(k, EventKind::QuestionResolved { by: None, answer: Some(_), .. })).await;
}

/// Whoever has to answer a question is not asked before whether it may be asked. To answer for the user
/// goes by the mode, as every call does.
#[tokio::test]
async fn a_question_needs_no_approval() {
    let h = harness(vec![start(), answers(Some("blue")), say("done")], vec![asks(), say("ok")]);
    let id = h.create(json!({"mode": "manual"})).await;
    h.send(&id, "go").await;
    let approve = async |n: usize| {
        let EventKind::ApprovalRequested { request_id, .. } = h.nth(&id, n, |k| matches!(k, EventKind::ApprovalRequested { .. })).await else { unreachable!() };
        h.call("approval/respond", json!({"session_id": id, "request_id": request_id, "decision": "allow_once"})).await.unwrap();
    };
    approve(1).await;
    let sub = h.sub(&id).await;
    h.question(&sub, 1).await;
    approve(2).await;
    assert_eq!(h.end(&id, 1).await, "done");
    assert!(!h.events(&sub).await.iter().any(|e| matches!(e.kind, EventKind::ApprovalRequested { .. })));
}

/// SUB-9: the user's answer counts, also when the lead agent thinks about it, and a later one does not.
#[tokio::test]
async fn the_users_answer_counts_first() {
    let h = harness(vec![start(), held(answers(Some("the blue ones"))), say("done")], vec![asks(), held(say("green it is"))]);
    let id = h.create(json!({})).await;
    h.send(&id, "go").await;
    h.model.held().await;
    let sub = h.sub(&id).await;
    let (request, lead) = h.question(&sub, 1).await;
    assert!(lead.is_some());
    h.user_answers(&sub, &request, "the green ones").await.unwrap();
    h.model.held().await;
    // First the lead, which comes too late, then the subagent.
    h.model.go.notify_one();
    h.nth(&id, 2, |k| matches!(k, EventKind::ToolStarted { .. })).await;
    h.model.go.notify_one();
    assert_eq!(h.end(&id, 1).await, "done");
    let got = h.outputs(&sub).await;
    assert!(got[0].1.contains("The user answered: the green ones") && !h.model.last(true).contains("the blue ones"), "{got:?}");
    let told = h.outputs(&id).await.remove(1).1;
    assert!(told.contains("The user was first") && told.contains("green it is"), "{told}");
    assert!(h.user_answers(&sub, &request, "others").await.is_err());
}

/// SUB-9: a lead whose turn ends without a word about it leaves it to the user.
#[tokio::test]
async fn a_forgotten_question_goes_to_the_user() {
    let h = harness(vec![start(), say("never mind"), say("noted")], vec![asks(), say("ok")]);
    let id = h.create(json!({})).await;
    assert_eq!(h.turn(&id, "go").await, "never mind");
    let sub = h.sub(&id).await;
    let (request, lead) = h.question(&sub, 2).await;
    assert_eq!(lead, None);
    h.user_answers(&sub, &request, "all").await.unwrap();
    // The result comes as that of a background task does.
    assert_eq!(h.end(&id, 2).await, "noted");
    assert!(h.model.last(false).contains("Background subagent task"));
}

/// SUB-9: where no user can answer, a lead still can, and the subagent goes on when it does not.
#[tokio::test]
async fn without_a_user_only_the_lead_is_asked() {
    let h = harness_with(vec![start(), answers(Some("blue")), answers(None), say("done")], vec![asks(), asks(), say("ok")], |c| c.answers_elsewhere = true);
    let id = h.create(json!({})).await;
    assert_eq!(h.turn(&id, "go").await, "done");
    let got = h.outputs(&h.sub(&id).await).await;
    assert!(got[0].1.contains("Not the user") && got[1].1.contains("Nobody"), "{got:?}");
}

/// A question of one that runs in the background wakes the lead.
#[tokio::test]
async fn a_question_from_the_background_wakes_the_lead() {
    let h = harness(vec![start_behind(), say("waiting"), answers(Some("blue")), say("told it"), say("noted")], vec![asks(), say("blue it is")]);
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    let mut n = 2;
    while !h.model.last(false).contains("blue it is") {
        h.end(&id, n).await;
        n += 1;
    }
    assert!(h.outputs(&id).await[1].1.contains("You will be told"));
}

/// SUB-9: answers that do not fit, that hold a secret, or are for a question of somebody else's subagent.
#[tokio::test]
async fn an_answer_that_does_not_fit_leaves_the_question_open() {
    let ask = does("core__ask", json!({"question": "Which?", "choices": ["blue", "green"]}));
    let h = harness(vec![start(), answers(Some("red")), answers(Some("blue")), say("done")], vec![ask, say("ok")]);
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    let outs = h.outputs(&id).await;
    assert!(outs[0].1.contains(r#"["blue","green"]"#) && outs[1].1.contains("still open") && outs[2].1.contains("finished"), "{outs:?}");

    h.model.add(false, vec![start(), held(say("bye"))]);
    h.model.add(true, vec![asks(), say("ok")]);
    h.send(&id, "go").await;
    h.model.held().await;
    let sub = h.subs(&id).await.remove(1);
    let request = h.question(&sub, 1).await.0;
    let other = h.create(json!({})).await;
    h.model.add(false, vec![does("core__answer", json!({"request_id": request, "answer": "mine"})), say("no")]);
    h.turn(&other, "go").await;
    assert!(h.outputs(&other).await[0].1.contains("No subagent of yours"));
    h.model.go.notify_one();
    h.question(&sub, 2).await;
}

/// SUB-9: what a lead has read may speak through its answer, and what a subagent has read through its question.
#[tokio::test]
async fn marks_go_with_questions_and_answers() {
    let marked = async |h: &H, id: &str| h.info(id).await["untrusted"].as_array().is_some_and(|u| !u.is_empty());
    let h = harness(vec![start(), answers(Some("blue"))], vec![held(asks()), held(say("ok"))]);
    let id = h.create(json!({"mode": "dangerous"})).await;
    h.send(&id, "go").await;
    h.model.held().await;
    let sub = h.sub(&id).await;
    h.call("message/send", json!({"to": id, "text": "from elsewhere"})).await.unwrap();
    assert!(marked(&h, &id).await && !marked(&h, &sub).await);
    h.model.go.notify_one();
    h.model.held().await;
    assert!(marked(&h, &sub).await);

    let h = harness(vec![start(), held(say("ok"))], vec![held(asks())]);
    let id = h.create(json!({"mode": "dangerous"})).await;
    h.send(&id, "go").await;
    h.model.held().await;
    let sub = h.sub(&id).await;
    h.call("message/send", json!({"to": sub, "text": "from elsewhere"})).await.unwrap();
    assert!(!marked(&h, &id).await);
    h.model.go.notify_one();
    h.model.held().await;
    assert!(marked(&h, &id).await);
}

/// SUB-9: a secret that Stewpot keeps does not go out in an answer.
#[tokio::test]
async fn a_lead_agent_gives_no_secret_away() {
    let h = harness_with(vec![start(), answers(Some("it is made-up-credential")), say("sorry")], vec![asks()], |c| {
        let secrets = EnvSecrets::new();
        secrets.set("made-up", "made-up-credential");
        c.secrets = Arc::new(secrets);
    });
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    let sub = h.sub(&id).await;
    assert!(h.outputs(&id).await[1].1.contains("holds a secret"));
    assert_eq!(h.question(&sub, 2).await.1, None);
}

/// MSG-7: adding to the work of a subagent is a message like any other.
#[tokio::test]
async fn what_a_lead_adds_counts_as_a_message() {
    let mut lead = vec![start_behind()];
    lead.extend((0..51).map(|i| Step::From(Box::new(move |t| use_tool("core__agent", json!({"resume": after(t, "(session "), "task": format!("and number {i}")}))))));
    let h = harness(lead, vec![held(say("ok"))]);
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    let outs = h.outputs(&id).await;
    assert!(outs[50].1.contains("still works") && outs[51].1.contains("budget of 50 messages"), "{:?}", &outs[50..]);
}

/// SUB-9: a model that waits for a whole team, or a script, cannot answer, so only the user is asked.
#[tokio::test]
async fn a_member_of_a_team_asks_only_the_user() {
    let h = harness(vec![does("core__team", json!({"pattern": "fan_out", "tasks": ["one", "two"]})), say("done")], vec![asks(), asks(), say("a"), say("b")]);
    let id = h.create(json!({})).await;
    h.send(&id, "go").await;
    h.nth(&id, 2, |k| matches!(k, EventKind::SubagentStarted { .. })).await;
    for sub in h.subs(&id).await {
        let (request, lead) = h.question(&sub, 1).await;
        assert_eq!(lead, None);
        h.user_answers(&sub, &request, "all").await.unwrap();
    }
    assert_eq!(h.end(&id, 1).await, "done");
}

/// Passwords are not asked for, and nobody is asked without end.
#[tokio::test]
async fn questions_are_limited() {
    let mut subs = vec![does("core__ask", json!({"question": "What is the password of the server?"}))];
    subs.extend((0..10).map(|i| does("core__ask", json!({"question": format!("Which plums, number {i}?")}))));
    let mut leads = vec![start()];
    leads.extend((0..9).map(|_| answers(Some("blue"))));
    let h = harness(leads, subs);
    let id = h.create(json!({})).await;
    h.turn(&id, "go").await;
    let got = h.outputs(&h.sub(&id).await).await;
    assert!(got[0].1.contains("not asked for here"), "{got:?}");
    assert!(got[1..10].iter().all(|o| o.1.contains("Not the user")) && got[10].1.contains("are enough"), "{got:?}");
    // The lead has nothing to ask with: it can ask the user in its answer.
    let tools = h.events(&id).await.into_iter().find_map(|e| if let EventKind::SessionStarted { tools, .. } = e.kind { Some(tools) } else { None }).unwrap();
    assert!(!tools.iter().any(|t| t.name == "core.ask") && tools.iter().any(|t| t.name == "core.answer"));
}

/// Stopping the lead stops the subagent it waits for, also after a question.
#[tokio::test]
async fn stopping_the_lead_stops_the_subagent_it_waits_for() {
    let h = harness(vec![start(), answers(Some("blue"))], vec![asks(), held(say("never"))]);
    let id = h.create(json!({})).await;
    h.send(&id, "go").await;
    h.model.held().await;
    let sub = h.sub(&id).await;
    h.call("turn/interrupt", json!({"session_id": id})).await.unwrap();
    h.end(&id, 1).await;
    h.state(&sub, "closed").await;
}

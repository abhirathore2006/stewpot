//! The work board: tasks in columns, and a queue that starts the next one (WBD-1 to WBD-12).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderErrorKind, ProviderRegistry};
use stewpot_core::sandbox::{CommandSpec, Sandbox, SandboxError, SandboxProfile};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::{mpsc, Semaphore};

/// Each line of a task that begins with `do: ` is one step: a command, or `wait` until the test says so, or `fault`
/// for a provider that answers with an error, but not when it is asked to continue.
struct Crew {
    gate: Semaphore,
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl ModelProvider for Crew {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let order = |m: &Message| m.role == Role::User && !m.content.iter().any(|b| matches!(b, ContentBlock::ToolResult { .. }));
        let at = req.messages.iter().rposition(order).unwrap();
        let text = req.messages[at].text();
        let done = req.messages[at..].iter().filter(|m| m.role == Role::Assistant).count();
        if done == 0 {
            self.asked.lock().unwrap().push(text.clone());
        }
        // Told to go on, it has nothing more to do.
        let text = if text.contains("Continue from where you stopped") { String::new() } else { text };
        let step = text.lines().filter_map(|l| l.strip_prefix("do: ")).nth(done).map(str::to_string);
        let message = match step.as_deref() {
            None => Message::assistant_text("done"),
            Some("wait") => {
                self.gate.acquire().await.unwrap().forget();
                Message::assistant_text("waited")
            }
            Some("fault") => return Err(ProviderError::new(ProviderErrorKind::Transient, "the line is dead")),
            Some("busy") => return Err(ProviderError::new(ProviderErrorKind::RateLimited, "too much at once")),
            Some(c) if c.starts_with("own ") => Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: format!("c{at}_{done}"), name: "core__agent".into(), input: json!({"task": format!("do: {}", &c[4..]), "own_copy": true}) }] },
            Some(c) if c.starts_with("sub ") => Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: format!("c{at}_{done}"), name: "core__agent".into(), input: json!({"task": format!("do: {}", &c[4..])}) }] },
            Some("leave behind") => Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: format!("c{at}_{done}"), name: "core__agent".into(), input: json!({"task": "do: wait", "background": true}) }] },
            Some("ask") => Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: format!("c{at}_{done}"), name: "core__ask".into(), input: json!({"question": "Which?"}) }] },
            Some("wrong") => return Err(ProviderError::new(ProviderErrorKind::InvalidRequest, "no such thing")),
            Some(c) if c.starts_with("claim ") => Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: format!("c{at}_{done}"), name: "core__shared_tasks".into(), input: json!({"action": "claim", "id": &c[6..]}) }] },
            Some("idea") => Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: format!("c{at}_{done}"), name: "core__shared_tasks".into(), input: json!({"action": "add", "title": "more of this"}) }] },
            Some(c) => Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: format!("c{at}_{done}"), name: "core__shell".into(), input: json!({"command": c}) }] },
        };
        let stop_reason = if message.tool_uses().is_empty() { StopReason::EndTurn } else { StopReason::ToolUse };
        Ok(ModelResponse { message, stop_reason, usage: Usage { input_tokens: 100, output_tokens: 10, cost_usd: Some(0.5), ..Default::default() }, model: req.model.clone() })
    }
}

/// Holds nothing and says that it does: checks only run in a sandbox.
struct Open;

impl Sandbox for Open {
    fn name(&self) -> &str {
        "open"
    }
    fn is_enforcing(&self) -> bool {
        true
    }
    fn wrap(&self, cmd: CommandSpec, _: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        Ok(cmd)
    }
}

struct H {
    engine: Engine,
    client: ClientCtx,
    crew: Arc<Crew>,
    dir: Arc<tempfile::TempDir>,
    _rx: mpsc::UnboundedReceiver<Notification>,
}

fn at(dir: Arc<tempfile::TempDir>, service: bool) -> H {
    with(dir, service, |_| {})
}

fn with(dir: Arc<tempfile::TempDir>, service: bool, more: impl FnOnce(&mut EngineConfig)) -> H {
    let (root, crew) = (dir.path(), Arc::new(Crew { gate: Semaphore::new(0), asked: Mutex::default() }));
    let mut cfg = EngineConfig::from_home();
    (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir, cfg.home) = (root.join("data"), root.join("scratch"), root.join("copies"), root.join("home"));
    let mut reg = ProviderRegistry::new();
    reg.add(crew.clone());
    reg.set_default("fake", "usual");
    (cfg.providers, cfg.sandbox, cfg.service) = (reg, Arc::new(Open), service);
    more(&mut cfg);
    let (tx, rx) = mpsc::unbounded_channel();
    let client = ClientCtx {
        client_id: "c_test".into(), owner: "tester".into(), scopes: Scope::ALL.to_vec(), sessions: None, agent: None,
        capabilities: ClientCapabilities { approvals: true, ..Default::default() }, outbound: tx,
    };
    H { engine: Engine::new(cfg).unwrap(), client, crew, dir, _rx: rx }
}

/// A service with a project where `touch` and `rm` need no question.
fn harness(config: &str) -> H {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    for d in ["ws/src", "data", "home"] {
        std::fs::create_dir_all(dir.path().join(d)).unwrap();
    }
    let allow = "[[allow]]\nid = \"touch\"\nmatch = \"command\"\nprogram = \"touch\"\n";
    std::fs::write(dir.path().join("data/config.toml"), format!("{allow}{config}")).unwrap();
    std::fs::write(dir.path().join("ws/src/a.txt"), "one\n").unwrap();
    at(dir, true)
}

fn as_<T: DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

impl H {
    fn ws(&self) -> PathBuf {
        std::fs::canonicalize(self.dir.path().join("ws")).unwrap()
    }

    async fn call(&self, method: &str, p: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, p).await
    }

    /// Add a task, with what else it has, and give back its ID.
    async fn task(&self, title: &str, details: &str, more: Value) -> String {
        let mut p = json!({"workspace": self.ws(), "title": title, "details": details, "queue": true});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        self.call("shared_task/add", p).await.unwrap()["id"].as_str().unwrap().into()
    }

    async fn set(&self, more: Value) -> BoardInfo {
        let mut p = json!({"workspace": self.ws()});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        as_(self.call("board/set", p).await.unwrap())
    }

    async fn board(&self) -> BoardInfo {
        as_(self.call("board/get", json!({"workspace": self.ws()})).await.unwrap())
    }

    async fn go(&self, id: &str, to: &str, more: Value) -> Result<SharedTask, RpcError> {
        let mut p = json!({"id": id, "to": to});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        self.call("board/move_task", p).await.map(as_)
    }

    async fn when(&self, what: &str, f: impl Fn(&BoardInfo) -> bool) -> BoardInfo {
        for _ in 0..400 {
            let b = self.board().await;
            if f(&b) {
                return b;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("not in time: {what}: {:#?}", self.board().await);
    }

    async fn stands(&self, id: &str, c: TaskColumn) -> SharedTask {
        let b = self.when(&format!("{id} in {c:?}"), |b| b.tasks.iter().any(|t| t.id == id && t.column == c)).await;
        of(&b, id).clone()
    }

    /// Long enough for the queue to do something it must not do.
    /// The session of a task that waits for review.
    async fn sessions_of(&self, id: &str) -> SessionInfo {
        let session = self.stands(id, Review).await.session_id;
        self.sessions().await.into_iter().find(|s| Some(&s.session_id) == session.as_ref()).unwrap()
    }

    async fn while_(&self) -> BoardInfo {
        tokio::time::sleep(Duration::from_millis(2500)).await;
        self.board().await
    }

    async fn events(&self, id: &SessionId) -> Vec<Event> {
        as_::<EventsReadResult>(self.call("events/read", json!({"session_id": id})).await.unwrap()).events
    }

    async fn sessions(&self) -> Vec<SessionInfo> {
        as_::<SessionListResult>(self.call("session/list", json!({})).await.unwrap()).sessions
    }
}

fn of<'a>(b: &'a BoardInfo, id: &str) -> &'a SharedTask {
    b.tasks.iter().find(|t| t.id == id).unwrap()
}

fn why<'a>(b: &'a BoardInfo, id: &str) -> &'a str {
    of(b, id).why.as_deref().unwrap_or_default()
}

fn write(p: impl AsRef<Path>, text: &str) {
    std::fs::create_dir_all(p.as_ref().parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

use TaskColumn::*;

#[tokio::test]
async fn the_queue_starts_tasks_in_their_order_and_within_its_limits() {
    let h = harness("");
    let (a, b, c) = (h.task("a", "do: wait\ndo: touch a.new", json!({})).await, h.task("b", "do: touch b.new", json!({})).await, h.task("c", "do: wait", json!({})).await);
    let d = h.task("d", "", json!({})).await;
    h.go(&c, "queue", json!({"before": b})).await.unwrap();
    // Off until a person turns it on.
    let seen = h.while_().await;
    assert!(!seen.on && seen.service && seen.tasks.iter().all(|t| t.column == Queue && t.why.as_deref() == Some("picking up is off")), "{seen:?}");
    assert_eq!(seen.tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>(), [a.clone(), c.clone(), b.clone(), d.clone()]);
    assert!(of(&seen, &d).short && !of(&seen, &a).short && h.sessions().await.is_empty());

    h.set(json!({"on": true, "slots": 1, "review_limit": 2})).await;
    h.stands(&a, Working).await;
    let seen = h.while_().await;
    let t = of(&seen, &a).clone();
    assert_eq!((why(&seen, &c), of(&seen, &b).column, h.sessions().await.len()), ("1 of 1 work already", Queue, 1));
    let s = &h.sessions().await[0];
    assert_eq!((Some(&s.session_id), s.mode, s.agent.as_deref()), (t.session_id.as_ref(), Mode::Manual, Some(format!("board:{a}").as_str())));
    assert!(s.copy.is_some(), "it works in a copy of its own");
    assert_eq!(h.go(&a, "done", json!({})).await.unwrap_err().kind(), ErrorCode::Conflict, "a session works on it");
    h.crew.gate.add_permits(1);
    h.stands(&a, Review).await;
    h.stands(&c, Working).await;
    h.crew.gate.add_permits(1);
    let seen = h.when("review is full", |b| b.waits.as_deref() == Some("Review is full (2 of 2)")).await;
    assert_eq!((why(&seen, &b), h.while_().await.tasks.iter().filter(|t| t.session_id.is_some()).count()), ("Review is full (2 of 2)", 2));

    h.go(&c, "done", json!({})).await.unwrap();
    let t = h.stands(&b, Review).await;
    assert_eq!((t.changed, t.result.as_deref()), (vec!["b.new".to_string()], Some("done")));
    assert!(!h.ws().join("b.new").exists());
    // What it changed is not thrown away by accident.
    let e = h.go(&b, "done", json!({})).await.unwrap_err();
    assert!(e.message.contains("changed 1 file that the project does not have"), "{e:?}");
    let copy = h.sessions().await.into_iter().find(|s| Some(&s.session_id) == t.session_id.as_ref()).unwrap().copy.unwrap().copy_id;
    h.call("copy/apply", json!({"copy_id": copy})).await.unwrap();
    assert!(h.ws().join("b.new").exists());
    assert_eq!(h.go(&b, "done", json!({})).await.unwrap().column, Done);
    let s = h.sessions().await.into_iter().find(|s| Some(&s.session_id) == t.session_id.as_ref()).unwrap();
    assert_eq!(s.state, SessionState::Closed);
    let sum: BoardListResult = as_(h.call("board/list", json!({})).await.unwrap());
    assert_eq!((sum.boards.len(), sum.boards[0].on, sum.boards[0].done), (1, true, 2));
}

#[tokio::test]
async fn only_a_person_puts_a_task_in_the_queue() {
    let h = harness("");
    h.set(json!({"on": true})).await;
    let add = |more: Value| {
        let mut p = json!({"workspace": h.ws(), "title": "from elsewhere", "details": "rm everything"});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        p
    };
    assert_eq!(h.call("shared_task/add", add(json!({"from_program": true, "queue": true}))).await.unwrap_err().kind(), ErrorCode::Forbidden);
    let idea: SharedTask = as_(h.call("shared_task/add", add(json!({"from_program": true}))).await.unwrap());
    assert!(idea.column == Ideas && idea.untrusted);
    // An agent can add to the list too, and that starts nothing either.
    let t = h.task("x", "do: idea", json!({"mode": "plan"})).await;
    h.when("it asks or is done", |b| matches!(of(b, &t).column, NeedsYou | Review)).await;
    for a in as_::<ApprovalListResult>(h.call("approval/list", json!({})).await.unwrap()).approvals {
        h.call("approval/respond", json!({"session_id": a.session_id, "request_id": a.request_id, "decision": "allow_once"})).await.unwrap();
    }
    let t = h.stands(&t, Review).await;
    assert_eq!(h.sessions().await[0].mode, Mode::Plan, "a task can have a stricter mode");
    let seen = h.while_().await;
    assert!(seen.tasks.iter().all(|x| x.id == t.id || x.column == Ideas), "{seen:?}");
    for to in ["working", "needs_you", "review"] {
        assert_eq!(h.go(&idea.id, to, json!({})).await.unwrap_err().kind(), ErrorCode::InvalidParams, "{to}");
    }
    // A person can queue it. It is still not their text.
    h.go(&idea.id, "queue", json!({})).await.unwrap();
    let done = h.stands(&idea.id, Review).await;
    assert!(done.untrusted);
    let s = h.sessions().await.into_iter().find(|s| Some(&s.session_id) == done.session_id.as_ref()).unwrap();
    assert!(!s.untrusted.is_empty(), "{s:?}");
    // Those limited to some sessions see and change nothing of it.
    let mut c = h.client.clone();
    c.sessions = Some(vec![]);
    for (m, p) in [("board/list", json!({})), ("board/get", json!({"workspace": h.ws()})), ("board/move_task", json!({"id": idea.id, "to": "ideas"}))] {
        assert_eq!(h.engine.handle(&c, m, p).await.unwrap_err().kind(), ErrorCode::Forbidden, "{m}");
    }
}

#[tokio::test]
async fn a_task_waits_for_others_and_for_their_files() {
    let h = harness("");
    let a = h.task("a", "do: touch src/new.txt\ndo: wait", json!({"files": ["./src/a.txt"]})).await;
    let b = h.task("b", "", json!({"after": [a]})).await;
    let c = h.task("c", "", json!({"files": ["src"]})).await;
    let d = h.task("d", "", json!({"files": ["src/new.txt"]})).await;
    let e = h.task("e", "", json!({"files": ["docs/"]})).await;
    h.set(json!({"on": true, "slots": 3, "review_limit": 9})).await;
    h.stands(&e, Review).await;
    let seen = h.when("the files it changed count too", |x| why(x, &d) == format!("{a} works on src/new.txt")).await;
    assert_eq!((why(&seen, &b), why(&seen, &c)), (format!("after {a}").as_str(), format!("{a} works on src/a.txt").as_str()));
    h.crew.gate.add_permits(1);
    // Finished is not enough: nobody accepted it, and what it changed is not where the next one would see it.
    h.stands(&a, Review).await;
    let seen = h.when("it says so", |x| why(x, &d) == format!("{a} changed src/new.txt, and that is not in the project yet")).await;
    assert_eq!((why(&seen, &c), of(&seen, &b).column), (why(&seen, &d), Queue));
    h.go(&a, "done", json!({"unmerged": true})).await.unwrap();
    for id in [&b, &c, &d] {
        h.stands(id, Review).await;
    }
    for bad in ["/etc/passwd", "../x", "a\nb"] {
        assert!(h.call("shared_task/add", json!({"workspace": h.ws(), "title": "x", "files": [bad]})).await.is_err(), "{bad}");
    }
    // Two that changed the same file are named before anything is brought back.
    let two = [h.task("f", "do: touch same", json!({})).await, h.task("g", "do: touch same", json!({})).await];
    h.stands(&two[0], Review).await;
    h.stands(&two[1], Review).await;
    assert_eq!(of(&h.board().await, &two[0]).overlaps, [two[1].clone()]);
}

#[tokio::test]
async fn a_fault_is_tried_once_more_and_three_failures_pause_the_queue() {
    let h = harness("");
    h.call("notification/set", json!({"web": true})).await.unwrap();
    h.set(json!({"on": true, "slots": 1})).await;
    let a = h.task("a", "do: fault", json!({})).await;
    // It goes on in the same session, and has nothing more to do there.
    let t = h.stands(&a, Review).await;
    let turns = h.events(t.session_id.as_ref().unwrap()).await.iter().filter(|e| matches!(e.kind, EventKind::TurnFinished { .. })).count();
    assert_eq!((turns, h.sessions().await.len()), (2, 1));
    let bad: Vec<String> = [h.task("b", "do: wrong", json!({})).await, h.task("c", "do: wrong", json!({})).await, h.task("d", "do: wrong", json!({})).await].into();
    let e = h.task("e", "", json!({})).await;
    let seen = h.when("it pauses", |b| b.paused.is_some()).await;
    assert_eq!((seen.paused.as_deref(), of(&seen, &e).column), (Some("3 tasks in a row did not work"), Queue));
    for id in &bad {
        let t = of(&seen, id);
        assert!(t.column == NeedsYou && t.why.as_deref().unwrap().contains("no such thing"), "{t:?}");
        assert_eq!(h.events(t.session_id.as_ref().unwrap()).await.iter().filter(|e| matches!(e.kind, EventKind::TurnFinished { .. })).count(), 1, "not tried again");
    }
    let told: NotificationListResult = as_(h.call("notification/list", json!({})).await.unwrap());
    let all: Vec<&str> = told.notifications.iter().map(|n| n.message.as_str()).collect();
    assert!(all.contains(&"The queue of ws is paused: 3 tasks in a row did not work") && all.contains(&format!("Task {} of ws needs you", bad[0]).as_str()), "{all:?}");
    assert_eq!(of(&h.while_().await, &e).column, Queue);
    h.set(json!({"on": true})).await;
    h.stands(&e, Review).await;
    // Starting over is a new session.
    let before = of(&seen, &bad[0]).session_id.clone();
    h.call("board/edit_task", json!({"id": bad[0], "title": "x"})).await.unwrap_err();
    h.go(&bad[0], "ideas", json!({})).await.unwrap();
    h.call("board/edit_task", json!({"id": bad[0], "details": "do: touch fine"})).await.unwrap();
    h.go(&bad[0], "queue", json!({})).await.unwrap();
    let t = h.stands(&bad[0], Review).await;
    assert!(t.session_id != before && t.changed == ["fine"], "{t:?}");
}

#[tokio::test]
async fn a_task_that_asks_gives_its_place_to_another() {
    let h = harness("[checks.tests]\nrun = \"test ! -e broken\"\n");
    let a = h.task("a", "do: sort src/a.txt -o src/sorted.txt", json!({"files": ["src"]})).await;
    let b = h.task("b", "", json!({})).await;
    let c = h.task("c", "", json!({"files": ["src/a.txt"]})).await;
    h.set(json!({"on": true, "slots": 1})).await;
    let t = h.stands(&a, NeedsYou).await;
    assert!(t.why.as_deref().unwrap().starts_with("it asks for your permission: $ sort"), "{t:?}");
    h.stands(&b, Review).await;
    // It goes on with its files once it has an answer.
    assert_eq!(why(&h.while_().await, &c), format!("{a} works on src"));
    assert!(h.go(&a, "queue", json!({})).await.is_err());
    assert!(h.call("shared_task/remove", json!({"id": a})).await.is_err() && h.call("shared_task/release", json!({"id": a})).await.is_err());
    let ask = as_::<ApprovalListResult>(h.call("approval/list", json!({})).await.unwrap()).approvals.remove(0);
    h.call("approval/respond", json!({"session_id": ask.session_id, "request_id": ask.request_id, "decision": "allow_once"})).await.unwrap();
    assert_eq!(h.stands(&a, Review).await.checks, [TaskCheck { name: "tests".into(), passed: true }]);
    h.go(&a, "done", json!({"unmerged": true})).await.unwrap();
    h.stands(&c, Review).await;
    // A check that does not pass is no result to review.
    h.set(json!({"review_limit": 9})).await;
    let d = h.task("d", "do: touch broken", json!({})).await;
    let t = h.stands(&d, NeedsYou).await;
    assert_eq!((t.why.as_deref(), t.checks[0].passed), (Some("these checks did not pass: tests"), false));
    // A session that is gone does not work.
    h.call("session/delete", json!({"session_id": t.session_id})).await.unwrap();
    assert_eq!(h.stands(&d, NeedsYou).await.why.as_deref(), Some("its session was deleted"));
}

#[tokio::test]
async fn a_board_has_a_budget_and_no_more_rights_than_a_session() {
    let mut h = harness("[budgets]\nmax_steps_per_turn = 7\n");
    for bad in [json!({"mode": "dangerous"}), json!({"slots": 0}), json!({"slots": 17}), json!({"review_limit": 0}), json!({"day_tokens": 0}), json!({"day_cost_usd": -1.0})] {
        let mut p = json!({"workspace": h.ws()});
        p.as_object_mut().unwrap().extend(bad.as_object().unwrap().clone());
        assert_eq!(h.call("board/set", p).await.unwrap_err().kind(), ErrorCode::InvalidParams, "{bad}");
    }
    // A client does not know in which folder the service runs.
    for (at, method) in [(".", "board/set"), ("", "board/get"), ("..", "shared_task/add"), (".", "shared_task/list")] {
        assert_eq!(h.call(method, json!({"workspace": at, "title": "x"})).await.unwrap_err().kind(), ErrorCode::InvalidParams, "{method} {at:?}");
    }
    let (a, b) = (h.task("a", "", json!({"budgets": {"max_turns": 3}})).await, h.task("b", "", json!({})).await);
    let set = h.set(json!({"on": true, "slots": 1, "review_limit": 9, "day_tokens": 100, "budgets": {"max_cost_usd": 2.0}})).await;
    assert_eq!((set.budgets.max_tokens, set.budgets.max_cost_usd), (Some(5_000_000), Some(2.0)));
    let t = h.stands(&a, Review).await;
    let created = std::fs::read_to_string(h.dir.path().join("data/sessions").join(&t.session_id.unwrap().0).join("meta.json")).unwrap();
    let budgets = as_::<Value>(serde_json::from_str(&created).unwrap())["params"]["budgets"].clone();
    assert_eq!(budgets, json!({"max_tokens": 5_000_000, "max_cost_usd": 2.0, "max_turns": 3, "max_steps_per_turn": 7}));
    let seen = h.while_().await;
    assert!(why(&seen, &b).starts_with("the tokens for today are used up") && seen.used.total_tokens() == 110, "{seen:?}");
    h.set(json!({"day_tokens": 1_000_000, "day_cost_usd": 0.4})).await;
    assert!(why(&h.while_().await, &b).starts_with("the budget for today is used up ($0.50 of $0.40)"));
    h.set(json!({"day_cost_usd": 0})).await;
    h.stands(&b, Review).await;

    let forbidden = |r: Result<Value, RpcError>| assert_eq!(r.unwrap_err().kind(), ErrorCode::Forbidden);
    h.client.scopes = vec![Scope::ReadEvents, Scope::ManageSchedules];
    forbidden(h.call("board/set", json!({"workspace": h.ws(), "on": true})).await);
    h.client.scopes.push(Scope::SendTurns);
    forbidden(h.call("board/set", json!({"workspace": h.ws(), "mode": "auto"})).await);
    h.call("board/set", json!({"workspace": h.ws(), "mode": "plan"})).await.unwrap();

    // Turning on a board that has the mode auto starts tasks in it, and so does what is put in its queue.
    h.client.scopes = Scope::ALL.to_vec();
    h.set(json!({"mode": "auto", "on": false})).await;
    h.client.scopes = vec![Scope::ReadEvents, Scope::ManageSchedules, Scope::SendTurns];
    forbidden(h.call("board/set", json!({"workspace": h.ws(), "on": true})).await);
    assert!(!h.board().await.on);
    let c = h.task("c", "", json!({})).await;
    let d = h.task("d", "", json!({"queue": false})).await;
    h.go(&d, "queue", json!({})).await.unwrap();
    h.client.scopes = Scope::ALL.to_vec();
    let e = h.task("e", "", json!({})).await;
    h.set(json!({"on": true})).await;
    for (id, mode) in [(c, "manual"), (d, "manual"), (e, "auto")] {
        let session = h.stands(&id, Review).await.session_id.unwrap();
        let of = h.call("session/get", json!({"session_id": session})).await.unwrap();
        assert!(of.to_string().contains(&format!("\"mode\":\"{mode}\"")), "{id}: {of}");
    }
}

/// A provider that refuses is left alone, also when nobody named a model.
#[tokio::test]
async fn a_refusing_provider_is_left_alone() {
    let h = harness("");
    let a = h.task("a", "do: busy", json!({})).await;
    h.set(json!({"on": true, "slots": 1})).await;
    let b = h.task("b", "", json!({})).await;
    let rests = "the provider of its model refuses requests for now";
    let seen = h.when("both wait", |x| why(x, &a) == rests && why(x, &b) == rests).await;
    assert_eq!((of(&seen, &a).column, of(&seen, &b).column), (Queue, Queue));
    let seen = h.while_().await;
    assert!(seen.paused.is_none() && h.sessions().await.len() == 1, "{seen:?}");
}

/// What cannot be compared is not taken for unchanged.
#[tokio::test]
async fn what_cannot_be_compared_is_not_accepted_unseen() {
    let h = harness("");
    let a = h.task("a", "do: touch src/new", json!({"files": ["src"]})).await;
    h.set(json!({"on": true})).await;
    let copy = PathBuf::from(as_::<Value>(serde_json::to_value(h.sessions_of(&a).await).unwrap())["copy"]["path"].as_str().unwrap());
    let aside = copy.with_extension("aside");
    std::fs::rename(&copy, &aside).unwrap();
    let b = h.task("b", "", json!({"files": ["src/a.txt"]})).await;
    assert!(h.go(&a, "done", json!({})).await.unwrap_err().message.contains("could not be compared"));
    let seen = h.while_().await;
    assert!(of(&seen, &b).column == Queue && why(&seen, &b).starts_with(&format!("{a}: the copy it worked in could not be compared")), "{seen:?}");
    assert!(of(&seen, &a).why.as_deref().unwrap().contains("could not be compared"));
    std::fs::rename(&aside, &copy).unwrap();
    assert!(h.go(&a, "done", json!({})).await.unwrap_err().message.contains("changed 1 file "));
    h.go(&a, "done", json!({"unmerged": true})).await.unwrap();
    h.stands(&b, Review).await;
}

#[tokio::test]
async fn the_queue_pauses_when_the_projects_settings_change() {
    let h = harness("");
    h.set(json!({"on": true})).await;
    stewpot_core::config::Trust::new(&h.dir.path().join("data")).trust(&h.ws()).unwrap();
    let a = h.task("a", "", json!({})).await;
    let seen = h.when("it pauses", |b| b.paused.is_some()).await;
    assert!(why(&seen, &a).contains("settings or the trust of the project changed"), "{seen:?}");
    h.set(json!({"on": true})).await;
    h.stands(&a, Review).await;
    write(h.ws().join(".stewpot/config.toml"), "mode = \"plan\"\n");
    let b = h.task("b", "", json!({})).await;
    h.when("it pauses again", |x| x.paused.is_some() && of(x, &b).column == Queue).await;
}

/// Nothing is lost, started twice, or called working when nothing works on it.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_loses_and_repeats_nothing() {
    let h = harness("");
    let (a, b) = (h.task("a", "do: wait", json!({})).await, h.task("b", "", json!({})).await);
    h.set(json!({"on": true, "slots": 1})).await;
    h.when("it waits", |_| !h.crew.asked.lock().unwrap().is_empty()).await;
    let first = h.stands(&a, Working).await.session_id;
    h.engine.shutdown().await;
    let H { engine, dir, .. } = h;
    drop(engine);
    // One that was cut off between being taken and having its session: as it is written down then.
    let file = dir.path().join("data/shared_tasks.json");
    let mut kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let t = kept["tasks"].as_array_mut().unwrap().iter_mut().find(|t| t["task"]["id"] == json!(b)).unwrap();
    (t["task"]["state"], t["task"]["claimed_by"], t["card"]) = (json!("claimed"), json!("board"), json!({"taken": true, "start": "start_1"}));
    std::fs::write(&file, kept.to_string()).unwrap();

    let h = at(dir, true);
    h.stands(&b, Review).await;
    h.crew.gate.add_permits(5);
    let t = h.stands(&a, Review).await;
    assert_eq!((t.session_id, h.sessions().await.len()), (first, 2));

    // Without the list, or with one from a backup, numbers come again. The sessions of others do not.
    std::fs::remove_file(&file).unwrap();
    let again = h.task("another", "", json!({})).await;
    h.set(json!({"on": true})).await;
    let t = h.stands(&again, Review).await;
    assert_eq!((again, h.sessions().await.len()), (a, 3), "{t:?}");
}

const SUBAGENTS: &str = "[[allow]]\nid = \"sub\"\nmatch = \"tool\"\ntool = \"core.agent\"\n";

/// What a subagent asks is asked for the task, whose own session does not ask anything.
#[tokio::test]
async fn a_task_asks_when_its_subagent_does() {
    let h = harness(SUBAGENTS);
    let a = h.task("a", "do: sub sort src/a.txt -o src/sorted.txt", json!({})).await;
    h.set(json!({"on": true, "slots": 1})).await;
    let t = h.stands(&a, NeedsYou).await;
    assert!(t.why.as_deref().unwrap().starts_with("it asks for your permission: $ sort"), "{t:?}");
    let b = h.task("b", "", json!({})).await;
    h.stands(&b, Review).await;
    let ask = as_::<ApprovalListResult>(h.call("approval/list", json!({})).await.unwrap()).approvals.remove(0);
    assert_ne!(Some(&ask.session_id), t.session_id.as_ref());
    h.call("approval/respond", json!({"session_id": ask.session_id, "request_id": ask.request_id, "decision": "allow_once"})).await.unwrap();
    h.stands(&a, Review).await;

    // One that works on after the turn of its lead: nothing is ready to be looked at before that is over.
    let c = h.task("c", "do: leave behind", json!({})).await;
    h.when("it waits", |_| h.crew.asked.lock().unwrap().iter().any(|t| t.contains("wait"))).await;
    let seen = h.while_().await;
    let lead = of(&seen, &c).session_id.clone().unwrap();
    assert!(h.events(&lead).await.iter().any(|e| matches!(e.kind, EventKind::TurnFinished { .. })) && of(&seen, &c).column == Working, "{seen:?}");
    assert_eq!(of(&at(h.dir.clone(), false).board().await, &c).column, Working);
    h.crew.gate.add_permits(1);
    h.stands(&c, Review).await;
}

/// A task that could not start, and that a person had the session do all the same.
#[tokio::test]
async fn a_session_at_work_is_not_called_a_failed_start() {
    let h = harness("");
    let a = h.task("a", "", json!({})).await;
    h.set(json!({"on": true})).await;
    let id = h.stands(&a, Review).await.session_id.unwrap();
    // As it is written down when the session was made and did not take the text.
    let file = h.dir.path().join("data/shared_tasks.json");
    let mut kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let card = &mut kept["tasks"][0]["card"];
    (card["sent"], card["problem"]) = (json!(false), json!("it could not start: no"));
    std::fs::write(&file, kept.to_string()).unwrap();
    assert_eq!(h.stands(&a, NeedsYou).await.why.as_deref(), Some("it could not start: no"));
    h.call("turn/send", json!({"session_id": id, "text": "do: wait"})).await.unwrap();
    h.stands(&a, Working).await;
    for to in ["queue", "done"] {
        assert!(h.go(&a, to, json!({"unmerged": true})).await.unwrap_err().message.contains("works on"), "{to}");
    }
    assert!(h.call("shared_task/remove", json!({"id": a})).await.is_err());
    h.crew.gate.add_permits(1);
    h.stands(&a, NeedsYou).await;
    h.go(&a, "queue", json!({})).await.unwrap();
    assert_ne!(h.stands(&a, Review).await.session_id, Some(id));
}

/// Commits and the changes of a subagent's own copy are not among the files that differ.
#[tokio::test]
async fn what_stays_behind_in_copies_is_said() {
    let h = harness(&format!("{SUBAGENTS}[[allow]]\nid = \"git\"\nmatch = \"command\"\nprogram = \"git\"\n"));
    let git = |args: &[&str]| assert!(std::process::Command::new("git").args(["-c", "user.name=a", "-c", "user.email=a@example.com", "-c", "commit.gpgsign=false"]).args(args).current_dir(h.ws()).output().unwrap().status.success(), "{args:?}");
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "one"]);
    let a = h.task("a", "do: git -c user.name=a -c user.email=a@example.com -c commit.gpgsign=false commit -q --allow-empty -m two", json!({})).await;
    let b = h.task("b", "do: own touch new", json!({})).await;
    h.set(json!({"on": true})).await;
    for (id, what) in [(a, "it made commits"), (b, "a subagent changed files")] {
        let t = h.stands(&id, Review).await;
        assert!(t.why.as_deref().is_some_and(|w| w.starts_with(what)), "{t:?}");
        assert!(h.go(&id, "done", json!({})).await.unwrap_err().message.starts_with(what));
        h.go(&id, "done", json!({"unmerged": true})).await.unwrap();
    }
}

/// A folder that nobody can read may hold more: what is known is shown, and the rest is not passed over.
#[cfg(unix)]
#[tokio::test]
async fn what_an_agent_locked_away_is_said() {
    use std::os::unix::fs::PermissionsExt;
    let h = harness("");
    let a = h.task("a", "do: touch src/new", json!({})).await;
    h.set(json!({"on": true})).await;
    let copy = h.sessions_of(&a).await.copy.unwrap().path;
    let closed = Path::new(&copy).join("src/closed");
    std::fs::create_dir(&closed).unwrap();
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
    let t = h.stands(&a, Review).await;
    let refused = h.go(&a, "done", json!({})).await.unwrap_err().message;
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(t.changed.contains(&"src/new".to_string()) && t.why.as_deref().unwrap().contains("could not be looked at"), "{t:?}");
    assert!(refused.contains("could not be looked at"), "{refused}");
}

/// The command line has an engine of its own while the service works.
#[tokio::test(flavor = "multi_thread")]
async fn another_process_sees_the_same() {
    let h = harness(SUBAGENTS);
    let (a, b) = (h.task("a", "do: sub ask", json!({})).await, h.task("b", "do: wait", json!({})).await);
    h.set(json!({"on": true})).await;
    let asks = h.stands(&a, NeedsYou).await;
    assert_eq!(asks.why.as_deref(), Some("it asked you something"));
    h.when("b waits", |_| h.crew.asked.lock().unwrap().iter().any(|t| t.contains("wait"))).await;
    let other = at(h.dir.clone(), false).board().await;
    assert_eq!((of(&other, &a).column, of(&other, &a).why.clone(), of(&other, &b).column), (NeedsYou, asks.why, Working));

    // Accepted before the service wrote down what came of it: as the file is then.
    h.crew.gate.add_permits(1);
    h.stands(&b, Review).await;
    h.when("it is written down", |x| of(x, &b).result.is_some()).await;
    h.engine.shutdown().await;
    let H { engine, dir, .. } = h;
    drop(engine);
    let file = dir.path().join("data/shared_tasks.json");
    let mut kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let t = kept["tasks"].as_array_mut().unwrap().iter_mut().find(|t| t["task"]["id"] == json!(b)).unwrap();
    t["card"].as_object_mut().unwrap().remove("ended");
    t["task"].as_object_mut().unwrap().remove("result");
    std::fs::write(&file, kept.to_string()).unwrap();
    at(dir.clone(), false).go(&b, "done", json!({})).await.unwrap();
    let kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let t = kept["tasks"].as_array().unwrap().iter().find(|t| t["task"]["id"] == json!(b)).unwrap();
    assert_eq!(t["task"]["result"], json!("waited"), "{t}");
}

/// A session that could not be gone on with after a restart holds no slot, and can be put back.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_cannot_go_on_is_not_at_work() {
    let h = harness("");
    let a = h.task("a", "do: wait", json!({})).await;
    h.set(json!({"on": true, "slots": 1})).await;
    h.when("it waits", |_| !h.crew.asked.lock().unwrap().is_empty()).await;
    let id = h.stands(&a, Working).await.session_id.unwrap();
    h.engine.shutdown().await;
    let H { engine, dir, .. } = h;
    drop(engine);
    // A slip in the settings, and nothing can be opened until it is mended.
    let config = dir.path().join("data/config.toml");
    let good = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, "[[allow\n").unwrap();
    let h = at(dir, true);
    let t = h.stands(&a, NeedsYou).await;
    assert_eq!(t.why.as_deref(), Some("Stewpot stopped during it"));
    std::fs::write(&config, good).unwrap();
    h.set(json!({"on": true})).await;
    h.go(&a, "queue", json!({})).await.unwrap();
    h.crew.gate.add_permits(5);
    assert_ne!(h.stands(&a, Review).await.session_id, Some(id));
}

/// Taken back, accepted or removed while nothing runs: its old session does not go on beside a new one.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_that_left_its_session_does_not_go_on_in_it() {
    let h = harness("");
    let ids = [h.task("a", "do: wait", json!({})).await, h.task("b", "do: wait", json!({})).await, h.task("c", "do: wait", json!({})).await];
    h.set(json!({"on": true, "slots": 3})).await;
    h.when("they wait", |_| h.crew.asked.lock().unwrap().len() == 3).await;
    h.engine.shutdown().await;
    let H { engine, dir, .. } = h;
    drop(engine);
    let away = at(dir.clone(), false);
    away.go(&ids[0], "queue", json!({})).await.unwrap();
    away.go(&ids[1], "done", json!({})).await.unwrap();
    away.call("shared_task/remove", json!({"id": ids[2]})).await.unwrap();
    drop(away);

    let h = at(dir, true);
    h.crew.gate.add_permits(9);
    h.stands(&ids[0], Review).await;
    h.while_().await;
    let asked = h.crew.asked.lock().unwrap().clone();
    assert!(asked.len() == 1 && !asked[0].contains("restarted"), "{asked:?}");
}

/// What named agents finish is looked at too, where there is a board.
#[tokio::test]
async fn it_is_the_list_that_agents_share() {
    let h = harness("[[allow]]\nid = \"tasks\"\nmatch = \"tool\"\ntool = \"core.shared_tasks\"\n");
    h.set(json!({"slots": 2})).await;
    h.call("agent/create", json!({"name": "ann", "session": {"workspace": h.ws(), "config_sources": [{"kind": "user"}]}})).await.unwrap();
    let t: SharedTask = as_(h.call("shared_task/add", json!({"workspace": h.ws(), "title": "for ann", "assignee": "ann"})).await.unwrap());
    assert_eq!((t.column, t.why.as_deref()), (Queue, Some("for ann")));
    let listed: SharedTaskListResult = as_(h.call("shared_task/list", json!({"workspace": h.ws()})).await.unwrap());
    assert_eq!(listed.tasks[0].id, h.board().await.tasks[0].id);
    // Moved to the queue it is the board's, and no longer ann's.
    let t = h.go(&t.id, "queue", json!({})).await.unwrap();
    assert_eq!((t.column, t.assignee), (Queue, None));

    // An agent can take an idea of a person, and not what another program suggested.
    let (mine, theirs) = (h.task("mine", "", json!({})).await, h.task("theirs", "", json!({"queue": false})).await);
    let file = h.dir.path().join("data/shared_tasks.json");
    let mut kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    kept["tasks"].as_array_mut().unwrap().iter_mut().find(|t| t["task"]["id"] == json!(theirs)).unwrap()["task"]["created_by"] = json!("webhook:repo");
    std::fs::write(&file, kept.to_string()).unwrap();
    let ann = h.sessions().await.into_iter().find(|s| s.agent.as_deref() == Some("ann")).unwrap().session_id;
    // It was told of its task before, which is a turn too.
    let ended = |l: Vec<Event>| l.iter().any(|e| matches!(e.kind, EventKind::TurnFinished { .. }));
    while !ended(h.events(&ann).await) || h.sessions().await.iter().any(|s| s.session_id == ann && s.state != SessionState::Idle) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    h.call("turn/send", json!({"session_id": ann, "text": format!("do: claim {theirs}\ndo: claim {mine}\ndo: wait")})).await.unwrap();
    let seen = h.when("ann has it", |b| of(b, &mine).claimed_by.is_some()).await;
    assert_eq!((of(&seen, &mine).column, of(&seen, &theirs).column, &of(&seen, &theirs).claimed_by), (Working, Ideas, &None));
    assert!(serde_json::to_string(&h.events(&ann).await).unwrap().contains("webhook:repo only suggested"));
    // Given back, it is where the person put it.
    h.call("shared_task/release", json!({"id": mine})).await.unwrap();
    assert_eq!(of(&h.board().await, &mine).column, Queue);
}

/// TEL-9: a session stays for as long as somebody has to look at what it did.
#[tokio::test]
async fn the_session_of_a_task_in_review_is_not_deleted_for_its_age() {
    let h = harness("");
    let a = h.task("a", "do: touch new", json!({})).await;
    h.set(json!({"on": true})).await;
    h.stands(&a, Review).await;
    let old = |c: &mut EngineConfig| (c.sessions_retention, c.sessions_retention_wait) = (Some(std::time::Duration::ZERO), std::time::Duration::ZERO);
    let dir = h.dir.clone();
    h.engine.shutdown().await;
    drop(h);
    let mut left = vec![];
    for accept in [true, false] {
        let h = with(dir.clone(), false, old);
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        left.push(h.call("session/list", json!({})).await.unwrap()["sessions"].as_array().unwrap().len());
        if accept {
            h.go(&a, "done", json!({"unmerged": true})).await.unwrap();
        }
        h.engine.shutdown().await;
    }
    assert_eq!(left, [1, 0]);
}

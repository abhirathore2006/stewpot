//! Several attempts at one task, side by side (ATM-1 to ATM-8).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry, Takes};
use stewpot_core::sandbox::{CommandSpec, Sandbox, SandboxError, SandboxProfile};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::{mpsc, Semaphore};

/// Each line of the last request that begins with the model's name, or with `all`, is one command. `wait` is
/// none: the model says nothing until the test lets it.
struct Crew {
    gate: Semaphore,
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl ModelProvider for Crew {
    fn id(&self) -> &str {
        "fake"
    }
    fn takes(&self, model: &str) -> Takes {
        Takes { pictures: model != "blind", pdfs: false }
    }
    async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        self.asked.lock().unwrap().push(req.model.clone());
        let order = |m: &Message| m.role == Role::User && !m.content.iter().any(|b| matches!(b, ContentBlock::ToolResult { .. }));
        let at = req.messages.iter().rposition(order).unwrap();
        let text = req.messages[at].text();
        let mine: Vec<&str> = text.lines().filter_map(|l| l.split_once(": ")).filter(|(who, _)| *who == req.model || *who == "all").map(|l| l.1).collect();
        let done = req.messages[at..].iter().filter(|m| m.role == Role::Assistant).count();
        let message = match mine.get(done) {
            None => Message::assistant_text(format!("{} is done", req.model)),
            Some(&"wait") => {
                self.gate.acquire().await.unwrap().forget();
                Message::assistant_text("waited")
            }
            Some(c) => Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: format!("c{at}_{done}"), name: "core__shell".into(), input: json!({"command": c}) }] },
        };
        let stop_reason = if message.tool_uses().is_empty() { StopReason::EndTurn } else { StopReason::ToolUse };
        let cost_usd = (req.model != "free").then_some(0.5);
        Ok(ModelResponse { message, stop_reason, usage: Usage { input_tokens: 100, output_tokens: 10, cost_usd, ..Default::default() }, model: req.model.clone() })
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
    dir: tempfile::TempDir,
    _rx: mpsc::UnboundedReceiver<Notification>,
}

fn engine(root: &Path, crew: &Arc<Crew>) -> Engine {
    let mut cfg = EngineConfig::from_home();
    (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir, cfg.home) = (root.join("data"), root.join("scratch"), root.join("copies"), root.join("home"));
    let mut reg = ProviderRegistry::new();
    reg.add(crew.clone());
    reg.set_default("fake", "usual");
    cfg.providers = reg;
    cfg.sandbox = Arc::new(Open);
    Engine::new(cfg).unwrap()
}

fn harness(config: &str) -> H {
    let dir = tempfile::tempdir().unwrap();
    for d in ["ws/src", "data", "home"] {
        std::fs::create_dir_all(dir.path().join(d)).unwrap();
    }
    std::fs::write(dir.path().join("data/config.toml"), config).unwrap();
    std::fs::write(dir.path().join("ws/a.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(dir.path().join("ws/src/b.txt"), "b\n").unwrap();
    let crew = Arc::new(Crew { gate: Semaphore::new(0), asked: Mutex::default() });
    let (tx, rx) = mpsc::unbounded_channel();
    let client = ClientCtx {
        client_id: "c_test".into(),
        owner: "tester".into(),
        scopes: Scope::ALL.to_vec(),
        sessions: None,
        agent: None,
        capabilities: ClientCapabilities { approvals: true, ..Default::default() },
        outbound: tx,
    };
    H { engine: engine(dir.path(), &crew), client, crew, dir, _rx: rx }
}

fn as_<T: DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

impl H {
    fn ws(&self) -> PathBuf {
        self.dir.path().join("ws")
    }

    fn params(&self, models: &[&str], text: &str) -> Value {
        json!({
            "session": {"workspace": self.ws(), "mode": "dangerous", "config_sources": [{"kind": "user"}]},
            "text": text, "attempts": models.iter().map(|m| json!({"model": format!("fake/{m}")})).collect::<Vec<_>>(),
        })
    }

    async fn call(&self, method: &str, p: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, p).await
    }

    async fn start(&self, models: &[&str], text: &str) -> AttemptsInfo {
        as_(self.call("attempt/start", self.params(models, text)).await.unwrap())
    }

    async fn get(&self, id: &str) -> AttemptsInfo {
        as_(self.call("attempt/get", json!({"attempts_id": id})).await.unwrap())
    }

    /// The attempts once none works any more.
    async fn over(&self, id: &str) -> AttemptsInfo {
        for _ in 0..600 {
            let a = self.get(id).await;
            if a.attempts.iter().all(|a| a.problem.is_some() || a.result.as_ref().unwrap().ended.is_some() && a.session.state == SessionState::Idle) {
                return a;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("they are still at work");
    }

    async fn diff(&self, a: &AttemptsInfo, of: usize, against: Option<usize>, files: &[&str]) -> Result<AttemptDiffResult, RpcError> {
        let id = |i: usize| a.attempts[i].session.session_id.clone();
        self.call("attempt/diff", json!({"attempts_id": a.attempts_id, "session_id": id(of), "against": against.map(id), "files": files})).await.map(as_)
    }

    fn sessions(&self) -> usize {
        std::fs::read_dir(self.dir.path().join("data/sessions")).into_iter().flatten().flatten().filter(|d| d.path().join("meta.json").exists()).count()
    }

    fn copies(&self) -> usize {
        std::fs::read_dir(self.dir.path().join("copies")).into_iter().flatten().count()
    }
}

fn files(r: &[AttemptFile]) -> Vec<(&str, RewindAction, Option<u32>, Option<u32>)> {
    r.iter().map(|f| (f.path.as_str(), f.action, f.added, f.removed)).collect()
}

fn copy(a: &AttemptsInfo, i: usize) -> CopyRef {
    a.attempts[i].session.copy.clone().unwrap()
}

#[tokio::test]
async fn attempts_are_seen_side_by_side() {
    let h = harness("[checks.tests]\nrun = \"grep -q ONE a.txt\"\n");
    let task = "all: rm src/b.txt\nm1: sed -i.bak s/one/ONE/ a.txt; rm a.txt.bak\nm2: printf 'new\\nfile\\n' > 'n .txt'\n";
    let a = h.start(&["m1", "m2", "m1"], task).await;
    assert_eq!((a.count, a.attempts.iter().map(|x| (x.nth, x.model.as_str())).collect::<Vec<_>>()), (3, vec![(1, "fake/m1"), (2, "fake/m2"), (3, "fake/m1")]));
    let folders: std::collections::HashSet<String> = (0..3).map(|i| copy(&a, i).path).collect();
    assert_eq!(folders.len(), 3, "each has its own copy");
    assert_eq!(a.attempts[1].session.attempt, Some(AttemptRef { attempts_id: a.attempts_id.clone(), nth: 2, count: 3 }));

    let a = h.over(&a.attempts_id).await;
    assert_eq!(a.task.as_deref(), Some(task));
    let r: Vec<&AttemptResult> = a.attempts.iter().map(|x| x.result.as_ref().unwrap()).collect();
    use RewindAction::*;
    assert_eq!(files(&r[0].files), [("a.txt", Replace, Some(1), Some(1)), ("src/b.txt", Remove, Some(0), Some(1))]);
    assert_eq!(files(&r[1].files), [("n .txt", Create, Some(2), Some(0)), ("src/b.txt", Remove, Some(0), Some(1))]);
    assert_eq!((r[0].changed, r[0].figures.answer.as_str(), r[0].ended.as_deref()), (2, "m1 is done", Some("end_turn")));
    assert_eq!((r[0].checks[0].name.as_str(), r[0].checks[0].outcome, r[1].checks[0].outcome), ("tests", CheckOutcome::Passed, CheckOutcome::Failed));
    assert!(r[0].figures.usage.cost_usd.unwrap() >= 1.5 && r[0].figures.usage.input_tokens >= 300 && r[0].figures.calls == 2, "{:?}", r[0].figures);
    assert!(h.ws().join("src/b.txt").exists(), "nothing reached the project");

    // Against the start, and against each other. Only what was asked for has its difference.
    let d = h.diff(&a, 0, None, &["a.txt"]).await.unwrap();
    assert_eq!(files(&d.files), [("a.txt", Replace, Some(1), Some(1))]);
    assert!(d.files[0].diff.as_ref().unwrap().contains("-one\n+ONE\n two\n"), "{d:?}");
    let d = h.diff(&a, 1, Some(0), &[]).await.unwrap();
    assert_eq!(files(&d.files), [("a.txt", Replace, Some(1), Some(1)), ("n .txt", Create, Some(2), Some(0))], "what both did alike does not differ");
    assert!(d.files.iter().all(|f| f.diff.is_none()));
    assert!(h.diff(&a, 1, Some(0), &["a.txt"]).await.unwrap().files[0].diff.as_ref().unwrap().contains("-ONE\n+one\n"));
    assert!(h.diff(&a, 0, Some(2), &[]).await.unwrap().files.is_empty(), "the same model did the same");
    assert!(h.diff(&a, 0, None, &["../ws/a.txt"]).await.is_err());

    let l: AttemptListResult = as_(h.call("attempt/list", json!({"workspace": h.ws()})).await.unwrap());
    assert_eq!((l.tasks.len(), l.tasks[0].task.as_deref(), l.tasks[0].attempts[0].result.is_none()), (1, Some("all: rm src/b.txt"), true));
    assert!(as_::<AttemptListResult>(h.call("attempt/list", json!({"workspace": "/elsewhere"})).await.unwrap()).tasks.is_empty());
}

/// One is kept, and the comparison still says what each did.
#[tokio::test]
async fn keeping_one_does_not_change_what_is_compared() {
    let h = harness("");
    let a = h.start(&["m1", "m2"], "m1: echo 1 >> a.txt\nm2: echo 2 >> a.txt\n").await;
    let a = h.over(&a.attempts_id).await;
    // The user works on, so no folder but what was kept has the file as it was.
    let take = |preview: bool| h.call("copy/apply", json!({"copy_id": copy(&a, 0).copy_id, "preview": preview}));
    assert_eq!(as_::<CopyApplyResult>(take(true).await.unwrap()).changes.len(), 1);
    assert_eq!(h.get(&a.attempts_id).await.attempts[0].result.as_ref().unwrap().brought_back, 0, "a preview brings nothing");
    take(false).await.unwrap();
    assert!(std::fs::read_to_string(h.ws().join("a.txt")).unwrap().ends_with("three\n1\n"));
    let now = h.get(&a.attempts_id).await;
    let r: Vec<&AttemptResult> = now.attempts.iter().map(|x| x.result.as_ref().unwrap()).collect();
    assert_eq!((r[0].brought_back, r[1].brought_back), (1, 0));
    for (i, line) in [(0, "+1\n"), (1, "+2\n")] {
        assert_eq!((r[i].changed, r[i].files[0].added, r[i].files[0].removed), (1, Some(1), Some(0)));
        let d = h.diff(&a, i, None, &["a.txt"]).await.unwrap();
        assert!(d.files[0].diff.as_ref().unwrap().ends_with(line), "{d:?}");
    }
    // The other one is in conflict, and only goes when somebody says that its work may go.
    let other = copy(&a, 1).copy_id;
    let would: CopyApplyResult = as_(h.call("copy/apply", json!({"copy_id": other, "preview": true})).await.unwrap());
    assert!(would.changes[0].conflict.is_some());
    assert!(h.call("copy/discard", json!({"copy_id": other})).await.is_err());
    h.call("copy/discard", json!({"copy_id": other, "unmerged": true})).await.unwrap();
    let now = h.get(&a.attempts_id).await;
    let gone = now.attempts[1].result.as_ref().unwrap();
    assert!(gone.files_problem.as_ref().unwrap().contains("thrown away") && gone.changed == 0 && gone.figures.answer == "m2 is done");
    assert!(h.diff(&a, 1, None, &[]).await.is_err());

    // Going on with it makes a new copy of the project as it is now. That is no start they share.
    h.call("session/resume", json!({"session_id": a.attempts[1].session.session_id})).await.unwrap();
    let now = h.get(&a.attempts_id).await;
    assert!(now.attempts[1].result.as_ref().unwrap().files_problem.as_ref().unwrap().contains("made anew"));
}

/// What a file held at the start is not guessed when nothing has it any more.
#[tokio::test]
async fn a_lost_start_is_said() {
    let h = harness("");
    let a = h.start(&["m1", "m2"], "all: echo x >> a.txt\n").await;
    let a = h.over(&a.attempts_id).await;
    std::fs::write(h.ws().join("a.txt"), "mine\n").unwrap();
    let d = h.diff(&a, 0, None, &["a.txt"]).await.unwrap();
    assert!(d.files[0].diff.as_ref().unwrap().contains("not kept anywhere"), "{d:?}");
    assert_eq!((d.files[0].added, d.files[0].removed), (None, None));
}

#[tokio::test]
async fn all_or_none_are_started() {
    let h = harness("");
    let start = |change: fn(&mut Value)| {
        let mut p = h.params(&["m1", "m2"], "all: true");
        change(&mut p);
        h.call("attempt/start", p)
    };
    let refused = |r: Result<Value, RpcError>| r.unwrap_err().message;
    for (change, why) in [
        ((|p| p["attempts"] = json!([{"model": "fake/m1"}])) as fn(&mut Value), "2 to 6"),
        (|p| p["attempts"] = json!(vec![json!({"model": "fake/m1"}); 7]), "2 to 6"),
        (|p| p["attempts"][1]["model"] = json!("fake/"), "attempt 2: no provider"),
        (|p| p["attempts"][1]["model"] = json!("external/nobody"), "attempt 2 (external/nobody)"),
        (|p| p["session"]["name"] = json!("n"), "cannot have a name"),
        (|p| p["session"]["agent"] = json!("n"), "cannot have a name"),
        (|p| p["session"]["model"] = json!("fake/m1"), "cannot have a name"),
        (|p| p["session"]["idempotency_key"] = json!("k"), "cannot have a name"),
        (|p| p["session"]["own_copy"] = json!(false), "own copy"),
        (|p| p["text"] = json!(" \n"), "need a task"),
        (|p| p["session"]["workspace"] = json!("/not/there"), "attempt 1 (fake/m1): workspace"),
        (|p| p["attachments"] = json!([{"data": "bm8=", "name": "x.exe"}]), "attempt 1 (fake/m1)"),
        (|p| p["attempts"][0]["temperature"] = json!(1), "unknown field"),
    ] {
        let said = refused(start(change).await);
        assert!(said.contains(why), "{said}");
    }
    // Removed on a thread of its own.
    for _ in 0..100 {
        if h.sessions() + h.copies() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!((h.sessions(), h.copies()), (0, 0), "nothing stays behind");
    assert!(h.crew.asked.lock().unwrap().is_empty(), "nothing was spent");
    // No copy can be made.
    std::fs::remove_dir_all(h.dir.path().join("copies")).unwrap();
    std::fs::write(h.dir.path().join("copies"), "in the way").unwrap();
    let said = refused(start(|_| {}).await);
    assert!(said.contains("attempt 1 (fake/m1): no copy of the project could be made"), "{said}");
    assert_eq!(h.sessions(), 0);
}

/// A client that lost the answer asks again, and nothing starts twice.
#[tokio::test]
async fn the_same_request_starts_them_once() {
    let h = harness("");
    let mut p = h.params(&["m1", "m2"], "all: true");
    p["idempotency_key"] = json!("k");
    let one: AttemptsInfo = as_(h.call("attempt/start", p.clone()).await.unwrap());
    let two: AttemptsInfo = as_(h.call("attempt/start", p).await.unwrap());
    assert_eq!((one.attempts_id, h.sessions()), (two.attempts_id, 2));
    // What was asked for is with a session, and nowhere else.
    let mut notes = vec![h.dir.path().join("data/calls")];
    while let Some(p) = notes.pop() {
        match std::fs::read_dir(&p) {
            Ok(d) => notes.extend(d.map(|e| e.unwrap().path())),
            Err(_) => assert!(!std::fs::read_to_string(&p).unwrap().contains("all: true"), "{}", p.display()),
        }
    }
}

/// Several at once give nobody more than one session would.
#[tokio::test]
async fn nobody_gets_more_than_with_a_session() {
    let mut h = harness("");
    h.client.scopes = vec![Scope::SendTurns, Scope::ReadEvents];
    let with = |more: Value| {
        let mut p = h.params(&["m1", "m2"], "all: true");
        p["session"].as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        h.call("attempt/start", p)
    };
    for more in [json!({"mode": "dangerous"}), json!({"mode": "auto"}), json!({"mode": "manual", "allow": [{"id": "x", "match": "tool", "tool": "*"}]}), json!({"mode": "manual", "mcp_servers": [{"name": "x", "command": "true"}]})] {
        assert_eq!(with(more).await.unwrap_err().kind(), ErrorCode::Forbidden);
    }
    with(json!({"mode": "manual"})).await.unwrap();
    // Two that are limited to sessions, and one of somebody else.
    h.client.scopes = Scope::ALL.to_vec();
    let all: AttemptListResult = as_(h.call("attempt/list", json!({})).await.unwrap());
    let (a, ids) = (&all.tasks[0], all.tasks[0].attempts.iter().map(|a| a.session.session_id.clone()).collect::<Vec<_>>());
    let seen = |c: ClientCtx| {
        let (e, id) = (h.engine.clone(), a.attempts_id.clone());
        async move {
            let n = as_::<AttemptListResult>(e.handle(&c, "attempt/list", json!({})).await.unwrap()).tasks.first().map_or(0, |t| t.attempts.len());
            (n, e.handle(&c, "attempt/get", json!({"attempts_id": id})).await.map(as_::<AttemptsInfo>))
        }
    };
    let one = ClientCtx { sessions: Some(vec![ids[0].clone()]), ..h.client.clone() };
    let (n, got) = seen(one.clone()).await;
    assert_eq!((n, got.unwrap().attempts.len()), (1, 1));
    let d = json!({"attempts_id": a.attempts_id, "session_id": ids[0], "against": ids[1]});
    assert_eq!(h.engine.handle(&one, "attempt/diff", d).await.unwrap_err().kind(), ErrorCode::NotFound);
    assert_eq!(h.engine.handle(&one, "attempt/start", h.params(&["m1", "m2"], "x")).await.unwrap_err().kind(), ErrorCode::Forbidden);
    let (n, got) = seen(ClientCtx { owner: "other".into(), ..h.client.clone() }).await;
    assert_eq!((n, got.unwrap_err().kind()), (0, ErrorCode::NotFound));
}

#[tokio::test]
async fn budgets_hold_for_each_and_only_so_many_work_at_once() {
    let h = harness("");
    let mut p = h.params(&["m1", "m2", "m1", "m2"], "all: wait");
    p["session"]["budgets"] = json!({"max_tokens": 5000, "max_turns": 3});
    p["attempts"][1]["budgets"] = json!({"max_tokens": 7});
    let a: AttemptsInfo = as_(h.call("attempt/start", p).await.unwrap());
    let budgets = |i: usize| h.call("config/get", json!({"session_id": a.attempts[i].session.session_id}));
    let b: Vec<Budgets> = vec![as_::<ConfigGetResult>(budgets(0).await.unwrap()).budgets, as_::<ConfigGetResult>(budgets(1).await.unwrap()).budgets];
    assert_eq!((b[0].max_tokens, b[1].max_tokens, b[1].max_turns), (Some(5000), Some(7), Some(3)));

    let e = h.call("attempt/start", h.params(&["m1", "m1", "m1"], "all: true")).await.unwrap_err();
    assert!(e.message.contains("4 attempts are at work"), "{}", e.message);
    // One is stopped like any session, and the others go on.
    h.call("turn/interrupt", json!({"session_id": a.attempts[0].session.session_id})).await.unwrap();
    let mut n = 0;
    let now = loop {
        let now = h.get(&a.attempts_id).await;
        if now.attempts[0].session.state == SessionState::Idle {
            break now;
        }
        n += 1;
        assert!(n < 200);
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let r = |i: usize| now.attempts[i].result.clone().unwrap();
    assert_eq!((r(0).ended.as_deref(), r(1).ended, now.attempts[1].session.state), (Some("interrupted"), None, SessionState::Running));
    h.start(&["m1", "m1", "m1"], "all: true").await;
    h.crew.gate.add_permits(3);
    h.over(&a.attempts_id).await;
}

/// One model takes no pictures, so only its attempt does not begin.
#[tokio::test]
async fn one_that_cannot_begin_does_not_stop_the_others() {
    let h = harness("");
    let picture = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABSK+kcQAAAABJRU5ErkJggg==";
    let mut p = h.params(&["m1", "blind"], "all: true");
    p["attachments"] = json!([{"data": picture, "name": "p.png"}]);
    let a: AttemptsInfo = as_(h.call("attempt/start", p).await.unwrap());
    assert!(a.attempts[1].problem.as_ref().unwrap().contains("takes no pictures"), "{a:?}");
    let a = h.over(&a.attempts_id).await;
    let r = |i: usize| a.attempts[i].result.as_ref().unwrap();
    assert_eq!((a.attempts[0].problem.as_ref(), r(0).figures.answer.as_str(), r(1).figures.turns, r(1).changed), (None, "m1 is done", 0, 0));
    // Once it has begun after all, nothing says that it did not.
    h.call("turn/send", json!({"session_id": a.attempts[1].session.session_id, "text": "all: true"})).await.unwrap();
    for _ in 0..1500 {
        let ended = h.get(&a.attempts_id).await.attempts[1].result.as_ref().unwrap().ended.clone();
        assert_ne!(ended.as_deref(), Some("shutdown"), "nothing died");
        if ended.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let now = h.get(&a.attempts_id).await;
    assert_eq!((now.attempts[1].problem.as_ref(), now.attempts[1].result.as_ref().unwrap().ended.as_deref()), (None, Some("end_turn")));
    // Deleted sessions are gone from the comparison, and it says how many there were.
    h.call("session/delete", json!({"session_id": a.attempts[0].session.session_id})).await.unwrap();
    let now = h.get(&a.attempts_id).await;
    assert_eq!((now.count, now.attempts.len(), now.attempts[0].nth), (2, 1, 2));
    h.call("session/delete", json!({"session_id": a.attempts[1].session.session_id})).await.unwrap();
    assert_eq!(h.call("attempt/get", json!({"attempts_id": a.attempts_id})).await.unwrap_err().kind(), ErrorCode::NotFound);
}

#[tokio::test]
async fn they_outlive_a_restart_and_a_fork_is_none_of_them() {
    let mut h = harness("");
    let a = h.start(&["m1", "free"], "m1: echo 1 > one.txt\nfree: echo 2 > two.txt").await;
    let before = h.over(&a.attempts_id).await;
    assert_eq!(before.attempts.iter().map(|x| x.result.as_ref().unwrap().unpriced).collect::<Vec<_>>(), [0, 2]);
    h.engine.shutdown().await;
    h.engine = engine(h.dir.path(), &h.crew);
    let mut after = h.get(&a.attempts_id).await;
    for (x, y) in after.attempts.iter_mut().zip(&before.attempts) {
        x.session.last_seq = y.session.last_seq;
    }
    assert_eq!(after, before);
    let f: SessionInfo = as_(h.call("session/fork", json!({"session_id": a.attempts[0].session.session_id})).await.unwrap());
    assert_eq!(f.attempt, None);
    assert_eq!(h.get(&a.attempts_id).await.attempts.len(), 2);
}

/// A process that died in the middle of a turn wrote no end of it down.
#[tokio::test]
async fn one_whose_process_died_did_begin() {
    let h = harness("");
    let a = h.start(&["m1", "m2"], "m1: wait\nm2: true").await;
    let id = json!({"attempts_id": a.attempts_id});
    let ended = |v: Value| as_::<AttemptsInfo>(v).attempts[0].result.as_ref().unwrap().ended.clone();
    assert_eq!(ended(h.call("attempt/get", id.clone()).await.unwrap()), None, "it works");
    let other = engine(h.dir.path(), &h.crew);
    assert_eq!(ended(other.handle(&h.client, "attempt/get", id).await.unwrap()).as_deref(), Some("shutdown"));
    h.crew.gate.add_permits(1);
    h.over(&a.attempts_id).await;
}

/// A large file is read once, and again when it changed.
#[tokio::test]
async fn files_are_not_read_at_each_look() {
    let h = harness("");
    let a = h.start(&["m1", "m2"], "m1: echo 1 > new.txt\nm2: true").await;
    let a = h.over(&a.attempts_id).await;
    let folder = PathBuf::from(copy(&a, 0).path);
    std::fs::File::create(folder.join("large.bin")).unwrap().set_len(64 << 20).unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let mut took = vec![];
    for _ in 0..2 {
        let began = std::time::Instant::now();
        assert_eq!(h.get(&a.attempts_id).await.attempts[0].result.as_ref().unwrap().changed, 2);
        took.push(began.elapsed());
    }
    assert!(took[1] * 3 < took[0], "{took:?}");
    let d = h.diff(&a, 0, None, &["new.txt"]).await.unwrap();
    std::fs::write(folder.join("new.txt"), "2\n").unwrap();
    let e = h.diff(&a, 0, None, &["new.txt"]).await.unwrap();
    assert!(d.files[0].diff.as_ref().unwrap().contains("+1\n") && e.files[0].diff.as_ref().unwrap().contains("+2\n"), "{d:?} {e:?}");
}

/// Names and answers come from models. They are cut, and what is closed or hidden stays so.
#[tokio::test]
async fn what_attempts_say_is_limited_and_masked() {
    let h = harness("[[deny]]\nid = \"closed\"\nmatch = \"read\"\npath = \"workspace/closed.txt\"\n[masking.kinds]\nemail = { action = \"hide\", where = [\"stored\"] }\n");
    std::fs::write(h.ws().join("closed.txt"), "closed\n").unwrap();
    let a = h.start(&["m1", "m2"], "m1: echo ann.miller$(printf @)corp-mail.org > mail.txt; echo x > closed.txt; for i in $(seq 1 250); do echo $i > f$i; done; seq 1 400000 > large.txt").await;
    let a = h.over(&a.attempts_id).await;
    let r = a.attempts[0].result.as_ref().unwrap();
    assert_eq!((r.changed, r.files.len()), (252, 200), "without the closed one");
    let names = h.diff(&a, 0, None, &[]).await.unwrap();
    assert_eq!((names.files.len(), names.more), (252, 0));
    assert!(names.files.iter().all(|f| f.path != "closed.txt"));
    assert_eq!(names.files.iter().find(|f| f.path == "large.txt").unwrap().added, None, "too large to count");
    for against in [None, Some(1)] {
        let d = h.diff(&a, 0, against, &["mail.txt"]).await.unwrap();
        let d = d.files[0].diff.as_ref().unwrap();
        assert!(d.contains("+++ b/mail.txt") && !d.contains("ann."), "{d}");
        assert!(h.diff(&a, 0, against, &["closed.txt"]).await.is_err());
    }
}

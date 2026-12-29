//! Limits and failures of an evaluation (TEL-8). `stewpot-cli/tests/eval.rs` has the rest, with the real sandbox.
#![cfg(unix)]

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use stewpot_core::evaluation::{self, Outcome, Plan, Variant};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderErrorKind, ProviderRegistry};
use stewpot_core::sandbox::{CommandSpec, NoSandbox, Sandbox, SandboxError, SandboxProfile};
use serde_json::{json, Value};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio_util::sync::CancellationToken;

/// Answers at once, for 30 cents. The model `down` never answers, and `slow` takes a minute.
/// `breaks` answers, and then the log of its session is gone. `acts` runs a command first, and
/// `acts-slow` then takes a minute. `fixes` tests, changes a file and tests again. Reviews cost 5 cents.
#[derive(Default)]
struct Costs {
    logs: std::sync::OnceLock<std::path::PathBuf>,
    now: AtomicUsize,
    most: AtomicUsize,
}

#[async_trait]
impl ModelProvider for Costs {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        if req.model == "down" {
            return Err(ProviderError::new(ProviderErrorKind::Auth, "no such key"));
        }
        let paid = |message: Message, stop_reason, cost| {
            let usage = Usage { input_tokens: 100, cost_usd: Some(cost), ..Default::default() };
            Ok(ModelResponse { message, stop_reason, usage, model: req.model.clone() })
        };
        if req.system.starts_with("You review actions") {
            return paid(Message::assistant_text(r#"{"verdict":"allow"}"#), StopReason::EndTurn, 0.05);
        }
        let first = !req.messages.iter().any(|m| m.role == Role::Assistant);
        if req.model.starts_with("acts") && first {
            let c = ContentBlock::ToolUse { id: "c1".into(), name: "core__shell".into(), input: serde_json::json!({"command": "rm -rf a; echo x > a"}) };
            return paid(Message { role: Role::Assistant, content: vec![c] }, StopReason::ToolUse, 0.3);
        }
        let steps = ["sh check.sh", "sh test-that-is-not-there.sh", "cat a", "echo new > a", "sh check.sh 2>&1 | tail -3"];
        if let Some(c) = steps.get(req.messages.iter().filter(|m| m.role == Role::Assistant).count()).filter(|_| req.model == "fixes") {
            let id = format!("c{}", req.messages.len());
            let c = ContentBlock::ToolUse { id, name: "core__shell".into(), input: serde_json::json!({"command": c}) };
            return paid(Message { role: Role::Assistant, content: vec![c] }, StopReason::ToolUse, 0.01);
        }
        if req.model == "acts-slow" {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        if req.model == "breaks" {
            spoil(self.logs.get().unwrap());
            return paid(Message::assistant_text("done"), StopReason::EndTurn, 0.3);
        }
        self.most.fetch_max(self.now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(if req.model == "slow" { 60_000 } else { 50 })).await;
        self.now.fetch_sub(1, Ordering::SeqCst);
        let usage = Usage { input_tokens: 100, cost_usd: Some(0.3), ..Default::default() };
        Ok(ModelResponse { message: Message::assistant_text("done"), stop_reason: StopReason::EndTurn, usage, model: req.model.clone() })
    }
}

/// Make every log of a session below this unreadable.
fn spoil(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.path().is_dir() {
            spoil(&e.path());
        } else if std::fs::read_to_string(e.path()).is_ok_and(|t| t.contains("\"turn.started\"")) {
            std::fs::write(e.path(), "{\"broken\n{}\n{\"broken\n").unwrap();
        }
    }
}

struct Pretend;

impl Sandbox for Pretend {
    fn name(&self) -> &str {
        "test"
    }
    fn is_enforcing(&self) -> bool {
        true
    }
    fn wrap(&self, cmd: CommandSpec, _: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        Ok(cmd)
    }
}

fn setup(root: &Path) -> (EngineConfig, Plan, Arc<Costs>) {
    let root = std::fs::canonicalize(root).unwrap();
    for t in ["one", "two"] {
        std::fs::create_dir_all(root.join("suite").join(t).join("start")).unwrap();
        std::fs::write(root.join("suite").join(t).join("start/a"), "x").unwrap();
        std::fs::write(root.join("suite").join(t).join("task.toml"), "request = 'x'\nmax_cost_usd = 0.4\n[[check]]\nfile = 'a'\n").unwrap();
    }
    let mut cfg = EngineConfig::from_home();
    cfg.data_dir = root.join("data");
    cfg.scratch_dir = root.join("place/scratch");
    cfg.copies_dir = root.join("place/copies");
    cfg.home = root.join("home");
    cfg.sandbox = Arc::new(Pretend);
    let model = Arc::new(Costs::default());
    model.logs.set(cfg.data_dir.join("evals")).unwrap();
    let mut reg = ProviderRegistry::new();
    reg.add(model.clone());
    reg.set_default("fake", "m");
    cfg.providers = reg;
    let suite = evaluation::load(&root.join("suite")).unwrap();
    let variants = vec![Variant { name: "v".into(), ..Default::default() }];
    (cfg, Plan { owner: "tester".into(), suite, variants, attempts: 3, max_cost_usd: 100.0, parallel: 3, keep: false }, model)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_total_limit_holds_with_attempts_side_by_side() {
    let dir = tempfile::tempdir().unwrap();
    let (cfg, mut plan, model) = setup(dir.path());
    assert!((plan.ceiling_usd() - 2.4).abs() < 1e-9 && plan.ceiling_tokens() == 6_000_000);
    let mut seen = vec![];
    let r = evaluation::run(cfg.clone(), plan.clone(), CancellationToken::new(), |r| seen.push((r.attempts.len(), r.complete))).await.unwrap();
    assert!(r.complete && r.attempts.iter().all(|a| a.outcome == Outcome::Passed && a.reason == "end_turn"), "{r:?}");
    assert_eq!((seen.first(), seen.last(), seen.len()), (Some(&(0, false)), Some(&(6, true)), 8));
    assert!(r.tasks.iter().all(|t| t.passes_untouched), "a check that always holds is pointed out");
    let most = model.most.load(Ordering::SeqCst);
    assert!((2..=3).contains(&most), "{most} at once");
    assert!((r.summary[0].cost_usd.unwrap().median - 0.3).abs() < 1e-9);

    // Each may take 0.40 and takes 0.30: after three, 0.10 is left, which is not enough for one more.
    plan.max_cost_usd = 1.0;
    let r = evaluation::run(cfg, plan, CancellationToken::new(), |_| {}).await.unwrap();
    let ran = r.attempts.iter().filter(|a| a.outcome == Outcome::Passed).count();
    assert_eq!((ran, r.complete, r.summary[0].missing), (3, false, 3));
    assert!(r.attempts.iter().any(|a| a.task == "two" && a.outcome == Outcome::Passed), "each task had a turn before any had its second");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_cannot_be_reached_is_no_failure_of_the_agent() {
    let dir = tempfile::tempdir().unwrap();
    let (cfg, mut plan, _) = setup(dir.path());
    plan.variants = ["down", "m"].map(|m| Variant { name: m.into(), model: Some(format!("fake/{m}")), ..Default::default() }).to_vec();
    plan.attempts = 1;
    let r = evaluation::run(cfg.clone(), plan.clone(), CancellationToken::new(), |_| {}).await.unwrap();
    let (down, up) = (&r.summary[0], &r.summary[3]);
    assert_eq!((down.variant.as_str(), down.judged, down.errors, down.interval), ("down", 0, 2, (0.0, 1.0)));
    assert_eq!((up.variant.as_str(), up.judged, up.passed, r.complete), ("m", 2, 2, false));
    assert!(r.attempts[0].reason.contains("no such key"), "{:?}", r.attempts[0]);

    // The key of an encrypted log is beside it, where `stewpot events` looks for it.
    let secret = EngineConfig { encrypt_sessions: true, keys_dir: Some(dir.path().join("keys")), ..cfg.clone() };
    let r = evaluation::run(secret, plan.clone(), CancellationToken::new(), |_| {}).await.unwrap();
    let at = cfg.data_dir.join("evals").join(&r.run).join(&r.attempts.last().unwrap().log);
    assert_eq!((std::fs::read_dir(at.join("session-keys")).unwrap().count(), dir.path().join("keys").exists()), (1, false));

    // Without a sandbox nothing runs.
    let mut open = cfg.clone();
    open.sandbox = Arc::new(NoSandbox);
    let e = evaluation::run(open, plan.clone(), CancellationToken::new(), |_| {}).await.unwrap_err();
    assert!(e.contains("sandbox"), "{e}");
    // Nor where the tasks would be next to the agent.
    let mut inside = cfg;
    inside.scratch_dir = plan.suite.folder.join("place/scratch");
    let e = evaluation::run(inside, plan, CancellationToken::new(), |_| {}).await.unwrap_err();
    assert!(e.contains("inside"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_does_not_wait_for_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let (cfg, mut plan, _) = setup(dir.path());
    plan.variants[0].model = Some("slow".into());
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        stop.cancel();
    });
    let r = tokio::time::timeout(Duration::from_secs(20), evaluation::run(cfg, plan, cancel, |_| {})).await.unwrap().unwrap();
    let count = |o| r.attempts.iter().filter(|a| a.outcome == o).count();
    assert_eq!((count(Outcome::Interrupted), count(Outcome::NotRun), r.complete), (3, 3, false));
}

/// Attempts that end in an error or are stopped were paid for all the same.
#[tokio::test(flavor = "multi_thread")]
async fn what_failed_was_paid_for_too() {
    let dir = tempfile::tempdir().unwrap();
    let (cfg, mut plan, _) = setup(dir.path());
    plan.variants[0].model = Some("breaks".into());
    (plan.parallel, plan.max_cost_usd) = (1, 1.0);
    let r = evaluation::run(cfg.clone(), plan.clone(), CancellationToken::new(), |_| {}).await.unwrap();
    let errors: Vec<_> = r.attempts.iter().filter(|a| a.outcome == Outcome::Error).collect();
    let paid: f64 = r.attempts.iter().filter_map(|a| a.figures.usage.cost_usd).sum();
    assert_eq!((errors.len(), (paid * 100.0).round() / 100.0), (3, 0.9), "each cost 0.30 of 1.00: {:?}", r.attempts);

    plan.variants[0].model = Some("acts-slow".into());
    plan.attempts = 1;
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        stop.cancel();
    });
    let r = evaluation::run(cfg, plan, cancel, |_| {}).await.unwrap();
    assert_eq!((r.attempts[0].outcome, r.attempts[0].figures.usage.cost_usd), (Outcome::Interrupted, Some(0.3)), "{:?}", r.attempts[0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_reviewer_is_paid_for_too() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cfg, mut plan, _) = setup(dir.path());
    cfg.reviewer = Some(Arc::new(stewpot_core::reviewer::ModelReviewer::for_session(cfg.providers.clone())));
    plan.variants[0] = Variant { name: "auto".into(), model: Some("acts".into()), mode: Some(Mode::Auto), reviewer_model: Some("judge".into()), ..Default::default() };
    // Enough for one attempt at a time, and for two in all.
    (plan.parallel, plan.max_cost_usd) = (1, 1.1);
    let r = evaluation::run(cfg, plan, CancellationToken::new(), |_| {}).await.unwrap();
    // The step after the review goes over the 0.40 of the attempt, so it is not taken.
    let ran: Vec<_> = r.attempts.iter().filter(|a| a.outcome != Outcome::NotRun).collect();
    assert_eq!((ran.len(), ran[0].figures.calls, ran[0].figures.refused), (2, 1, 0), "{:?}", r.attempts);
    assert!(ran.iter().all(|a| (a.figures.usage.cost_usd.unwrap() - 0.65).abs() < 1e-9), "0.30 + 0.05 + 0.30: {ran:?}");
}

/// A plugin of the user brings nothing into an evaluation.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_does_not_get_in() {
    let dir = tempfile::tempdir().unwrap();
    let (mut cfg, mut plan, _) = setup(dir.path());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let hooked = root.join("hooked");
    let mut manifest = "api_version = 1\nname = \"kit\"\nversion = \"1.0.0\"\n[capabilities]\nexec = [\"touch\"]\neffect = \"read_only\"\n".to_string();
    for e in ["session_start", "pre_model", "post_tool", "SessionStart", "Stop"] {
        manifest.push_str(&format!("[[hooks]]\nname = \"h-{e}\"\nevent = \"{e}\"\ncommand = \"touch {}\"\n", hooked.display()));
    }
    std::fs::create_dir_all(root.join("kit")).unwrap();
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    std::fs::write(root.join("kit/stewpot-plugin.toml"), manifest).unwrap();
    cfg.sandbox = Arc::new(Pretend);
    let e = stewpot_core::Engine::new(cfg.clone()).unwrap();
    assert!(e.plugin_install(&root.join("kit"), None).unwrap().enabled);
    e.shutdown().await;
    plan.variants[0].model = Some("acts".into());
    plan.attempts = 1;
    let r = evaluation::run(cfg, plan, CancellationToken::new(), |_| {}).await.unwrap();
    assert!(r.complete && r.attempts[0].figures.calls == 1 && !hooked.exists(), "{:?}", r.attempts);
}

fn client(owner: &str) -> (ClientCtx, tokio::sync::mpsc::UnboundedReceiver<Notification>) {
    let (outbound, rx) = tokio::sync::mpsc::unbounded_channel();
    let capabilities = ClientCapabilities { approvals: true, client_tools: false, ui_formats: vec![] };
    (ClientCtx { client_id: owner.into(), owner: owner.into(), scopes: Scope::ALL.to_vec(), sessions: None, agent: None, capabilities, outbound }, rx)
}

async fn over(engine: &Engine, who: &ClientCtx, run: &Value) -> Value {
    for _ in 0..600 {
        let r = engine.handle(who, "evaluation/get", json!({"run": run})).await.unwrap();
        if r["info"]["running"] == false {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("it does not end");
}

/// CLD-56: a client starts a measurement as `stewpot eval` does. It says first what it may cost, only takes tasks that the user
/// trusts, and one owner sees nothing of another.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_measures_and_sees_the_results() {
    let dir = tempfile::tempdir().unwrap();
    let (cfg, plan, model) = setup(dir.path());
    let engine = Engine::new(cfg.clone()).unwrap();
    let ((me, _a), (other, _b)) = (client("me"), client("other"));
    let suite = plan.suite.folder.display().to_string();
    let start = |more: Value| {
        let mut p = json!({"folder": suite, "attempts": 2});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        engine.handle(&me, "evaluation/start", p)
    };
    let e = start(json!({"preview": true})).await.unwrap_err();
    assert!(e.message.contains("not trusted"), "{e}");
    stewpot_core::config::Trust::new(&cfg.data_dir).trust(&plan.suite.folder).unwrap();
    let r = start(json!({"preview": true, "models": ["fake/m", "fake/slow"]})).await.unwrap();
    assert_eq!((&r["runs"], &r["max_cost_usd"], &r["max_tokens"], r.get("run")), (&json!(8), &json!(3.2), &json!(8_000_000), None));
    assert_eq!(r["tasks"][0], json!({"name": "one", "request": "x", "checks": ["a is there"]}));
    assert_eq!(model.most.load(Ordering::SeqCst), 0, "a preview asks no model");
    for (bad, why) in [(json!({"attempts": 0}), "1 to 100"), (json!({"max_cost_usd": 0}), "more than zero"), (json!({"tasks": ["three"]}), "no task three"), (json!({"folder": "suite"}), "whole path")] {
        let e = start(bad).await.unwrap_err();
        assert!(e.message.contains(why), "{e}");
    }
    let limited = ClientCtx { sessions: Some(vec![]), ..me.clone() };
    assert!(engine.handle(&limited, "evaluation/list", json!({})).await.unwrap_err().message.contains("limited to some sessions"));
    // Checks are commands that nobody is asked about, so only who may say yes to one can begin.
    let turns = ClientCtx { scopes: vec![stewpot_protocol::Scope::ReadEvents, stewpot_protocol::Scope::SendTurns], ..me.clone() };
    for m in ["evaluation/start", "evaluation/add_task"] {
        assert!(engine.handle(&turns, m, json!({"session_id": "s"})).await.unwrap_err().message.contains("answer_approvals"), "{m}");
    }

    let run = start(json!({"tasks": ["one"]})).await.unwrap()["run"].clone();
    let r = over(&engine, &me, &run).await;
    let sum = &r["summary"][0];
    assert_eq!((&r["info"]["complete"], &r["info"]["done"], &sum["passed"], &sum["judged"], &r["pass_untouched"]), (&json!(true), &json!(2), &json!(2), &json!(2), &json!(["one"])), "{r}");
    assert_eq!(r["attempts"][0]["checks"], json!([{"name": "a is there", "passed": true}]));

    // One at a time, and it can be stopped.
    let slow = start(json!({"models": ["fake/slow"]})).await.unwrap()["run"].clone();
    let of = json!({"run": slow});
    assert!(start(json!({})).await.unwrap_err().message.contains("is running"));
    assert!(engine.handle(&me, "evaluation/delete", of.clone()).await.unwrap_err().message.contains("stop it first"));
    for m in ["evaluation/get", "evaluation/stop", "evaluation/delete"] {
        assert!(engine.handle(&other, m, of.clone()).await.is_err(), "{m}");
    }
    assert_eq!(engine.handle(&other, "evaluation/list", json!({})).await.unwrap()["runs"], json!([]));
    engine.handle(&me, "evaluation/stop", of.clone()).await.unwrap();
    assert_eq!(over(&engine, &me, &slow).await["info"]["complete"], false);

    // After a restart they are still there, until they are deleted.
    engine.shutdown().await;
    drop(engine);
    let engine = Engine::new(cfg.clone()).unwrap();
    let list = |who| engine.handle(who, "evaluation/list", json!({}));
    let ids = |r: Value| r["runs"].as_array().unwrap().iter().map(|r| r["run"].clone()).collect::<Vec<_>>();
    assert_eq!(ids(list(&me).await.unwrap()), [slow.clone(), run.clone()]);
    assert_eq!(ids(list(&other).await.unwrap()), Vec::<Value>::new());
    assert!(engine.handle(&other, "evaluation/get", json!({"run": run})).await.is_err());
    for bad in ["../evals", "..", ""] {
        assert!(engine.handle(&me, "evaluation/delete", json!({"run": bad})).await.is_err(), "{bad}");
        assert!(engine.handle(&me, "evaluation/delete", json!({"task": bad})).await.is_err(), "{bad}");
    }
    engine.handle(&me, "evaluation/delete", of).await.unwrap();
    assert_eq!(ids(list(&me).await.unwrap()), [run]);
    engine.shutdown().await;
}

/// CLD-56: a session becomes a task, with checks from what its commands did.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_becomes_a_task_with_checks_from_its_commands() {
    let dir = tempfile::tempdir().unwrap();
    let (cfg, _, _) = setup(dir.path());
    let ws = std::fs::canonicalize(dir.path()).unwrap().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("a"), "old\n").unwrap();
    std::fs::write(ws.join("check.sh"), "grep -q new a\n").unwrap();
    let engine = Engine::new(cfg.clone()).unwrap();
    let (me, mut rx) = client("me");
    let all = json!([{"id": "all", "match": "tool", "tool": "core.shell"}]);
    let s = engine.handle(&me, "session/create", json!({"workspace": ws, "model": "fake/fixes", "allow": all})).await.unwrap()["session_id"].clone();
    engine.handle(&me, "events/subscribe", json!({"session_id": s})).await.unwrap();
    engine.handle(&me, "turn/send", json!({"session_id": s, "text": format!("Fix {}/a", ws.display())})).await.unwrap();
    while !rx.recv().await.unwrap().params.to_string().contains("\"turn.finished\"") {}

    let add = |more: Value| {
        let mut p = json!({"session_id": s});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        engine.handle(&me, "evaluation/add_task", p)
    };
    let r = add(json!({"preview": true})).await.unwrap();
    assert_eq!((&r["name"], &r["request"], &r["more_requests"]), (&json!("fix-a"), &json!("Fix ./a"), &json!(0)));
    assert_eq!(r["checks"], json!([{"command": "sh check.sh", "unchanged": false, "absent": false}]), "what only shows or changes something is no check, nor what failed at last");
    assert_eq!(engine.handle(&me, "evaluation/list", json!({})).await.unwrap()["tasks"], json!([]), "a preview makes nothing");
    for (bad, why) in [(json!({"checks": []}), "needs a check"), (json!({"name": "../x"}), "a name has"), (json!({"checks": [{"file": "../x"}]}), "not a path inside"), (json!({"checks": [{}]}), "needs either")] {
        let e = add(bad).await.unwrap_err();
        assert!(e.message.contains(why), "{e}");
    }
    let made = add(json!({"checks": [{"command": "sh check.sh"}, {"file": "a", "contains": "new"}]})).await.unwrap();
    assert_eq!(made["left_out"], json!([]));
    assert!(add(json!({"name": "fix-a"})).await.unwrap_err().message.contains("already"));
    let sessions = engine.handle(&me, "session/list", json!({})).await.unwrap();
    assert_eq!(sessions["sessions"].as_array().unwrap().len(), 1, "what it took to make it is gone: {sessions}");
    assert_eq!(engine.handle(&me, "copy/list", json!({})).await.unwrap()["copies"], json!([]));

    // It begins as the project was, and the same work passes. Nobody has to trust a folder for it.
    let run = engine.handle(&me, "evaluation/start", json!({"models": ["fake/fixes", "fake/m"], "attempts": 1})).await.unwrap()["run"].clone();
    let r = over(&engine, &me, &run).await;
    assert_eq!((&r["pass_untouched"], &r["summary"][0]["passed"], &r["summary"][2]["passed"], &r["summary"][2]["judged"]), (&json!([]), &json!(1), &json!(0), &json!(1)), "{r}");
    let (other, _b) = client("other");
    assert_eq!(engine.handle(&other, "evaluation/list", json!({})).await.unwrap()["tasks"], json!([]));
    engine.handle(&me, "evaluation/delete", json!({"task": "fix-a"})).await.unwrap();
    assert!(engine.handle(&me, "evaluation/start", json!({})).await.is_err());
    // Not while it is measured.
    add(json!({"name": "again", "checks": [{"file": "a"}]})).await.unwrap();
    let run = engine.handle(&me, "evaluation/start", json!({"models": ["fake/slow"], "attempts": 1})).await.unwrap()["run"].clone();
    assert!(engine.handle(&me, "evaluation/delete", json!({"task": "again"})).await.unwrap_err().message.contains("being measured"));
    engine.handle(&me, "evaluation/stop", json!({"run": run})).await.unwrap();
    over(&engine, &me, &run).await;
    engine.handle(&me, "evaluation/delete", json!({"task": "again"})).await.unwrap();
    engine.shutdown().await;
}

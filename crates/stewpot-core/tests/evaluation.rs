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
use stewpot_core::EngineConfig;
use stewpot_protocol::*;
use tokio_util::sync::CancellationToken;

/// Answers at once, for 30 cents. The model `down` never answers, and `slow` takes a minute.
/// `breaks` answers, and then the log of its session is gone. `acts` runs a command first, and
/// `acts-slow` then takes a minute. Reviews cost 5 cents.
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

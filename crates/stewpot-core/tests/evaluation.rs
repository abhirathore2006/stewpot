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
#[derive(Default)]
struct Costs {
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
        self.most.fetch_max(self.now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(if req.model == "slow" { 60_000 } else { 50 })).await;
        self.now.fetch_sub(1, Ordering::SeqCst);
        let usage = Usage { input_tokens: 100, cost_usd: Some(0.3), ..Default::default() };
        Ok(ModelResponse { message: Message::assistant_text("done"), stop_reason: StopReason::EndTurn, usage, model: req.model.clone() })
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

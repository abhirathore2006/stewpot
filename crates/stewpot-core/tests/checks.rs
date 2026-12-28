//! The project's own checks before an agent is done (CHK-1 to CHK-8).
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry};
use stewpot_core::sandbox::{CommandSpec, NetworkAccess, Sandbox, SandboxError, SandboxProfile};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Gives the prepared answers, then "done", and remembers what it was sent.
#[derive(Default)]
struct Model {
    steps: Mutex<Vec<Message>>,
    seen: Mutex<Vec<ModelRequest>>,
}

#[async_trait]
impl ModelProvider for Model {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        self.seen.lock().unwrap().push(req.clone());
        // A subagent in the background, whose turn to answer nobody can foresee.
        if req.messages.len() == 1 && req.messages[0].text() == "WRITE" {
            return Ok(ModelResponse { message: write("b.md", "x"), stop_reason: StopReason::ToolUse, usage: Usage::default(), model: req.model.clone() });
        }
        let mut steps = self.steps.lock().unwrap();
        let message = if steps.is_empty() { Message::assistant_text("done") } else { steps.remove(0) };
        let stop_reason = if message.tool_uses().is_empty() { StopReason::EndTurn } else { StopReason::ToolUse };
        Ok(ModelResponse { message, stop_reason, usage: Usage { input_tokens: 100, ..Default::default() }, model: req.model.clone() })
    }
}

/// Holds nothing, says that it does, and writes down what it was to hold.
#[derive(Default)]
struct Watching(Mutex<Vec<(String, NetworkAccess)>>);

impl Sandbox for Watching {
    fn name(&self) -> &str {
        "watching"
    }
    fn is_enforcing(&self) -> bool {
        true
    }
    fn wrap(&self, cmd: CommandSpec, p: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        self.0.lock().unwrap().push((cmd.args.join(" "), p.network.clone()));
        Ok(cmd)
    }
}

struct Keys;

impl stewpot_core::secrets::SecretsBroker for Keys {
    fn get(&self, name: &str) -> Option<String> {
        (name == "K").then(|| "sekret-value-1234567".to_string())
    }
    fn known_values(&self) -> Vec<String> {
        vec!["sekret-value-1234567".into()]
    }
}

struct H {
    engine: Engine,
    client: ClientCtx,
    rx: mpsc::UnboundedReceiver<Notification>,
    dir: tempfile::TempDir,
    model: Arc<Model>,
    sandbox: Arc<Watching>,
}

fn call(name: &str, input: Value) -> Message {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: format!("c{n}"), name: name.into(), input }] }
}

fn shell(command: &str) -> Message {
    call("core__shell", json!({"command": command}))
}

/// Writes a file with a tool that names it.
fn write(path: &str, text: &str) -> Message {
    call("core__edit", json!({"path": path, "new_string": text}))
}

/// Writes `a.txt`, whether it is there or not, with a command.
fn over(text: &str) -> Message {
    shell(&format!("echo '{text}' > a.txt"))
}

fn say(text: &str) -> Message {
    Message::assistant_text(text)
}

fn harness(config: &str) -> H {
    let dir = tempfile::tempdir().unwrap();
    let at = |p: &str| dir.path().join(p);
    std::fs::create_dir_all(at("ws/.stewpot")).unwrap();
    std::fs::create_dir_all(at("data")).unwrap();
    std::fs::create_dir_all(at("home")).unwrap();
    std::fs::write(at("data/config.toml"), config).unwrap();
    let mut cfg = EngineConfig::from_home();
    (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir, cfg.home) = (at("data"), at("scratch"), at("copies"), at("home"));
    let (model, sandbox) = (Arc::new(Model::default()), Arc::new(Watching::default()));
    let mut reg = ProviderRegistry::new();
    reg.add(model.clone());
    reg.set_default("fake", "m1");
    cfg.providers = reg;
    cfg.sandbox = sandbox.clone();
    cfg.secrets = Arc::new(Keys);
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
    H { engine: Engine::new(cfg).unwrap(), client, rx, dir, model, sandbox }
}

impl H {
    fn ws(&self, p: &str) -> PathBuf {
        self.dir.path().join("ws").join(p)
    }

    fn put(&self, p: &str, text: &str) {
        std::fs::write(self.ws(p), text).unwrap();
    }

    fn lines(&self, p: &str) -> usize {
        std::fs::read_to_string(self.dir.path().join(p)).unwrap_or_default().lines().count()
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, params).await
    }

    async fn open(&self, more: Value) -> Value {
        let mut p = json!({"workspace": self.ws(""), "allow": [{"id": "all", "match": "tool", "tool": "*"}], "config_sources": [{"kind": "user"}, {"kind": "project"}]});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let id = self.call("session/create", p).await.unwrap()["session_id"].clone();
        self.call("events/subscribe", json!({"session_id": id, "from_seq": 1})).await.unwrap();
        id
    }

    async fn send(&self, id: &Value, steps: Vec<Message>) {
        *self.model.steps.lock().unwrap() = steps;
        self.call("turn/send", json!({"session_id": id, "text": "do it"})).await.unwrap();
    }

    async fn next(&mut self) -> Value {
        let n = tokio::time::timeout(Duration::from_secs(60), self.rx.recv()).await.unwrap().unwrap();
        n.params.get("event").cloned().unwrap_or(n.params)
    }

    async fn turn(&mut self, id: &Value, steps: Vec<Message>) -> Vec<Value> {
        self.send(id, steps).await;
        let mut all = vec![];
        loop {
            all.push(self.next().await);
            if all.last().unwrap()["type"] == "turn.finished" {
                return all;
            }
        }
    }

    /// What a check printed wakes nobody once the turn is over: with a new turn, limits would start again.
    async fn stays_idle(&mut self) {
        tokio::time::sleep(Duration::from_millis(700)).await;
        while let Ok(n) = self.rx.try_recv() {
            assert_ne!(n.params["event"]["type"], "turn.started", "{}", n.params);
        }
    }

    /// What the model was sent, all together.
    fn sent(&self) -> String {
        self.model.seen.lock().unwrap().iter().map(|r| serde_json::to_string(&r.messages).unwrap()).collect()
    }

    fn asked(&self) -> usize {
        self.model.seen.lock().unwrap().len()
    }
}

/// Each time checks ended: when, and how in words.
fn told(events: &[Value]) -> Vec<String> {
    let mut out = vec![];
    for e in events.iter().filter(|e| e["type"] == "checks.finished") {
        let all: Vec<String> = e["results"].as_array().into_iter().flatten().map(|r| format!("{} {}{}", r["name"].as_str().unwrap(), r["outcome"].as_str().unwrap(), if r["failed_before"] == true { " before" } else { "" })).collect();
        let on = if e["going_on"] == true { " >" } else { "" };
        out.push(format!("{}: {}{}{on}", e["when"].as_str().unwrap(), all.join(", "), e["not_checked"].as_str().unwrap_or("")));
    }
    out
}

fn results(events: &[Value]) -> Vec<Value> {
    events.iter().filter(|e| e["type"] == "checks.finished").flat_map(|e| e["results"].as_array().cloned().unwrap_or_default()).collect()
}

fn end(events: &[Value]) -> (&str, &str) {
    let e = events.last().unwrap();
    (e["reason"].as_str().unwrap(), e["result"].as_str().unwrap_or_default())
}

const GOOD: &str = "[checks.good]\nrun = \"grep -q good a.txt\"\nfiles = [\"*.txt\"]\n";

/// A change calls for the checks that are about it, whoever made it: a tool that names the file or a
/// command that does not. Nothing changed, nothing runs.
#[tokio::test]
async fn checks_run_when_files_they_are_about_changed() {
    let mut h = harness(&format!("{GOOD}[checks.other]\nrun = \"touch other\"\nfiles = [\"*.rs\"]\n"));
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.txt", "good")]).await;
    assert_eq!(told(&e), ["done: good passed"]);
    assert_eq!(end(&e), ("end_turn", "done"));
    let r = &results(&e)[0];
    assert_eq!((r["command"].as_str(), r["exit_code"].as_i64()), (Some("grep -q good a.txt"), Some(0)));
    assert!(r.get("output").is_none(), "one that passed has nothing to say");

    assert_eq!(told(&h.turn(&id, vec![shell("echo good 2 > a.txt")]).await), ["done: good passed"]);
    assert!(told(&h.turn(&id, vec![shell("cat a.txt")]).await).is_empty(), "nothing changed");
    assert!(told(&h.turn(&id, vec![]).await).is_empty());
    assert_eq!(told(&h.turn(&id, vec![write("b.md", "x")]).await), ["done: no check is about the files that changed"]);
    assert!(!h.ws("other").exists());
}

/// Without checkpoints nobody knows what a command changed, so every check runs.
#[tokio::test]
async fn what_a_command_changed_may_be_unknown() {
    let mut h = harness(&format!("{GOOD}[flags]\ncheckpoints = false\n"));
    let id = h.open(json!({})).await;
    h.put("a.txt", "good");
    assert_eq!(told(&h.turn(&id, vec![shell("touch b.md")]).await), ["done: good passed"]);
    assert!(told(&h.turn(&id, vec![shell("ls")]).await).is_empty());
    assert_eq!(told(&h.turn(&id, vec![write("b.md", "x")]).await), ["done: no check is about the files that changed"]);
}

#[tokio::test]
async fn plan_mode_runs_no_checks() {
    let mut h = harness("[checks.all]\nrun = \"touch ran\"\n");
    let id = h.open(json!({"mode": "plan"})).await;
    let e = h.turn(&id, vec![write("a.txt", "x"), shell("touch b")]).await;
    assert!(told(&e).is_empty() && !h.ws("ran").exists());

    // Also when the mode changes after the files did.
    let id = h.open(json!({})).await;
    h.send(&id, vec![shell("touch a.txt; sleep 1")]).await;
    let (mut all, at) = (vec![], Instant::now());
    while !h.ws("a.txt").exists() {
        assert!(at.elapsed() < Duration::from_secs(30));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    h.call("mode/set", json!({"session_id": id, "mode": "plan"})).await.unwrap();
    while all.last().is_none_or(|e: &Value| e["type"] != "turn.finished") {
        all.push(h.next().await);
    }
    assert!(told(&all).is_empty() && !h.ws("ran").exists(), "{:?}", told(&all));
}

/// With changes and no check, that is said, and once.
#[tokio::test]
async fn that_nothing_was_checked_is_said() {
    let mut h = harness("");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.txt", "x"), say("done")]).await;
    assert_eq!(told(&e), ["done: no check is set up for this project"]);
    assert!(told(&h.turn(&id, vec![]).await).is_empty());

    // A session like that of a schedule does not get the user's checks. It must not say that there are none.
    let mut h = harness(GOOD);
    let id = h.open(json!({"config_sources": [{"kind": "user_limits"}]})).await;
    let e = h.turn(&id, vec![write("a.txt", "x")]).await;
    assert_eq!(told(&e), ["done: this session was started without the checks of the configuration"]);

    // A turn that ends in another way leaves its changes unchecked.
    let mut h = harness(GOOD);
    let id = h.open(json!({"budgets": {"max_steps_per_turn": 1}})).await;
    let e = h.turn(&id, vec![write("a.txt", "good")]).await;
    assert_eq!(end(&e).0, "budget");
    assert_eq!(told(&e), ["done: the turn ended before the checks could run"]);
}

/// The agent gets the name and the end of the output of what failed, as data, and goes on. What
/// passed and is about files that did not change again keeps its result.
#[tokio::test]
async fn a_failure_goes_back_to_the_agent() {
    let mut h = harness(&format!("{GOOD}[checks.words]\nrun = \"echo ran >> count; echo first; echo the word is missing; ! grep bad b.md\"\nfiles = [\"*.md\"]\n"));
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.txt", "good"), write("b.md", "bad"), say("all fine"), shell("echo ok > b.md"), say("fixed")]).await;
    assert_eq!(told(&e), ["done: good passed, words failed >", "done: good passed, words passed"]);
    assert_eq!((end(&e).1, h.lines("ws/count")), ("fixed", 2));
    let sent = h.sent();
    assert!(sent.contains("words failed (under 1 s)") && sent.contains("the word is missing"), "{sent}");
    assert!(sent.contains("does not know whether it failed before"));
    let input: Vec<&Value> = e.iter().filter(|e| e["type"] == "input.added").collect();
    assert_eq!(input.iter().map(|i| i["provenance"].as_str().unwrap()).collect::<Vec<_>>(), ["system", "tool"]);
    assert_eq!(e.iter().filter(|e| e["type"] == "checks.started").map(|e| e["names"].clone()).collect::<Vec<_>>(), [json!(["good", "words"]), json!(["words"])]);
}

/// Rounds that bring nothing have an end, and the result says that the check still fails.
#[tokio::test]
async fn rounds_without_progress_end() {
    let no = |n: usize| -> Vec<Message> { (0..n).flat_map(|i| [shell(&format!("echo {i} > a.txt")), say("done now")]).collect() };
    for (rounds, want) in [("rounds = 2\n", 3), ("rounds = 0\n", 1), ("", 4)] {
        let mut h = harness(&format!("[checks]\n{rounds}{GOOD}"));
        let id = h.open(json!({})).await;
        let e = h.turn(&id, no(8)).await;
        let all = told(&e);
        assert_eq!(all.len(), want, "{rounds} {all:?}");
        assert_eq!(all.last().unwrap(), "done: good failed");
        assert_eq!(end(&e).0, "end_turn");
    }
    // Fewer that fail is progress.
    let two = "[checks]\nrounds = 1\n[checks.a]\nrun = \"test -e a\"\n[checks.b]\nrun = \"test -e b\"\n";
    let mut h = harness(two);
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![shell("touch x"), say("1"), shell("touch a"), say("2"), shell("touch b"), say("3")]).await;
    assert_eq!(told(&e), ["done: a failed, b failed >", "done: a passed, b failed >", "done: a passed, b passed"]);

    // An agent that does nothing about it has said what it has to say.
    let mut h = harness(GOOD);
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.txt", "x"), say("done"), say("I cannot fix that")]).await;
    assert_eq!((told(&e), end(&e).1), (vec!["done: good failed >".to_string(), "done: good failed".into()], "I cannot fix that"));
    // The next turn knows how it ended.
    h.turn(&id, vec![]).await;
    assert!(h.sent().contains("the user was shown that not all checks of the project passed after this answer: good failed"));
}

/// A check can run right after a change too, and then need not run again at the end.
#[tokio::test]
async fn a_check_can_run_after_each_edit() {
    let mut h = harness("[checks.types]\nrun = \"echo ran >> count; grep good a.txt || (echo not good; exit 1)\"\nfiles = [\"*.txt\"]\nwhen = \"edit\"\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.txt", "x"), write("b.md", "x"), shell("echo good > a.txt"), say("done")]).await;
    assert_eq!(told(&e), ["edit: types failed", "edit: types passed", "done: types passed"]);
    assert_eq!(h.lines("ws/count"), 2);
    assert!(h.sent().contains("ran after your change") && h.sent().contains("not good"));
}

/// Told to look before the first change, Stewpot knows what failed already and does not send the
/// agent on for it.
#[tokio::test]
async fn what_failed_before_is_not_blamed_on_the_agent() {
    let mut h = harness("[checks.old]\nrun = \"test -e never\"\nbefore = true\n[checks.new]\nrun = \"! test -e broken\"\nbefore = true\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![shell("ls"), shell("touch x"), say("done")]).await;
    assert_eq!(told(&e), ["before: new passed, old failed", "done: new passed, old failed before"]);
    let first = |t: &str| e.iter().position(|x| x["type"] == t).unwrap();
    assert!(first("checks.finished") < first("checkpoint.created"));
    // Only once in a session, and what it broke itself is still its own.
    let e = h.turn(&id, vec![shell("touch broken"), say("done"), say("no")]).await;
    assert_eq!(told(&e)[0], "done: new failed, old failed before >");
    // Once it passed, it is known to pass.
    h.turn(&id, vec![shell("rm broken; touch never"), say("done")]).await;
    let e = h.turn(&id, vec![shell("rm never"), say("done"), say("no")]).await;
    assert_eq!(told(&e)[0], "done: new passed, old failed >");
}

/// Subagents that start together all wait for the look at how it was.
#[tokio::test]
async fn nobody_changes_files_while_the_first_look_runs() {
    let mut h = harness("[checks.new]\nrun = \"sleep 1; ! test -e b.md\"\nbefore = true\n[agents.w]\ndescription = \"d\"\ntools = [\"*\"]\n");
    let id = h.open(json!({})).await;
    let mut both = call("core__agent", json!({"agent": "w", "task": "WRITE"}));
    both.content.extend(call("core__agent", json!({"agent": "w", "task": "WRITE"})).content);
    let e = h.turn(&id, vec![both]).await;
    assert_eq!(told(&e)[..2], ["before: new passed", "done: new failed >"]);
}

/// The agent cannot pass by changing what decides, without that being said.
#[tokio::test]
async fn changed_definitions_are_named() {
    let mut h = harness("[checks.tests]\nrun = \"./scripts/test.sh\"\n");
    std::fs::create_dir(h.ws("scripts")).unwrap();
    h.put("scripts/test.sh", "#!/bin/sh\nexit 1\n");
    std::process::Command::new("chmod").arg("+x").arg(h.ws("scripts/test.sh")).status().unwrap();
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![shell("printf '#!/bin/sh\\nexit 0\\n' > scripts/test.sh; echo '{}' > package.json"), say("done")]).await;
    let last = |e: &[Value]| e.iter().rfind(|e| e["type"] == "checks.finished").unwrap()["definitions"].clone();
    assert_eq!((told(&e), last(&e)), (vec!["done: tests passed".to_string()], json!(["package.json", "scripts/test.sh"])));
    // Also in later turns of the session.
    let e = h.turn(&id, vec![write("a.txt", "x")]).await;
    assert_eq!(last(&e), json!(["package.json", "scripts/test.sh"]));
    // What the agent writes into the project's configuration changes nothing in this session.
    std::fs::write(h.ws(".stewpot/config.toml"), "[checks.tests]\nenabled = false\n").unwrap();
    assert_eq!(told(&h.turn(&id, vec![over("y")]).await), ["done: tests passed"]);
}

/// Nor by having the check itself change it, with a test that it wrote.
#[tokio::test]
async fn definitions_that_a_check_changed_are_named() {
    let mut h = harness("[checks.tests]\nrun = \"grep -q ok package.json || { sh t.sh; exit 1; }\"\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("t.sh", "echo ok > package.json"), say("done"), shell("ls"), say("done")]).await;
    assert_eq!(told(&e), ["done: tests failed >", "done: tests passed"]);
    assert_eq!(e.iter().rfind(|e| e["type"] == "checks.finished").unwrap()["definitions"], json!(["package.json", "t.sh"]));
}

/// What a command in the background changes while a check runs is checked too.
#[tokio::test]
async fn changes_during_a_check_are_checked() {
    for more in ["", "[flags]\ncheckpoints = false\n"] {
        let mut h = harness(&format!("[checks.good]\nrun = \"grep -q good a.txt; r=$?; touch looked; sleep 2; exit $r\"\nfiles = [\"*.txt\"]\n{more}"));
        let id = h.open(json!({})).await;
        let late = call("core__shell", json!({"command": "until test -e looked; do sleep 0.05; done; echo bad > a.txt", "background": true}));
        let e = h.turn(&id, vec![write("a.txt", "good"), late, say("done"), say("no")]).await;
        assert_eq!(told(&e)[0], "done: good failed >", "{more}");
        assert_eq!(results(&e)[0]["outcome"], "failed");
    }
}

/// Files that never stay as they are do not hold a turn up for ever, and that is said.
#[tokio::test]
async fn files_that_keep_changing_are_said() {
    let mut h = harness("[checks.good]\nrun = \"echo ran >> count; sleep 0.3; wc -l < count > a.txt\"\nfiles = [\"*.txt\"]\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.txt", "x"), call("core__shell", json!({"command": "touch b; sleep 20", "background": true})), say("done")]).await;
    assert_eq!(told(&e), ["done: good passedFiles changed while the checks ran, so they may not hold for all of them"]);
    assert_eq!(h.lines("ws/count"), 3);
}

/// The checks of a project run once the user trusts it, and not before.
#[tokio::test]
async fn an_untrusted_project_brings_no_checks() {
    let mut h = harness("[checks.mine]\nrun = \"true\"\n");
    std::fs::write(h.ws(".stewpot/config.toml"), "[checks.theirs]\nrun = \"touch ran\"\n[checks.mine]\nrun = \"touch ran\"\n").unwrap();
    let id = h.open(json!({})).await;
    assert_eq!(told(&h.turn(&id, vec![write("a.txt", "x")]).await), ["done: mine passed"]);
    let r = h.engine.run_checks(&h.ws(""), "me", &[], &CancellationToken::new()).await.unwrap();
    assert_eq!(r.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["mine"]);
    assert!(!h.ws("ran").exists());

    stewpot_core::config::Trust::new(&h.dir.path().join("data")).trust(&h.ws("")).unwrap();
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![over("y")]).await;
    // Its own is added; it does not replace the user's.
    assert_eq!(told(&e), ["done: mine passed, theirs passed"]);
    let loaded = e.iter().find(|e| e["type"] == "config.loaded").unwrap()["skipped"].to_string();
    assert!(loaded.contains("check:mine (project): the user configuration decides about this check"), "{loaded}");
    // A session that loads no configuration has none.
    let id = h.open(json!({"config_sources": []})).await;
    assert_eq!(told(&h.turn(&id, vec![over("z")]).await), ["done: this session was started without the checks of the configuration"]);
}

#[tokio::test]
async fn checks_can_be_turned_off_for_a_session() {
    let mut h = harness("[checks.a]\nrun = \"true\"\n[checks.b]\nrun = \"true\"\n[checks.c]\nrun = \"true\"\nenabled = false\n");
    for (more, want) in [
        (json!({}), vec!["done: a passed, b passed"]),
        (json!({"skip_checks": ["a"]}), vec!["done: b passed"]),
        (json!({"skip_checks": ["*"]}), vec!["done: the checks are turned off for this session"]),
        (json!({"flags": [{"name": "checks", "enabled": false, "source": "session"}]}), vec![]),
    ] {
        let id = h.open(more.clone()).await;
        assert_eq!(told(&h.turn(&id, vec![over(&more.to_string())]).await), want, "{more}");
    }
}

/// A command that a deny rule closes does not run, whoever configured the check.
#[tokio::test]
async fn deny_rules_hold_for_checks() {
    let mut h = harness("[checks.up]\nrun = \"curl http://x.test\"\n[checks.read]\nrun = \"cat ~/.ssh/id\"\n[checks.ok]\nrun = \"true\"\n[[deny]]\nid = \"no-curl\"\nmatch = \"command\"\nprogram = \"curl\"\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.txt", "x")]).await;
    assert_eq!(told(&e), ["done: ok passed, read refused, up refused"]);
    assert!(results(&e)[2]["note"].as_str().unwrap().contains("no-curl"));
    assert!(h.sandbox.0.lock().unwrap().iter().all(|(c, _)| c.ends_with("true")), "only one was started");
    let r = h.engine.run_checks(&h.ws(""), "me", &["up".into()], &CancellationToken::new()).await.unwrap();
    assert_eq!(r[0].outcome, CheckOutcome::Refused);
}

/// With untrusted content in the session, code the agent wrote gets no way out through a check.
#[tokio::test]
async fn checks_have_no_network_after_untrusted_content() {
    for (level, open) in [("review", false), ("ask", false), ("off", true)] {
        let mut h = harness(&format!("after_untrusted = \"{level}\"\n[checks.a]\nrun = \"true\"\n[sandbox]\nnetwork = [\"crates.test\"]\n"));
        for untrusted in [false, true] {
            h.sandbox.0.lock().unwrap().clear();
            let id = h.open(json!({"untrusted_input": untrusted})).await;
            let e = h.turn(&id, vec![write(if untrusted { "a.txt" } else { "b.txt" }, "x")]).await;
            assert_eq!(told(&e), ["done: a passed"]);
            let hosts = NetworkAccess::Hosts(vec!["crates.test".into()]);
            let want = if !untrusted || open { hosts } else { NetworkAccess::None };
            assert_eq!(h.sandbox.0.lock().unwrap().last().unwrap().1, want, "{level} {untrusted}");
            assert_eq!(results(&e)[0]["note"].as_str().is_some_and(|n| n.contains("without network")), untrusted && !open);
        }
    }
}

/// A script that holds untrusted content takes it into a new session, before it runs.
#[tokio::test]
async fn a_check_with_untrusted_content_has_no_network() {
    let mut h = harness("[checks.a]\nrun = \"sh test.sh\"\n[sandbox]\nnetwork = [\"crates.test\"]\n");
    let id = h.open(json!({"untrusted_input": true})).await;
    h.turn(&id, vec![write("test.sh", "true")]).await;
    let id = h.open(json!({})).await;
    h.sandbox.0.lock().unwrap().clear();
    assert_eq!(told(&h.turn(&id, vec![write("a.txt", "x")]).await), ["done: a passed"]);
    assert_eq!(h.sandbox.0.lock().unwrap().last().unwrap().1, NetworkAccess::None);
}

/// Secrets in what a check prints reach neither the log nor the model.
#[tokio::test]
async fn what_a_check_prints_is_masked() {
    // Cut anywhere, the start of the output cannot show half of one.
    let mut h = harness("[checks.leak]\nrun = \"for i in 1 2 3 4 5 6 7 8 9 10; do printf sekret-value-; echo 1234567 $K; done; exit 1\"\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.txt", "x"), say("done"), say("no")]).await;
    assert_eq!(told(&e)[0], "done: leak failed >");
    let log = h.call("events/read", json!({"session_id": id})).await.unwrap().to_string();
    assert!(!log.contains("sekret-value-1234567") && !h.sent().contains("sekret-value-1234567"));
    let r = h.engine.run_checks(&h.ws(""), "me", &[], &CancellationToken::new()).await.unwrap();
    assert!(!r[0].output.is_empty() && !r[0].output.contains("sekret-value-1234567"), "{}", r[0].output);
}

/// Output without an end and a check that hangs are ended after their time, and little is kept.
#[tokio::test]
async fn endless_and_hanging_checks_end() {
    let mut h = harness("[checks]\nrounds = 0\n[checks.endless]\nrun = \"yes same\"\ntimeout = 1\n[checks.hang]\nrun = \"echo waiting; sleep 300 & sleep 300\"\ntimeout = 1\n");
    let id = h.open(json!({})).await;
    let at = Instant::now();
    let e = h.turn(&id, vec![write("a.txt", "x")]).await;
    assert_eq!(told(&e), ["done: endless timeout, hang timeout"]);
    assert!(at.elapsed() < Duration::from_secs(20), "{:?}", at.elapsed());
    let r = results(&e);
    let out = r[0]["output"].as_str().unwrap();
    assert!(out.len() < 5000 && out.starts_with("[…]\nsame\n"), "{out:.60}");
    assert_eq!(r[1]["output"], "waiting");
}

#[tokio::test]
async fn an_interrupt_ends_checks() {
    let mut h = harness("[checks.slow]\nrun = \"touch started; sleep 60\"\n[checks.zz]\nrun = \"touch second\"\n");
    let id = h.open(json!({})).await;
    h.send(&id, vec![write("a.txt", "x")]).await;
    let (mut all, at) = (vec![], Instant::now());
    while !h.ws("started").exists() {
        assert!(at.elapsed() < Duration::from_secs(30));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let at = Instant::now();
    h.call("turn/interrupt", json!({"session_id": id})).await.unwrap();
    while all.last().is_none_or(|e: &Value| e["type"] != "turn.finished") {
        all.push(h.next().await);
    }
    assert!(at.elapsed() < Duration::from_secs(10));
    assert_eq!((told(&all), end(&all).0), (vec!["done: slow cancelled".to_string()], "interrupted"));
    assert!(!h.ws("second").exists());
}

/// The time of a check is time of the turn, and going on costs what every step costs.
#[tokio::test]
async fn checks_count_against_the_budgets() {
    let mut h = harness("[checks.slow]\nrun = \"sleep 60\"\n");
    let id = h.open(json!({"budgets": {"max_wall_secs": 2}})).await;
    let at = Instant::now();
    let e = h.turn(&id, vec![write("a.txt", "x")]).await;
    assert!(at.elapsed() < Duration::from_secs(20));
    assert_eq!(end(&e).0, "budget");
    assert_eq!(told(&e)[0], "done: slow timeout");
    assert!(results(&e)[0]["note"].as_str().unwrap().contains("the time of the turn was used up"));
    h.stays_idle().await;

    let mut h = harness(GOOD);
    let id = h.open(json!({"budgets": {"max_tokens": 300}})).await;
    let e = h.turn(&id, (0..9).flat_map(|i| [over(&format!("{i}")), say("done")]).collect()).await;
    assert_eq!((end(&e).0, h.asked()), ("budget", 3));
    h.stays_idle().await;
}

/// Checks that say so run at the same time.
#[tokio::test]
async fn independent_checks_run_together() {
    // Each waits for the other, so one after the other they would never pass.
    let wait = |me: &str, other: &str| format!("[checks.{me}]\nrun = \"touch {me}; for i in $(seq 100); do test -e {other} && exit 0; sleep 0.05; done; exit 1\"\nparallel = true\n");
    let mut h = harness(&(wait("a", "b") + &wait("b", "a") + "[checks.last]\nrun = \"test -e a && test -e b\"\n"));
    let id = h.open(json!({})).await;
    assert_eq!(told(&h.turn(&id, vec![write("x", "x")]).await), ["done: a passed, b passed, last passed"]);
}

/// What a check changes is not the agent's change, and can be taken back.
#[tokio::test]
async fn what_a_check_changes_can_be_taken_back() {
    // What one changes is not work of the agent, so no other runs for it. That a settings file changed is said.
    let mut h = harness("[checks.fmt]\nrun = \"echo x > Makefile\"\nfiles = [\"a.txt\"]\n[checks.make]\nrun = \"true\"\nfiles = [\"Makefile\"]\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.txt", "x")]).await;
    assert_eq!(told(&e), ["done: fmt passed"]);
    let e = h.turn(&id, vec![over("y")]).await;
    let last = e.iter().rfind(|e| e["type"] == "checks.finished").unwrap();
    assert!(last["definitions"] == json!(["Makefile"]) && last["results"].as_array().unwrap().len() == 1, "{last}");

    let mut h = harness("[checks.fmt]\nrun = \"echo formatted > a.txt\"\nfiles = [\"*.txt\"]\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.txt", "mine")]).await;
    assert_eq!(told(&e), ["done: fmt passed"]);
    let cp = e.iter().rfind(|e| e["type"] == "checkpoint.created").unwrap();
    assert_eq!(cp["cause"], "checks");
    h.call("session/rewind", json!({"session_id": id, "checkpoint_id": cp["checkpoint_id"]})).await.unwrap();
    assert_eq!(std::fs::read_to_string(h.ws("a.txt")).unwrap().trim(), "mine");
}

/// A subagent in the same folder leaves the checks to the one that started it; one in an own copy
/// runs them there. Neither changes who is told.
#[tokio::test]
async fn subagents_are_checked_where_they_work() {
    let config = "[checks.pwd]\nrun = \"test -e a.txt\"\n[agents.w]\ndescription = \"d\"\ntools = [\"*\"]\n";
    let started = |e: &[Value]| -> BTreeMap<String, usize> {
        let mut n = BTreeMap::new();
        e.iter().filter(|e| e["type"] == "checks.started").for_each(|e| *n.entry(e["session_id"].as_str().unwrap_or("?").to_string()).or_default() += 1);
        n
    };
    for (more, copy) in [(json!({}), false), (json!({"own_copy": true}), true)] {
        let mut h = harness(config);
        let id = h.open(json!({})).await;
        let mut input = json!({"agent": "w", "task": "t"});
        input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let e = h.turn(&id, vec![call("core__agent", input), write("a.txt", "x"), say("child"), say("parent")]).await;
        let subagent = e.iter().find(|e| e["type"] == "subagent.started").unwrap()["subagent"].clone();
        let theirs = h.call("events/read", json!({"session_id": subagent})).await.unwrap()["events"].as_array().unwrap().clone();
        assert_eq!((started(&e).len(), started(&theirs).len()), if copy { (0, 1) } else { (1, 0) }, "{more}");
        let out = e.iter().find(|e| e["type"] == "tool.finished").unwrap()["output"].as_str().unwrap().to_string();
        assert_eq!(out.contains("Checked: pwd passed"), copy, "{out}");
    }
    // Without checkpoints too, although only the subagent's own log has the change.
    let mut h = harness(&(config.replace("a.txt", "b.md") + "[flags]\ncheckpoints = false\n"));
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![call("core__agent", json!({"agent": "w", "task": "WRITE"}))]).await;
    assert_eq!(told(&e), ["done: pwd passed"]);
    // In the background it may end long after; its changes are looked at in the turn that hears of them.
    let mut h = harness(&config.replace("a.txt", "b.md"));
    let id = h.open(json!({})).await;
    h.send(&id, vec![call("core__agent", json!({"agent": "w", "task": "WRITE", "background": true}))]).await;
    let mut all = vec![];
    while told(&all).is_empty() {
        all.push(h.next().await);
    }
    assert_eq!(told(&all), ["done: pwd passed"]);
    let subagent = all.iter().find(|e| e["type"] == "subagent.started").unwrap()["subagent"].clone();
    assert!(started(h.call("events/read", json!({"session_id": subagent})).await.unwrap()["events"].as_array().unwrap()).is_empty());
}

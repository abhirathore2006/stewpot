//! Language servers (LSP-1 to LSP-9), with a server that a script plays.
#![cfg(unix)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry};
use stewpot_core::sandbox::{CommandSpec, NetworkAccess, Sandbox, SandboxError, SandboxProfile};
use stewpot_core::store::{FileStore, OpenedLog, Store, StoreLock};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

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
        let mut steps = self.steps.lock().unwrap();
        let message = if steps.is_empty() { Message::assistant_text("done") } else { steps.remove(0) };
        let stop_reason = if message.tool_uses().is_empty() { StopReason::EndTurn } else { StopReason::ToolUse };
        Ok(ModelResponse { message, stop_reason, usage: Usage::default(), model: req.model.clone() })
    }
}

/// Holds nothing, says that it does if told to, and writes down what it was to hold.
#[derive(Default)]
struct Watching(Mutex<Vec<(CommandSpec, SandboxProfile)>>, bool);

impl Sandbox for Watching {
    fn name(&self) -> &str {
        "watching"
    }
    fn is_enforcing(&self) -> bool {
        self.1
    }
    fn wrap(&self, cmd: CommandSpec, p: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        self.0.lock().unwrap().push((cmd.clone(), p.clone()));
        // Where a real one has a proxy, which writes down where a command goes.
        if let Some(r) = p.reached.as_ref().filter(|_| cmd.args.iter().any(|a| a.contains("# reaches a host"))) {
            r.reached("example.com");
        }
        Ok(cmd)
    }
}

struct Keys;

impl stewpot_core::secrets::SecretsBroker for Keys {
    fn get(&self, _: &str) -> Option<String> {
        None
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

fn write(path: &str, text: &str) -> Message {
    call("core__edit", json!({"path": path, "new_string": text}))
}

fn change(path: &str, old: &str, new: &str) -> Message {
    call("core__edit", json!({"path": path, "old_string": old, "new_string": new}))
}

fn read(path: &str) -> Message {
    call("core__read", json!({"path": path}))
}

fn ask(input: Value) -> Message {
    call("core__lsp", input)
}

fn python() -> String {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let all = std::env::split_paths(&path).map(|d| d.join("python3")).chain(["/usr/bin/python3".into()]);
    all.into_iter().find(|p| p.is_file()).expect("python3").display().to_string()
}

/// The entry of the server, with `args` for it and more lines. It waits long, as test machines are slow.
fn toy(name: &str, args: &[&str], more: &str) -> String {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake/lsp_server.py");
    let args: Vec<&str> = [script].into_iter().chain(args.iter().copied()).collect();
    let wait = if more.contains("diagnostics_timeout") { "" } else { "diagnostics_timeout = 30\n" };
    format!("[lsp_servers.{name}]\ncommand = {:?}\nargs = {args:?}\nextensions = [\".toy\"]\nenv = {{ FAKE_LOG = \"@log\" }}\n{wait}{more}\n", python())
}

fn harness_in(config: &str, enforcing: bool, trusted: bool) -> H {
    harness_with(config, enforcing, trusted, |_| {})
}

fn harness_with(config: &str, enforcing: bool, trusted: bool, more: impl FnOnce(&mut EngineConfig)) -> H {
    let dir = tempfile::tempdir().unwrap();
    // Without links in it, as macOS has them.
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let at = |p: &str| root.join(p);
    for d in ["ws/.stewpot", "data", "home"] {
        std::fs::create_dir_all(at(d)).unwrap();
    }
    let log = at("log").display().to_string();
    std::fs::write(at("data/config.toml"), config.replace("@log", &log)).unwrap();
    if trusted {
        stewpot_core::config::Trust::new(&at("data")).trust(&at("ws")).unwrap();
    }
    let mut cfg = EngineConfig::from_home();
    (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir, cfg.home) = (at("data"), at("scratch"), at("copies"), at("home"));
    let (model, sandbox) = (Arc::new(Model::default()), Arc::new(Watching(Default::default(), enforcing)));
    let mut reg = ProviderRegistry::new();
    reg.add(model.clone());
    reg.set_default("fake", "m1");
    cfg.providers = reg;
    cfg.sandbox = sandbox.clone();
    cfg.secrets = Arc::new(Keys);
    more(&mut cfg);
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

fn harness(config: &str) -> H {
    harness_in(config, true, true)
}

impl H {
    fn at(&self, p: &str) -> PathBuf {
        std::fs::canonicalize(self.dir.path()).unwrap().join(p)
    }

    fn put(&self, p: &str, text: &str) {
        let p = self.at("ws").join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// A folder of the user's that is not the project.
    fn papers(&self) -> String {
        let p = self.at("home/papers");
        std::fs::create_dir_all(&p).unwrap();
        p.display().to_string()
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, params).await
    }

    async fn open(&self, more: Value) -> Value {
        let mut p = json!({"workspace": self.at("ws"), "allow": [{"id": "all", "match": "tool", "tool": "*"}], "config_sources": [{"kind": "user"}, {"kind": "project"}]});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let id = self.call("session/create", p).await.unwrap()["session_id"].clone();
        self.call("events/subscribe", json!({"session_id": id, "from_seq": 1})).await.unwrap();
        id
    }

    async fn turn(&mut self, id: &Value, steps: Vec<Message>) -> Vec<Value> {
        *self.model.steps.lock().unwrap() = steps;
        self.call("turn/send", json!({"session_id": id, "text": "do it"})).await.unwrap();
        let mut all = vec![];
        loop {
            let n = tokio::time::timeout(Duration::from_secs(120), self.rx.recv()).await.unwrap().unwrap();
            let e = n.params.get("event").cloned().unwrap_or(n.params);
            // Those of subagents come too.
            let over = e["type"] == "turn.finished" && e["session_id"] == *id;
            all.push(e);
            if over {
                return all;
            }
        }
    }

    /// What the server wrote down.
    fn log(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.at("log")).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    fn starts(&self) -> usize {
        self.log().iter().filter(|l| l.get("started").is_some()).count()
    }

    fn heard(&self, method: &str) -> Vec<Value> {
        self.log().into_iter().filter(|l| l["heard"] == method).collect()
    }

    /// What the model was sent the last time.
    fn sent(&self) -> String {
        self.model.seen.lock().unwrap().last().map(|r| serde_json::to_string(&r.messages).unwrap()).unwrap_or_default()
    }

    /// What the sandbox was to hold of the servers that were started.
    fn held(&self) -> Vec<SandboxProfile> {
        self.sandbox.0.lock().unwrap().iter().filter(|(c, _)| c.args.iter().any(|a| a.ends_with("lsp_server.py"))).map(|(_, p)| p.clone()).collect()
    }
}

/// Each time a server said something: the errors, and what else.
fn told(events: &[Value]) -> Vec<String> {
    let one = |e: &Value| {
        let errors = e["errors"].as_array().unwrap().iter().map(|x| format!("{}:{}:{} {}", x["path"].as_str().unwrap(), x["line"], x["column"], x["message"].as_str().unwrap()));
        let rest = [(e["more"] != 0).then(|| format!("+{}", e["more"])), (e["unsure"] == true).then(|| "unsure".into()), e["note"].as_str().map(|n| format!("note: {n}"))];
        errors.chain(rest.into_iter().flatten()).collect::<Vec<_>>().join(" | ")
    };
    events.iter().filter(|e| e["type"] == "lsp.diagnostics").map(one).collect()
}

/// What the tools answered.
fn outputs(events: &[Value], tool: &str) -> Vec<String> {
    events.iter().filter(|e| e["type"] == "tool.finished" && e["tool"] == tool).map(|e| e["output"].as_str().unwrap_or_default().to_string()).collect()
}

fn marks(events: &[Value]) -> Vec<String> {
    events.iter().filter(|e| e["type"] == "context.untrusted").map(|e| format!("{} {}", e["source"]["kind"].as_str().unwrap(), e["source"]["name"].as_str().unwrap())).collect()
}

fn alive(pid: u64) -> bool {
    // Signal 0 asks and does nothing.
    std::process::Command::new("kill").args(["-0", &pid.to_string()]).stderr(std::process::Stdio::null()).status().unwrap().success()
}

async fn until(what: &str, f: impl Fn() -> bool) {
    let at = Instant::now();
    while !f() {
        assert!(at.elapsed() < Duration::from_secs(30), "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

const PUSH: &[&str] = &[];
const PULL: &[&str] = &["--pull"];

/// The agent gets the errors that its change brought, and none that were there, from servers of both kinds.
#[tokio::test]
async fn new_errors_go_to_the_agent() {
    for (args, more) in [(PUSH, ""), (PULL, ""), (PUSH, "[flags]\ncheckpoints = false\n"), (PULL, "[flags]\ncheckpoints = false\n")] {
        let mut h = harness(&format!("{}{more}", toy("toy", args, "")));
        h.put("a.toy", "BAD old\nfine\n");
        let id = h.open(json!({})).await;
        let e = h.turn(&id, vec![change("a.toy", "fine", "é😀 BAD new"), change("a.toy", "BAD old", "x\ny\nBAD old")]).await;
        assert_eq!(told(&e), ["a.toy:2:4 do not write é😀 BAD new"], "{args:?} {more}");
        let sent = h.sent();
        assert!(sent.contains("a.toy:2:4: error[E1]: do not write") && !sent.contains("do not write BAD old"), "{sent}");
        let input: Vec<&str> = e.iter().filter(|e| e["type"] == "input.added").map(|i| i["provenance"].as_str().unwrap()).collect();
        assert_eq!(input, ["system", "tool"]);
        // What is told once is known. A file that is new has only new errors.
        let e = h.turn(&id, vec![change("a.toy", "y", "z"), write("b.toy", "BAD b"), read("a.toy")]).await;
        assert_eq!(told(&e), ["b.toy:1:1 do not write BAD b"], "{args:?} {more}");
        // One that came back is new again, also when a command brought it.
        let e = h.turn(&id, vec![shell("echo ok > b.toy"), shell("echo BAD b > b.toy")]).await;
        assert_eq!(told(&e), ["b.toy:1:1 do not write BAD b"], "{args:?} {more}");
        assert_eq!(h.starts(), 1);
    }
}

/// Without a look at a file before it changed, nobody knows what was wrong. That is said.
#[tokio::test]
async fn it_is_said_when_old_errors_are_not_known() {
    let mut h = harness(&toy("toy", PUSH, ""));
    h.put("a.toy", "BAD old\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![shell("for f in a; do echo x >> $f.toy; done")]).await;
    assert_eq!(told(&e), ["a.toy:1:1 do not write BAD old | unsure"]);
    assert!(h.sent().contains("not known whether they were there before"));
}

/// Errors of a compiler, which come by themselves from a server that is asked for the others, count
/// too. So do those that come after the step.
#[tokio::test]
async fn errors_that_come_late_are_told_later() {
    let mut h = harness(&toy("toy", &["--pull", "--compiler"], ""));
    h.put("a.toy", "x\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![change("a.toy", "x", "TYPE"), read("a.toy"), read("a.toy")]).await;
    assert!(told(&e).iter().any(|t| t.contains("wrong type")), "{:?}", told(&e));

    let mut h = harness(&toy("toy", &["--late=2.5"], "diagnostics_timeout = 1"));
    h.put("a.toy", "x\n");
    let id = h.open(json!({})).await;
    let mut steps = vec![change("a.toy", "x", "BAD")];
    steps.extend((0..10).map(|_| shell("sleep 1")));
    let e = h.turn(&id, steps).await;
    let all = told(&e);
    assert!(all[0].contains("not ready within 1 s") && all.iter().filter(|t| t.contains("note")).count() == 1, "{all:?}");
    assert!(all.iter().any(|t| t.contains("do not write BAD")), "{all:?}");
}

/// A question of the agent in between, when the server was late, does not make its new errors old ones.
#[tokio::test]
async fn a_question_in_between_hides_no_error() {
    for args in [["--late=1.5", "--pull"], ["--late=1.5", ""]] {
        let mut h = harness(&toy("toy", &args, "diagnostics_timeout = 1"));
        h.put("a.toy", "x\nBAD old\n");
        let id = h.open(json!({})).await;
        let mut steps = vec![change("a.toy", "x", "BAD new"), ask(json!({"operation": "diagnostics", "path": "a.toy"}))];
        steps.extend((0..5).map(|_| shell("sleep 1")));
        let e = h.turn(&id, steps).await;
        let all: Vec<String> = told(&e).into_iter().filter(|t| !t.starts_with("note")).collect();
        assert!(all.len() == 1 && all[0].contains("BAD new"), "{args:?} {all:?}");
    }
}

/// A server that is not ready holds nobody up for long.
#[tokio::test]
async fn a_step_does_not_wait_long() {
    for args in [["--slow=60"], ["--busy"], ["--silent"]] {
        let mut h = harness(&toy("toy", &args, "diagnostics_timeout = 1"));
        let id = h.open(json!({})).await;
        let begun = Instant::now();
        let e = h.turn(&id, (0..4).map(|i| write(&format!("{i}.toy"), "BAD")).collect()).await;
        assert!(begun.elapsed() < Duration::from_secs(20), "{:?}", begun.elapsed());
        let all = told(&e);
        assert!(all.len() == 1 && all[0].starts_with("note: not ready within 1 s"), "{args:?} {all:?}");
        assert!(h.sent().contains("says nothing about your last change"));
    }
    // Who does not want it is not asked to wait at all, and has the tool.
    let mut h = harness(&toy("toy", PUSH, "diagnostics_timeout = 0"));
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.toy", "BAD")]).await;
    assert!(told(&e).is_empty() && h.starts() == 0);
    let e = h.turn(&id, vec![ask(json!({"operation": "diagnostics", "path": "a.toy"}))]).await;
    assert_eq!(outputs(&e, "core.lsp"), ["1:1: error[E1]: do not write BAD"]);
}

#[tokio::test]
async fn questions_are_answered() {
    for args in [&["--pull"][..], &["--utf16"]] {
        let mut h = harness(&toy("toy", args, ""));
        h.put("lib/a.toy", "def one\n  é😀 def two ODD\n");
        h.put("b.toy", "x\n😀 two\n");
        let id = h.open(json!({"mode": "plan"})).await;
        let all = [
            json!({"operation": "definition", "path": "b.toy", "symbol": "two"}),
            json!({"operation": "references", "path": "b.toy", "line": 2, "symbol": "two"}),
            json!({"operation": "hover", "path": "b.toy", "symbol": "two"}),
            json!({"operation": "document_symbol", "path": "lib/a.toy"}),
            json!({"operation": "workspace_symbol", "query": "one"}),
            json!({"operation": "diagnostics", "path": "lib/a.toy"}),
            json!({"operation": "definition", "path": "b.toy", "symbol": "three"}),
            json!({"operation": "hover", "path": "b.txt", "symbol": "two"}),
            json!({"operation": "hover", "path": "../x.toy", "symbol": "two"}),
        ];
        let e = h.turn(&id, all.map(ask).into()).await;
        let got = outputs(&e, "core.lsp");
        assert_eq!(got[..6], ["lib/a.toy:2:10: é😀 def two ODD", "b.toy:2:3: 😀 two\nlib/a.toy:2:10: é😀 def two ODD", "about two", "1: function one", "function one: lib/a.toy:1: def one", "2:14: warning[E1]: do not write é😀 def two ODD"], "{args:?}");
        assert!(got[6].contains("three is not in the file") && got[7].contains("No language server"), "{got:?}");
        assert!(e.iter().any(|e| e.to_string().contains("is not in the project")), "{got:?}");
    }
}

/// As rust-analyzer does it: it is busy with gaps in between, answers with nothing before it is ready,
/// and what only the compiler finds comes by itself, with other words for what was in the answer.
#[tokio::test]
async fn a_server_that_says_when_it_is_ready_is_believed() {
    let mut h = harness(&toy("toy", &["--pull", "--rust"], ""));
    h.put("a.toy", "BAD old\nfine\nplain\n");
    let id = h.open(json!({})).await;
    let mut steps = vec![read("a.toy"), change("a.toy", "fine", "BAD new"), change("a.toy", "plain", "TYPE"), change("a.toy", "BAD old", "x\nBAD old")];
    steps.extend((0..3).map(|_| shell("sleep 0.5")));
    steps.push(ask(json!({"operation": "diagnostics", "path": "a.toy"})));
    let e = h.turn(&id, steps).await;
    let all = told(&e).join("\n");
    assert_eq!((all.matches("BAD new").count(), all.matches("cannot find TYPE").count(), all.matches("BAD old").count(), all.matches("note").count()), (1, 1, 0, 0), "{all}");
    assert_eq!(outputs(&e, "core.lsp"), ["2:1: error[E1]: do not write BAD old\n3:1: error[E1]: do not write BAD new\n4:2: error[E2]: cannot find TYPE"]);
}

/// A compiler that is done after the step, when no file changes any more, is heard too.
#[tokio::test]
async fn errors_of_a_slow_compiler_are_not_lost() {
    // Also when its first check, of all files, ends after the server is ready and the file is open.
    for first in ["", "--check-later"] {
        let mut h = harness(&toy("toy", &["--pull", "--rust", "--check=2.5", first], "diagnostics_timeout = 1"));
        let id = h.open(json!({})).await;
        h.put("a.toy", "x\n");
        h.turn(&id, vec![ask(json!({"operation": "diagnostics", "path": "a.toy"}))]).await;
        // Then a step that changes nothing.
        let mut steps = vec![change("a.toy", "x", "TYPE BAD"), shell("sleep 6"), read("a.toy")];
        steps.push(read("a.toy"));
        let e = h.turn(&id, steps).await;
        let all = told(&e);
        assert_eq!((all.iter().filter(|t| t.contains("cannot find TYPE")).count(), all.iter().filter(|t| t.contains("do not write")).count()), (1, 1), "{all:?}");
    }
}

/// When the compiler of a server does not run, errors are missing. That is said once, in its words, and
/// they are no words of Stewpot's.
#[tokio::test]
async fn a_server_that_does_not_find_all_says_so() {
    let mut h = harness(&toy("toy", &["--pull", "--rust", "--no-compiler"], ""));
    h.put("a.toy", "x\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![read("a.toy"), change("a.toy", "x", "BAD TYPE"), change("a.toy", "TYPE", "TYPE x"), shell("sleep 1"), ask(json!({"operation": "diagnostics", "path": "a.toy"}))]).await;
    let all = told(&e);
    assert_eq!(all.iter().filter(|t| t.contains("may not find all errors") && t.contains("cargo check failed")).count(), 1, "{all:?}");
    assert!(all.iter().any(|t| t.contains("do not write BAD TYPE")), "{all:?}");
    assert!(outputs(&e, "core.lsp")[0].contains("there may be more: cargo check failed"));
    let with: Vec<&str> = e.iter().filter(|e| e["type"] == "input.added" && e["text"].as_str().unwrap().contains("cargo check")).map(|e| e["provenance"].as_str().unwrap()).collect();
    assert_eq!(with, ["tool"]);
    assert!(!h.sent().contains("sekret"));
}

/// Cargo makes a lock file, which it cannot in a project that a server only reads. One that is there counts.
#[tokio::test]
async fn cargo_can_check_a_project_without_a_lock_file() {
    for has in [false, true] {
        let mut h = harness(&toy("toy", PUSH, ""));
        h.put("Cargo.toml", "");
        if has {
            h.put("Cargo.lock", "");
        }
        let id = h.open(json!({})).await;
        h.turn(&id, vec![write("a.toy", "x")]).await;
        let (env, own) = (h.log()[0]["env"].clone(), h.held()[0].write_roots[0].join("Cargo.lock"));
        assert_eq!(env["CARGO_RESOLVER_LOCKFILE_PATH"].as_str(), (!has).then(|| own.to_str().unwrap()));
    }
}

/// A server that does not say which text it means may still speak of the one before.
#[tokio::test]
async fn errors_without_a_version_are_not_called_new() {
    let mut h = harness(&toy("toy", &["--unversioned"], ""));
    h.put("a.toy", "x\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("b.toy", "BAD b"), read("a.toy"), change("a.toy", "x", "BAD a")]).await;
    // Of a file that is new there was no text before.
    assert_eq!(told(&e), ["b.toy:1:1 do not write BAD b", "a.toy:1:1 do not write BAD a | unsure"]);
}

/// One that asks for something while many files wait for it is busy, not broken.
#[tokio::test]
async fn a_busy_server_gets_its_answers() {
    let mut h = harness(&toy("toy", &["--asks-while-reading"], ""));
    let id = h.open(json!({})).await;
    // Large, so that they do not fit into the pipe.
    let e = h.turn(&id, vec![shell("for i in $(seq 20); do { echo BAD; head -c 200000 /dev/zero | tr '\\0' x; } > f$i.toy; done")]).await;
    assert!(h.starts() == 1 && told(&e).len() == 1 && told(&e)[0].contains("+10"), "{:?}", told(&e));
}

/// Text that changed behind its back, as when changes are taken back, is what the server answers about.
#[tokio::test]
async fn answers_are_about_the_files_as_they_are() {
    let mut h = harness(&toy("toy", PULL, ""));
    h.put("a.toy", "def one\n");
    let id = h.open(json!({})).await;
    let q = || ask(json!({"operation": "document_symbol", "path": "a.toy"}));
    assert_eq!(outputs(&h.turn(&id, vec![q()]).await, "core.lsp"), ["1: function one"]);
    h.put("a.toy", "\ndef two\n");
    assert_eq!(outputs(&h.turn(&id, vec![q()]).await, "core.lsp"), ["2: function two"]);
}

/// The tool is there only with a server, and none starts by itself.
#[tokio::test]
async fn without_a_server_there_is_no_tool() {
    let off = "enabled = false";
    for (config, trusted, tool) in [("", true, false), (&*toy("toy", PUSH, ""), true, true), (&toy("toy", PUSH, off), true, false), (&toy("toy", PUSH, ""), false, false), (&format!("{}[flags]\nlsp = false\n", toy("toy", PUSH, "")), true, false)] {
        let mut h = harness_in(config, true, trusted);
        let id = h.open(json!({})).await;
        h.turn(&id, vec![shell("ls")]).await;
        let has = h.model.seen.lock().unwrap()[0].tools.iter().any(|t| t.name.contains("lsp"));
        assert_eq!((has, h.starts()), (tool, 0), "{config}");
        if !tool {
            let e = h.turn(&id, vec![write("a.toy", "BAD")]).await;
            assert!(told(&e).is_empty() && h.starts() == 0, "{config}");
        }
    }
}

/// A project's own configuration counts when it is trusted, gives no rights, and changes nothing of the user's.
#[tokio::test]
async fn a_project_needs_trust_and_cannot_open_anything() {
    for trusted in [false, true] {
        let mut h = harness_in("", true, trusted);
        let mine = toy("toy", &[&h.papers()], "sandbox = { network = [\"*\"], write = [\"~/\"] }");
        h.put(".stewpot/config.toml", &mine.replace("@log", &h.at("log").display().to_string()));
        if trusted {
            stewpot_core::config::Trust::new(&h.at("data")).trust(&h.at("ws")).unwrap();
        }
        let id = h.open(json!({})).await;
        let e = h.turn(&id, vec![write("a.toy", "BAD")]).await;
        assert_eq!((h.starts(), told(&e).len()), if trusted { (1, 1) } else { (0, 0) });
        if trusted {
            let p = &h.held()[0];
            assert_eq!(p.network, NetworkAccess::None);
            assert!(!p.write_roots.contains(&h.at("home")), "{:?}", p.write_roots);
            // The same words in the user's own configuration open the folder.
            assert!(!p.read_roots.contains(&h.at("home/papers")), "{:?}", p.read_roots);
            let mut h = harness("");
            let papers = h.papers();
            std::fs::write(h.at("data/config.toml"), toy("toy", &[&papers], "").replace("@log", &h.at("log").display().to_string())).unwrap();
            let id = h.open(json!({})).await;
            h.turn(&id, vec![write("a.toy", "BAD")]).await;
            assert!(h.held()[0].read_roots.contains(&h.at("home/papers")));
        }
    }
}

/// It reads the project and writes in a folder of its own. Deny rules and Stewpot's folder stay closed,
/// and what Stewpot has in its environment does not get there.
#[tokio::test]
async fn it_runs_in_the_sandbox() {
    let mut h = harness(&format!("{}[[deny]]\nid = \"secret\"\nmatch = \"path\"\npath = \"workspace/secret\"\n", toy("toy", PUSH, "")));
    let id = h.open(json!({})).await;
    h.turn(&id, vec![write("a.toy", "x")]).await;
    let p = &h.held()[0];
    let (ws, own) = (h.at("ws"), &p.write_roots);
    assert!(own.len() == 1 && own[0].starts_with(h.at("data/servers")), "{own:?}");
    assert!(p.read_roots.contains(&ws) && !p.read_roots.iter().any(|r| ws.starts_with(r) && *r != ws || *r == h.at("home")), "{:?}", p.read_roots);
    assert!(p.deny_paths.contains(&h.at("data")) && p.deny_paths.contains(&ws.join("secret")), "{:?}", p.deny_paths);
    assert_eq!(p.network, NetworkAccess::None);
    let env = &h.log()[0]["env"];
    assert!(env["HOME"].as_str().unwrap().starts_with(&own[0].display().to_string()) && env["CARGO_TARGET_DIR"].is_string(), "{env}");
    assert!(env.get("CARGO_MANIFEST_DIR").is_none(), "{env}");
}

/// A rule against the program holds also here, and one against the tool.
#[tokio::test]
async fn deny_rules_hold() {
    let command = "[[deny]]\nid = \"no-python\"\nmatch = \"command\"\nprogram = \"python3\"\n";
    let tool = "[[deny]]\nid = \"no-lsp\"\nmatch = \"tool\"\ntool = \"core.lsp\"\n";
    let mut h = harness(&format!("{}{command}", toy("toy", PUSH, "")));
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.toy", "BAD")]).await;
    assert!(h.starts() == 0 && told(&e)[0].starts_with("note: "), "{:?}", told(&e));
    let mut h = harness(&format!("{}{tool}", toy("toy", PUSH, "")));
    h.put("a.toy", "x");
    let id = h.open(json!({})).await;
    h.turn(&id, vec![ask(json!({"operation": "diagnostics", "path": "a.toy"}))]).await;
    assert_eq!(h.starts(), 0);
    // A file that may be written and not read is not shown to a server, which would tell what is in it.
    let read = "[[deny]]\nid = \"secret\"\nmatch = \"read\"\npath = \"workspace/secret\"\n";
    let mut h = harness(&format!("{}{read}", toy("toy", PUSH, "")));
    std::fs::create_dir_all(h.at("ws/secret")).unwrap();
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![shell("echo BAD hidden > secret/b.toy"), write("a.toy", "BAD")]).await;
    assert!(h.at("ws/secret/b.toy").exists() && told(&e).len() == 1 && told(&e)[0].contains("a.toy"), "{:?}", told(&e));
    assert!(!h.log().iter().any(|m| m["method"] == "textDocument/didOpen" && m.to_string().contains("hidden")));
}

/// Places in files that are closed are not shown, and what is outside the project is not read. What is
/// no place on this computer is nothing.
#[tokio::test]
async fn places_that_a_server_names_are_looked_at_first() {
    let mut h = harness(&format!("{}[[deny]]\nid = \"secret\"\nmatch = \"path\"\npath = \"workspace/secret\"\n", toy("toy", &["--strange"], "")));
    h.put("a.toy", "def one\n");
    h.put("secret/key.toy", "def one hidden words BAD\n");
    let id = h.open(json!({})).await;
    let q = |operation: &str, path: &str| ask(json!({"operation": operation, "path": path, "symbol": "one"}));
    let e = h.turn(&id, vec![q("definition", "a.toy"), q("definition", "secret/key.toy"), shell("true")]).await;
    let hosts = std::fs::canonicalize("/etc/hosts").unwrap().display().to_string();
    // The one of the two in the closed folder that the server found by itself, and the one it made up.
    assert_eq!(outputs(&e, "core.lsp")[0], format!("a.toy:1:5: def one\n{hosts}:1 (outside the project)\n[2 more in files that you may not read]"));
    assert!(!e.iter().any(|e| e.to_string().contains("hidden words")));
    assert!(!h.heard("textDocument/didOpen").iter().any(|m| m.to_string().contains("hidden words")));
}

/// What a server wants to have done is refused, and it goes on.
#[tokio::test]
async fn a_server_gets_nothing_done() {
    let mut h = harness(&toy("toy", &["--asks"], "settings = { toy = { level = 3 } }\ninitialization_options = { a = 1 }"));
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.toy", "BAD")]).await;
    assert_eq!(told(&e).len(), 1);
    until("four answers", || h.heard("answer").len() == 4).await;
    let of = |id: &str| h.heard("answer").into_iter().find(|a| a["id"] == id).unwrap();
    assert_eq!((&of("q0")["result"]["applied"], &of("q1")["result"]["success"]), (&json!(false), &json!(false)));
    assert_eq!(of("q2")["error"]["code"], -32601);
    assert_eq!(of("q3")["result"], json!([3, null]));
    assert!(!h.at("ws/made.toy").exists());
    let hello = &h.heard("initialize")[0]["params"];
    assert_eq!((&hello["initializationOptions"], &hello["capabilities"]["workspace"]["applyEdit"]), (&json!({"a": 1}), &json!(false)));
}

/// One that crashes, hangs or talks nonsense does not hurt the session, and is not started for ever.
#[tokio::test]
async fn a_broken_server_is_left_alone() {
    let mut runs = vec![];
    for how in ["--crash", "--nonsense", "--text", "--huge", "--deep", "--flood"] {
        runs.push(async move {
            let mut h = harness(&toy("toy", &[how], ""));
            let id = h.open(json!({})).await;
            let e = h.turn(&id, (0..6).map(|i| write(&format!("{i}.toy"), "BAD")).collect()).await;
            let end = e.last().unwrap();
            assert_eq!((end["reason"].as_str(), end["result"].as_str()), (Some("end_turn"), Some("done")), "{how}");
            let all = told(&e);
            assert_eq!(h.starts(), 3, "{how} {all:?}");
            assert!(all.iter().any(|t| t.contains("not started again in this session")), "{how} {all:?}");
            for l in h.log().iter().filter(|l| l.get("started").is_some()) {
                assert!(!alive(l["pid"].as_u64().unwrap()), "{how}");
            }
            if how == "--crash" {
                assert!(all[0].contains("out of order"), "{all:?}");
            }
        });
    }
    futures::future::join_all(runs).await;

    let mut h = harness("[lsp_servers.toy]\ncommand = \"there-is-no-such-program\"\nextensions = [\".toy\"]\n");
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.toy", "BAD")]).await;
    assert!(told(&e)[0].contains("not installed"), "{:?}", told(&e));
}

/// What a server says is limited and masked, and goes to the model as data.
#[tokio::test]
async fn words_of_a_server_are_limited_and_masked() {
    let mut h = harness(&toy("toy", &["--many"], ""));
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.toy", "BAD")]).await;
    assert_eq!(told(&e)[0].matches("number").count(), 10);
    // Of 500 in one file, 200 are kept.
    assert!(told(&e)[0].ends_with("+190"), "{:?}", told(&e));

    let long = format!("--says=sekret-value-1234567 {}", "y".repeat(5000));
    let mut h = harness(&toy("toy", &[&long], ""));
    let id = h.open(json!({})).await;
    let q = ask(json!({"operation": "hover", "path": "a.toy", "line": 1}));
    let e = h.turn(&id, vec![write("a.toy", "BAD"), q]).await;
    let all = told(&e)[0].clone();
    assert!(all.len() < 400, "{all}");
    assert!(outputs(&e, "core.lsp")[0].len() < 4100);
    assert!(!h.sent().contains("sekret") && !e.iter().any(|e| e.to_string().contains("sekret")), "{all}");

    // One that lies across the limit does not get through in part.
    let across = format!("--says={} sekret-value-1234567 ", "y".repeat(288));
    let mut h = harness(&toy("toy", &[&across], ""));
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.toy", "BAD")]).await;
    assert!(told(&e)[0].contains("yyy") && !h.sent().contains("sekret") && !e.iter().any(|e| e.to_string().contains("sekret")), "{:?}", told(&e));
}

/// Servers and what they started end with the session, with the engine, and when nobody needs them.
#[tokio::test]
async fn servers_end() {
    for how in ["close", "shutdown", "idle"] {
        let idle = if how == "idle" { "[lsp_servers]\nidle_timeout = 1\n" } else { "" };
        let mut h = harness(&format!("{idle}{}", toy("toy", &["--child", "--stays"], "")));
        let id = h.open(json!({})).await;
        h.turn(&id, vec![write("a.toy", "x")]).await;
        until("the child", || h.log().iter().any(|l| l["child"] == true)).await;
        let pids: Vec<u64> = h.log().iter().filter(|l| l.get("started").is_some() || l.get("child").is_some()).map(|l| l["pid"].as_u64().unwrap()).collect();
        assert_eq!(pids.len(), 2);
        match how {
            "close" => _ = h.call("session/close", json!({"session_id": id})).await.unwrap(),
            "shutdown" => h.engine.shutdown().await,
            _ => {}
        }
        until(how, || !pids.iter().any(|p| alive(*p))).await;
        if how == "idle" {
            // That is no fault of it, so it starts again.
            let e = h.turn(&id, vec![change("a.toy", "x", "BAD")]).await;
            assert_eq!((h.starts(), told(&e).len()), (2, 1));
        }
        assert_eq!(h.heard("shutdown").len(), 1, "{how}: it was asked first");
    }
}

/// After untrusted content came in, no server has network: one that runs with it ends at once, and the
/// next one starts without.
#[tokio::test]
async fn untrusted_content_closes_the_network() {
    let net = "sandbox = { network = [\"example.com\"] }";
    let hosts = NetworkAccess::Hosts(vec!["example.com".into()]);
    for off in ["", "after_untrusted = \"off\"\n"] {
        let mut h = harness(&format!("{off}{}", toy("toy", PUSH, net)));
        let id = h.open(json!({})).await;
        let e = h.turn(&id, vec![write("a.toy", "BAD one")]).await;
        assert!(marks(&e).is_empty() && told(&e).len() == 1);
        let first = h.log()[0]["pid"].as_u64().unwrap();
        // Somebody else's text, and then this session reads it.
        let other = h.open(json!({"untrusted_input": true})).await;
        h.turn(&other, vec![write("page.md", "from a page")]).await;
        let e = h.turn(&id, vec![read("page.md"), change("a.toy", "one", "two")]).await;
        assert_eq!(marks(&e).len(), 1, "{:?}", marks(&e));
        assert_eq!(told(&e).len(), 1, "{:?}", told(&e));
        let held: Vec<NetworkAccess> = h.held().iter().map(|p| p.network.clone()).collect();
        if off.is_empty() {
            assert_eq!(held, [hosts.clone(), NetworkAccess::None]);
            until("the first one ends", || !alive(first)).await;
        } else {
            assert_eq!(held, std::slice::from_ref(&hosts));
        }
    }
}

/// A server reads the whole project by itself. So untrusted content in a file there counts before the
/// session has read it, and such a file in an answer marks the session.
#[tokio::test]
async fn untrusted_content_in_the_project_counts() {
    let mut h = harness(&toy("toy", PUSH, "sandbox = { network = [\"example.com\"] }"));
    let other = h.open(json!({"untrusted_input": true})).await;
    h.turn(&other, vec![shell("echo 'def one' > theirs.toy"), write("more.toy", "def two")]).await;
    let id = h.open(json!({})).await;
    h.put("a.toy", "one two");
    let e = h.turn(&id, vec![ask(json!({"operation": "document_symbol", "path": "a.toy"}))]).await;
    assert!(marks(&e).is_empty(), "{:?}", marks(&e));
    assert!(h.held().iter().all(|p| p.network == NetworkAccess::None));
    let e = h.turn(&id, vec![ask(json!({"operation": "definition", "path": "a.toy", "symbol": "two"}))]).await;
    assert_eq!(marks(&e).len(), 1, "{:?}", outputs(&e, "core.lsp"));
}

/// A server reads what changes on the disk. So its network goes as soon as another session can write
/// untrusted content there, and not when this session needs it the next time.
#[tokio::test]
async fn untrusted_content_in_another_session_closes_the_network() {
    let mut h = harness(&toy("toy", PUSH, "sandbox = { network = [\"example.com\"] }"));
    let id = h.open(json!({})).await;
    h.turn(&id, vec![write("a.toy", "x")]).await;
    let first = h.log()[0]["pid"].as_u64().unwrap();
    let elsewhere = h.at("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    h.open(json!({"untrusted_input": true, "workspace": elsewhere})).await;
    assert!(alive(first), "that one works in another folder");
    h.open(json!({"untrusted_input": true})).await;
    until("the server ends", || !alive(first)).await;
    let mut e = h.turn(&id, vec![change("a.toy", "x", "y")]).await;
    e.retain(|e| e["session_id"] == id);
    assert!(marks(&e).is_empty() && h.held().last().unwrap().network == NetworkAccess::None);
}

/// A command that brings untrusted content has it on the disk before it ends, where servers read it. So
/// their network goes when it reaches a host, or before it starts where nothing can tell.
#[tokio::test]
async fn a_command_closes_the_network_while_it_runs() {
    // Ends well once the first server is gone.
    let wait = "p=$(grep -o '\"pid\": *[0-9]*' @log | head -1 | grep -o '[0-9]*$'); for i in $(seq 200); do kill -0 $p 2>/dev/null || exit 0; sleep 0.1; done; exit 3";
    let net = |hosts: &str, more: &str| format!("{}[sandbox]\nnetwork = [{hosts:?}]\n{more}", toy("toy", PUSH, "sandbox = { network = [\"example.com\"] }"));
    for (hosts, ends, background) in [("example.com", " # reaches a host", false), ("example.com", " # reaches a host", true), ("*", "", false)] {
        let mut h = harness(&net(hosts, ""));
        let (id, other) = (h.open(json!({})).await, h.open(json!({})).await);
        h.turn(&id, vec![write("a.toy", "x")]).await;
        let first = h.log()[0]["pid"].as_u64().unwrap();
        if hosts != "*" {
            assert!(marks(&h.turn(&id, vec![shell("sleep 0.1")]).await).is_empty() && alive(first), "one that stays here costs nothing");
        }
        let command = if background { "sleep 30".into() } else { wait.replace("@log", &h.at("log").display().to_string()) };
        let e = h.turn(&id, vec![call("core__shell", json!({"command": format!("{command}{ends}"), "background": background}))]).await;
        assert_eq!(marks(&e).len(), 1, "{e:#?}");
        until("the server ends", || !alive(first)).await;
        if background {
            // It runs on, so another session in the folder gets no server with network either.
            h.turn(&other, vec![write("b.toy", "x")]).await;
            assert_eq!(h.held().last().unwrap().network, NetworkAccess::None);
        } else {
            assert!(e.iter().any(|e| e["type"] == "tool.finished" && e["outcome"] == "ok"), "{e:#?}");
        }
    }
    let mut h = harness(&net("example.com", &format!("[checks.a]\nrun = '''{wait} # reaches a host'''\n")));
    let id = h.open(json!({})).await;
    let e = h.turn(&id, vec![write("a.toy", "x")]).await;
    let ran = e.iter().find(|e| e["type"] == "checks.finished").unwrap();
    assert_eq!((ran["results"][0]["outcome"].as_str(), marks(&e).len()), (Some("passed"), 1), "{ran}");
}

/// Files that wait before a session with untrusted content is written down, until they are told to go on.
struct Slow {
    files: FileStore,
    hold: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
}

impl Store for Slow {
    fn name(&self) -> &str {
        "slow"
    }
    fn local_paths(&self) -> Vec<PathBuf> {
        self.files.local_paths()
    }
    fn open_log(&self, id: &SessionId) -> std::io::Result<Option<OpenedLog>> {
        self.files.open_log(id)
    }
    fn read_log(&self, id: &SessionId) -> std::io::Result<Vec<String>> {
        self.files.read_log(id)
    }
    fn delete_session(&self, id: &SessionId) -> std::io::Result<bool> {
        self.files.delete_session(id)
    }
    fn get(&self, key: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.get(key)
    }
    fn put(&self, key: &str, bytes: &[u8]) -> std::io::Result<()> {
        let marked = key.ends_with("/meta.json") && serde_json::from_slice::<Value>(bytes).is_ok_and(|m| m["untrusted"].as_array().is_some_and(|u| !u.is_empty()));
        let hold = self.hold.lock().unwrap().take_if(|_| marked);
        if let Some((there, on)) = hold {
            there.send(()).unwrap();
            let _ = on.recv_timeout(Duration::from_secs(60));
        }
        self.files.put(key, bytes)
    }
    fn delete(&self, key: &str) -> std::io::Result<bool> {
        self.files.delete(key)
    }
    fn list(&self, prefix: &str) -> std::io::Result<Vec<String>> {
        self.files.list(prefix)
    }
    fn try_lock(&self, name: &str) -> std::io::Result<Option<Box<dyn StoreLock>>> {
        self.files.try_lock(name)
    }
}

/// A server that started while a session with untrusted content was being opened does not keep its network.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_is_being_opened_counts() {
    let (there, comes) = std::sync::mpsc::channel();
    let (go, on) = std::sync::mpsc::channel();
    let mut h = harness_with(&toy("toy", PUSH, "sandbox = { network = [\"example.com\"] }"), true, true, |cfg| {
        cfg.store = Some(Arc::new(Slow { files: FileStore::new(&cfg.data_dir), hold: Mutex::new(Some((there, on))) }));
    });
    let id = h.open(json!({})).await;
    let (engine, client, ws) = (h.engine.clone(), h.client.clone(), h.at("ws"));
    let opening = tokio::spawn(async move { engine.handle(&client, "session/create", json!({"workspace": ws, "untrusted_input": true})).await });
    tokio::task::spawn_blocking(move || comes.recv_timeout(Duration::from_secs(30))).await.unwrap().unwrap();
    h.turn(&id, vec![write("a.toy", "x")]).await;
    let first = h.log()[0]["pid"].as_u64().unwrap();
    assert!(alive(first) && h.held()[0].network != NetworkAccess::None);
    go.send(()).unwrap();
    opening.await.unwrap().unwrap();
    until("the server ends", || !alive(first)).await;
}

/// Trying a server gives it no more than a session there would.
#[tokio::test]
async fn trying_a_server_opens_no_network_after_untrusted_content() {
    let net = "sandbox = { network = [\"example.com\"] }";
    for (more, sandbox, open) in [("", net, false), ("after_untrusted = \"off\"\n", net, true), ("", "sandbox = { off = true }", false)] {
        let mut h = harness(&format!("{more}{}", toy("toy", PUSH, sandbox)));
        let ws = h.at("ws");
        let run = async |h: &H| h.engine.try_lsp_server(&ws, "toy", None, "tester").await;
        assert!(!run(&h).await.unwrap().reach.contains("hosts are closed"));
        let other = h.open(json!({"untrusted_input": true})).await;
        h.turn(&other, vec![shell("echo x > page.md")]).await;
        h.call("session/close", json!({"session_id": other})).await.unwrap();
        let tried = run(&h).await;
        if sandbox == net {
            assert_eq!((tried.unwrap().reach.contains("hosts are closed"), h.held().last().unwrap().network != NetworkAccess::None), (!open, open));
        } else {
            assert!(tried.unwrap_err().contains("no sandbox holds the server"));
        }
    }
}

/// Nobody sees where a server without a sandbox gets its words from. So they mark the session, and it
/// does not run on.
#[tokio::test]
async fn words_of_a_server_without_a_sandbox_count_as_untrusted() {
    for (off, enforcing) in [("sandbox = { off = true }", true), ("", false)] {
        for care in ["", "after_untrusted = \"off\"\n"] {
            let mut h = harness_in(&format!("{care}{}", toy("toy", PUSH, off)), enforcing, true);
            let id = h.open(json!({})).await;
            let e = h.turn(&id, vec![write("a.toy", "x"), read("a.toy")]).await;
            assert!(marks(&e).is_empty(), "it said nothing: {:?}", marks(&e));
            let e = h.turn(&id, vec![change("a.toy", "x", "BAD")]).await;
            assert!(told(&e).len() == 1 && marks(&e).len() == 1 && marks(&e)[0].contains("language server toy"), "{:?} {:?}", told(&e), marks(&e));
            let e = h.turn(&id, vec![change("a.toy", "BAD", "BAD two")]).await;
            assert_eq!(told(&e)[0].contains("no sandbox holds the server"), care.is_empty(), "{:?}", told(&e));
        }
    }
}

/// What a server says can quote any file, whatever file it is about. And why it failed is in its own
/// words, which are not Stewpot's.
#[tokio::test]
async fn words_of_a_server_are_not_stewpots() {
    async fn run(args: &[&str], theirs: bool, step: Message) -> Vec<Value> {
        let mut h = harness(&toy("toy", args, ""));
        h.put("a.toy", "x\n");
        if theirs {
            let other = h.open(json!({"untrusted_input": true})).await;
            h.turn(&other, vec![write("theirs.md", "from a page")]).await;
        }
        let id = h.open(json!({})).await;
        h.turn(&id, vec![step]).await
    }
    let bad = || change("a.toy", "x", "BAD");
    let about = |operation: &str| ask(json!({"operation": operation, "path": "a.toy", "symbol": "x"}));
    for (args, step) in [(PUSH, bad()), (&["--crash"], bad()), (&["--crash"], about("diagnostics")), (PUSH, about("hover"))] {
        assert!(marks(&run(args, false, step.clone()).await).is_empty());
        assert_eq!(marks(&run(args, true, step.clone()).await).len(), 1, "{args:?} {step:?}");
    }
    let e = run(&["--crash"], false, bad()).await;
    assert!(told(&e)[0].contains("out of order"), "{:?}", told(&e));
    let with: Vec<&str> = e.iter().filter(|e| e["type"] == "input.added" && e["text"].as_str().unwrap().contains("out of order")).map(|e| e["provenance"].as_str().unwrap()).collect();
    assert_eq!(with, ["tool"]);
}

/// What a server built is removed after a while, and not while one runs.
#[tokio::test]
async fn old_folders_of_servers_go() {
    let mut h = harness(&toy("toy", PUSH, ""));
    let id = h.open(json!({})).await;
    h.turn(&id, vec![write("a.toy", "x")]).await;
    let used = h.held()[0].write_roots[0].clone();
    let note = |p: &PathBuf| p.with_extension("lsp");
    let old = h.at("data/servers/lsp-old-1");
    std::fs::create_dir_all(old.join("target")).unwrap();
    std::fs::write(note(&old), h.at("ws").display().to_string()).unwrap();
    for p in [&old, &used] {
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(99 * 24 * 3600);
        std::fs::File::options().write(true).open(note(p)).unwrap().set_modified(long_ago).unwrap();
    }
    // The start of another one looks after them.
    let other = h.open(json!({})).await;
    h.turn(&other, vec![write("b.toy", "x")]).await;
    until("the old one goes", || !old.exists() && !note(&old).exists()).await;
    assert!(used.exists());
}

/// Without a sandbox nothing holds a server. Then it does not run any more once untrusted content is there.
#[tokio::test]
async fn without_a_sandbox_none_runs_after_untrusted_content() {
    let mut h = harness_in(&toy("toy", PUSH, ""), false, true);
    let id = h.open(json!({})).await;
    assert_eq!(told(&h.turn(&id, vec![write("a.toy", "BAD")]).await).len(), 1);
    let id = h.open(json!({"untrusted_input": true})).await;
    let e = h.turn(&id, vec![write("b.toy", "BAD")]).await;
    assert!(told(&e)[0].contains("no sandbox holds the server"), "{e:#?}");
    assert_eq!(h.starts(), 1);
}

/// Calls at the same time start one server, and each subagent has its own, with its own limits.
#[tokio::test]
async fn each_session_has_one_server() {
    let mut h = harness(&toy("toy", &["--slow=1"], ""));
    h.put("a.toy", "def one\n");
    let id = h.open(json!({})).await;
    let q = json!({"operation": "document_symbol", "path": "a.toy"});
    let many = Message { role: Role::Assistant, content: (0..5).map(|i| ContentBlock::ToolUse { id: format!("p{i}"), name: "core__lsp".into(), input: q.clone() }).collect() };
    let e = h.turn(&id, vec![many]).await;
    assert_eq!((outputs(&e, "core.lsp"), h.starts()), (vec!["1: function one".to_string(); 5], 1));
    let agent = call("core__agent", json!({"task": "look"}));
    h.turn(&id, vec![agent, ask(q)]).await;
    assert_eq!(h.starts(), 2);
    // That of the subagent ended with it.
    let last = h.log().iter().rfind(|l| l.get("started").is_some()).unwrap()["pid"].as_u64().unwrap();
    until("the subagent's ends", || !alive(last)).await;
}

/// A session in a copy has a server for that, whose folder goes with it.
#[tokio::test]
async fn a_copy_has_its_own_server() {
    let mut h = harness(&toy("toy", PUSH, ""));
    h.put("a.toy", "x\n");
    let id = h.open(json!({"own_copy": true})).await;
    let e = h.turn(&id, vec![change("a.toy", "x", "BAD")]).await;
    assert_eq!(told(&e), ["a.toy:1:1 do not write BAD"]);
    let (first, p) = (h.log()[0].clone(), h.held()[0].clone());
    assert!(first["cwd"].as_str().unwrap().starts_with(&h.at("copies").display().to_string()), "{first}");
    assert!(p.write_roots[0].exists() && !p.read_roots.contains(&h.at("ws")), "{:?}", p.read_roots);
    h.call("session/close", json!({"session_id": id})).await.unwrap();
    assert!(!p.write_roots[0].exists());
}

/// A subagent without a copy of its own works in that of its parent, with the same folder for servers.
/// Its end leaves the parent what its server needs, and the last one that ends removes it.
#[tokio::test]
async fn the_folder_of_a_copy_stays_until_the_last_one_ends() {
    let mut h = harness(&toy("toy", PUSH, ""));
    h.put("a.toy", "def one\n");
    let id = h.open(json!({"own_copy": true})).await;
    let q = || ask(json!({"operation": "document_symbol", "path": "a.toy"}));
    h.turn(&id, vec![q()]).await;
    let home = h.held()[0].write_roots[0].clone();
    std::fs::write(home.join("built"), "x").unwrap();
    h.turn(&id, vec![call("core__agent", json!({"task": "look"})), q()]).await;
    assert_eq!(h.held().iter().map(|p| p.write_roots[0].clone()).collect::<Vec<_>>(), [home.clone(), home.clone()]);
    let last = h.log().iter().rfind(|l| l.get("started").is_some()).unwrap()["pid"].as_u64().unwrap();
    until("the subagent's ends", || !alive(last)).await;
    assert!(home.join("built").exists() && home.with_extension("lsp").exists());
    h.call("session/close", json!({"session_id": id})).await.unwrap();
    assert!(!home.exists() && !home.with_extension("lsp").exists());
}

/// Errors that nobody waits for any more start no new turn.
#[tokio::test]
async fn errors_wake_nobody() {
    let mut h = harness(&toy("toy", PUSH, ""));
    let id = h.open(json!({"budgets": {"max_steps_per_turn": 1}})).await;
    let e = h.turn(&id, vec![write("a.toy", "BAD")]).await;
    assert_eq!((e.last().unwrap()["reason"].as_str(), told(&e).len()), (Some("budget"), 1));
    tokio::time::sleep(Duration::from_millis(700)).await;
    while let Ok(n) = h.rx.try_recv() {
        assert_ne!(n.params["event"]["type"], "turn.started", "{}", n.params);
    }
}

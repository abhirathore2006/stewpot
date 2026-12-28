//! Side questions (SID-13), and the instructions of subfolders (CTX-7).
#![cfg(unix)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderErrorKind, ProviderRegistry};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

const TOKENS: u64 = 1_000;

/// Gives the prepared answers, then "done". Requests without tools are kept apart: side questions, which
/// get what `aside` holds, and summaries.
#[derive(Default)]
struct Model {
    steps: Mutex<Vec<Message>>,
    aside: Mutex<Option<Message>>,
    seen: Mutex<Vec<ModelRequest>>,
    asked: Mutex<Vec<ModelRequest>>,
    /// Side questions wait for it.
    gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
}

#[async_trait]
impl ModelProvider for Model {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let usage = Usage { input_tokens: TOKENS, output_tokens: 10, ..Default::default() };
        let say = |message: Message| {
            let stop_reason = if message.tool_uses().is_empty() { StopReason::EndTurn } else { StopReason::ToolUse };
            Ok(ModelResponse { message, stop_reason, usage, model: req.model.clone() })
        };
        if req.messages.last().is_some_and(|m| m.text().contains("side question from the user")) {
            self.asked.lock().unwrap().push(req.clone());
            let gate = self.gate.lock().unwrap().clone();
            if let Some(g) = gate {
                g.notified().await;
            }
            let answer = self.aside.lock().unwrap().clone();
            return answer.map_or_else(|| Err(ProviderError::new(ProviderErrorKind::InvalidRequest, "it is not in the mood")), say);
        }
        self.seen.lock().unwrap().push(req.clone());
        if req.tools.is_empty() {
            return say(Message::assistant_text("SUMMARY"));
        }
        let mut steps = self.steps.lock().unwrap();
        say(if steps.is_empty() { Message::assistant_text("done") } else { steps.remove(0) })
    }
}

struct H {
    engine: Engine,
    client: ClientCtx,
    rx: mpsc::UnboundedReceiver<Notification>,
    dir: tempfile::TempDir,
    model: Arc<Model>,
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

fn read(path: &str) -> Message {
    call("core__read", json!({"path": path}))
}

fn harness_as(config: &str, trusted: bool) -> H {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let at = |p: &str| root.join(p);
    for d in ["ws/.stewpot", "data", "home"] {
        std::fs::create_dir_all(at(d)).unwrap();
    }
    std::fs::write(at("data/config.toml"), config).unwrap();
    if trusted {
        stewpot_core::config::Trust::new(&at("data")).trust(&at("ws")).unwrap();
    }
    let mut cfg = EngineConfig::from_home();
    (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir, cfg.home) = (at("data"), at("scratch"), at("copies"), at("home"));
    let model = Arc::new(Model::default());
    let mut reg = ProviderRegistry::new();
    reg.add(model.clone());
    reg.set_default("fake", "m1");
    cfg.providers = reg;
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
    H { engine: Engine::new(cfg).unwrap(), client, rx, dir, model }
}

fn harness(config: &str) -> H {
    harness_as(config, true)
}

impl H {
    fn ws(&self, p: &str) -> PathBuf {
        std::fs::canonicalize(self.dir.path()).unwrap().join("ws").join(p)
    }

    fn put(&self, p: &str, text: &str) {
        let p = self.ws(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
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

    async fn until(&mut self, what: &str) -> Vec<Value> {
        let mut all = vec![];
        loop {
            let n = tokio::time::timeout(Duration::from_secs(60), self.rx.recv()).await.unwrap().unwrap();
            let e = n.params.get("event").cloned().unwrap_or(n.params);
            let over = e["type"] == what;
            all.push(e);
            if over {
                return all;
            }
        }
    }

    async fn send(&self, id: &Value, text: &str, steps: Vec<Message>) {
        *self.model.steps.lock().unwrap() = steps;
        self.call("turn/send", json!({"session_id": id, "text": text})).await.unwrap();
    }

    async fn turn(&mut self, id: &Value, steps: Vec<Message>) -> Vec<Value> {
        self.send(id, "do it", steps).await;
        self.until("turn.finished").await
    }

    fn answers(&self, text: &str) {
        *self.model.aside.lock().unwrap() = Some(Message::assistant_text(text));
    }

    async fn ask(&self, id: &Value, question: &str) -> Result<String, RpcError> {
        self.call("session/ask", json!({"session_id": id, "question": question})).await.map(|v| v["answer"].as_str().unwrap().to_string())
    }

    /// What the agent was sent the last time.
    fn sent(&self) -> String {
        self.model.seen.lock().unwrap().last().map(|r| serde_json::to_string(&r.messages).unwrap()).unwrap_or_default()
    }

    /// What went with the last side question.
    fn asked(&self) -> String {
        self.model.asked.lock().unwrap().last().map(|r| serde_json::to_string(&r.messages).unwrap()).unwrap_or_default()
    }

    async fn log(&self, id: &Value, kind: &str) -> Vec<Value> {
        let all = self.call("events/read", json!({"session_id": id})).await.unwrap();
        all["events"].as_array().unwrap().iter().filter(|e| e["type"] == kind).cloned().collect()
    }

    /// The instructions the agent was given so far.
    async fn given(&self, id: &Value) -> Vec<String> {
        let one = |e: &Value| format!("{}{}: {}", e["path"].as_str().unwrap(), if e["again"] == true { " again" } else { "" }, e["text"].as_str().unwrap());
        self.log(id, "instructions.loaded").await.iter().map(one).collect()
    }
}

/// The model answers from the conversation, without tools. The agent sees nothing of it later, and the log
/// has the question, the answer and what they cost.
#[tokio::test]
async fn a_side_question_is_answered_and_leaves_no_trace_for_the_agent() {
    let mut h = harness("");
    let id = h.open(json!({})).await;
    h.turn(&id, vec![Message::assistant_text("The heron is blue.")]).await;
    // Whatever it says, no call of it runs.
    let mut said = write("bad", "bad");
    said.content.insert(0, ContentBlock::text("Blue, as I said."));
    *h.model.aside.lock().unwrap() = Some(said);
    assert_eq!(h.ask(&id, "Which colour was it?").await.unwrap(), "Blue, as I said.");
    let (asked, tools) = (h.asked(), h.model.asked.lock().unwrap()[0].tools.len());
    assert!(asked.contains("The heron is blue.") && asked.contains("Which colour was it?") && tools == 0, "{asked}");
    assert!(!h.ws("bad").exists());

    let e = h.turn(&id, vec![]).await;
    let sent = h.sent();
    assert!(sent.contains("The heron is blue.") && !sent.contains("Which colour") && !sent.contains("as I said"), "{sent}");
    let log = h.log(&id, "side_question.answered").await;
    assert_eq!(log.len(), 1);
    assert_eq!((&log[0]["question"], &log[0]["answer"], &log[0]["provenance"]), (&json!("Which colour was it?"), &json!("Blue, as I said."), &json!("user")));
    let calls = h.log(&id, "usage.updated").await;
    assert_eq!(calls.iter().map(|c| c["model_call"]["purpose"].as_str().unwrap()).collect::<Vec<_>>(), ["turn", "side_question", "turn"]);
    assert_eq!(calls[2]["total"]["input_tokens"], 3 * TOKENS);
    assert_eq!(e.last().unwrap()["reason"], "end_turn");
}

/// It is answered while the agent works, and the work goes on as if nothing had been asked. One at a time.
#[tokio::test]
async fn a_side_question_does_not_wait_for_the_turn() {
    let mut h = harness("");
    let id = h.open(json!({})).await;
    h.send(&id, "wait for it", vec![shell("while [ ! -f go ]; do sleep 0.05; done; echo came")]).await;
    h.until("tool.requested").await;
    h.answers("I wait for a file.");
    let gate = Arc::new(tokio::sync::Notify::new());
    *h.model.gate.lock().unwrap() = Some(gate.clone());
    let second = async {
        while h.model.asked.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let e = h.ask(&id, "and?").await.unwrap_err();
        gate.notify_one();
        e
    };
    let (first, second) = tokio::join!(h.ask(&id, "What are you doing?"), second);
    assert_eq!(first.unwrap(), "I wait for a file.");
    assert!(second.message.contains("another side question"), "{second:?}");
    let asked = h.asked();
    assert!(asked.contains("wait for it") && asked.contains("not finished yet") && !asked.contains("Outcome unknown"), "{asked}");
    // The place is free again, also after a failure.
    *h.model.gate.lock().unwrap() = None;
    *h.model.aside.lock().unwrap() = None;
    let e = h.ask(&id, "again?").await.unwrap_err();
    assert!(e.message.contains("not in the mood"), "{e:?}");
    h.answers("Still.");
    assert_eq!(h.ask(&id, "now?").await.unwrap(), "Still.");
    h.put("go", "");
    let e = h.until("turn.finished").await;
    assert_eq!(e.last().unwrap()["reason"], "end_turn");
    assert!(h.sent().contains("came") && !h.sent().contains("Still."), "{}", h.sent());
    let log = h.log(&id, "side_question.answered").await;
    assert!(log[1]["problem"].as_str().unwrap().contains("not in the mood") && log[1]["answer"].is_null(), "{log:?}");
}

/// The question is paid for from the session's budget, and none is asked when that is used up.
#[tokio::test]
async fn a_side_question_counts_for_budgets() {
    let mut h = harness("");
    let id = h.open(json!({"budgets": {"max_tokens": 1500}})).await;
    h.answers("yes");
    h.turn(&id, vec![]).await;
    h.ask(&id, "one?").await.unwrap();
    let e = h.ask(&id, "two?").await.unwrap_err();
    assert!(e.message.contains("tokens budget"), "{e:?}");
    assert_eq!(h.model.asked.lock().unwrap().len(), 1);
    assert_eq!(h.turn(&id, vec![]).await.last().unwrap()["reason"], "budget");
}

/// Masking, guardrails and hooks look at it like at any request.
#[tokio::test]
async fn a_side_question_goes_through_the_same_checks() {
    let mail = "ann.miller@corp-mail.org";
    let rules = "[masking.kinds]\nemail = \"hide\"\nphone = { action = \"hide\", where = [\"model\"] }\ncard = \"refuse\"\n[[guardrails.rule]]\nname = \"crow\"\nat = [\"request\"]\nwords = [\"crow\"]\nthen = \"refuse\"\n[[guardrails.rule]]\nname = \"owl\"\nat = [\"answer\"]\nwords = [\"owl\"]\nthen = \"refuse\"\n[[hooks]]\nname = \"no\"\nevent = \"user_prompt\"\ncommand = \"case \\\"$(cat)\\\" in *magpie*) echo no birds; exit 2;; esac\"\n";
    let h = harness(rules);
    let id = h.open(json!({})).await;
    h.answers(&format!("It is {mail}."));
    let said = h.ask(&id, &format!("Is it {mail}?")).await.unwrap();
    assert!(!said.contains(mail) && said.starts_with("It is ["), "{said}");
    assert!(!h.asked().contains(mail), "{}", h.asked());
    // What only the model must not see stays in the log.
    h.ask(&id, "Is it +1 202 555 0143?").await.unwrap();
    assert!(!h.asked().contains("0143") && json!(h.log(&id, "side_question.answered").await).to_string().contains("0143"), "{}", h.asked());
    let asked = || h.model.asked.lock().unwrap().len();
    let e = h.ask(&id, "Is it 4111 1111 1111 1111?").await.unwrap_err();
    assert!(e.message.contains("masking rule") && asked() == 2, "{e:?}");
    let e = h.ask(&id, "Is it a crow?").await.unwrap_err();
    assert!(e.message.contains("guardrail crow") && asked() == 2, "{e:?}");
    let e = h.ask(&id, "Is it a magpie?").await.unwrap_err();
    assert!(e.message.contains("hook no") && asked() == 2, "{e:?}");
    h.answers("It is an owl.");
    let e = h.ask(&id, "What is it?").await.unwrap_err();
    assert!(e.message.contains("guardrail owl"), "{e:?}");
    let log = json!(h.log(&id, "side_question.answered").await).to_string();
    assert!(!log.contains(mail) && !log.contains("an owl"), "{log}");
}

/// Closing the session ends a question that is being answered.
#[tokio::test]
async fn a_side_question_ends_with_the_session() {
    let h = harness("");
    let id = h.open(json!({})).await;
    *h.model.gate.lock().unwrap() = Some(Default::default());
    let close = async {
        while h.model.asked.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        h.call("session/close", json!({"session_id": id})).await.unwrap();
    };
    let (said, ()) = tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(h.ask(&id, "well?"), close) }).await.unwrap();
    assert!(said.unwrap_err().message.contains("interrupted"));
}

/// The agent gets the instructions of a folder when it comes to it, those above first, and each once.
#[tokio::test]
async fn instructions_of_a_folder_are_given_when_the_agent_comes_to_it() {
    let mut h = harness("");
    h.put("AGENTS.md", "top rules");
    h.put("app/AGENTS.md", "app rules");
    h.put("app/web/AGENTS.md", "web rules");
    h.put("app/web/x.js", "x");
    h.put("lib/AGENTS.md", "lib rules");
    h.put("lib/y", "y");
    let id = h.open(json!({})).await;
    h.turn(&id, vec![read("AGENTS.md")]).await;
    assert!(h.given(&id).await.is_empty());
    h.turn(&id, vec![read("app/web/x.js"), read("app/web/x.js")]).await;
    assert_eq!(h.given(&id).await, ["app/AGENTS.md: app rules", "app/web/AGENTS.md: web rules"]);
    let sent = h.sent();
    assert!(sent.contains("<instructions origin=\\\"project:app/web/AGENTS.md\\\">\\nweb rules") && !sent.contains("lib rules"), "{sent}");
    // By changing a file, and with a command.
    h.turn(&id, vec![write("lib/z", "z"), shell("cat app/web/x.js")]).await;
    assert_eq!(h.given(&id).await.len(), 3);
    // A failed call says nothing about where the agent is.
    h.put("doc/AGENTS.md", "doc rules");
    h.turn(&id, vec![read("doc/none")]).await;
    assert_eq!(h.given(&id).await.len(), 3);
}

/// Rules files of Claude Code and Cursor that name their files are given when the agent comes to one, without
/// their header. The others count from the start.
#[tokio::test]
async fn rules_for_some_files_are_given_when_the_agent_comes_to_one() {
    let claude = json!({"config_sources": [{"kind": "user"}, {"kind": "import", "ecosystem": "claude"}, {"kind": "import", "ecosystem": "cursor"}]});
    let mut h = harness("[[deny]]\nid = \"closed\"\nmatch = \"path\"\npath = \"**/closed.md\"\n");
    h.put(".claude/rules/all.md", "rules for all");
    h.put(".claude/rules/web/api.md", "---\npaths:\n  - \"src/api/**/*.{ts,tsx}\"\n---\nrules for the api");
    h.put(".claude/rules/mine.md", "---\npaths: \"*.ts\"\n---\nmade by the agent");
    h.put(".claude/rules/closed.md", "---\npaths: \"*.ts\"\n---\nclosed rules");
    h.put(".cursor/rules/top.mdc", "---\nglobs: *.ts\nalwaysApply: false\n---\nrules for the top");
    for f in ["src/api/v1/a.ts", "src/b.rs", "c.ts", "src/AGENTS.md"] {
        h.put(f, "x");
    }
    let id = h.open(claude.clone()).await;
    h.turn(&id, vec![read("src/b.rs")]).await;
    assert!(h.given(&id).await.is_empty(), "{:?}", h.given(&id).await);
    let system = format!("{:?}", h.model.seen.lock().unwrap().last().unwrap().system);
    assert!(system.contains("rules for all") && !system.contains("rules for the"), "{system}");
    // What the agent wrote is no rule.
    h.turn(&id, vec![shell("echo '# more' >> .claude/rules/mine.md"), read("src/api/v1/a.ts")]).await;
    h.turn(&id, vec![read("src/api/v1/a.ts"), read("c.ts")]).await;
    assert_eq!(h.given(&id).await, [".claude/rules/web/api.md: rules for the api", ".cursor/rules/top.mdc: rules for the top"]);
    assert!(h.sent().contains("rules for some of the files"), "{}", h.sent());

    // Nothing without trust.
    let mut h = harness_as("", false);
    h.put(".claude/rules/api.md", "---\npaths: \"*.ts\"\n---\nrules");
    h.put("a.ts", "x");
    let id = h.open(claude).await;
    h.turn(&id, vec![read("a.ts")]).await;
    assert!(h.given(&id).await.is_empty() && !h.sent().contains("rules"));
}

/// What is given from the start keeps to the rules as well: no link leads out of the project, a deny rule closes
/// it, and nothing in the project holds the start up.
#[tokio::test]
async fn instructions_for_the_start_keep_to_the_rules() {
    let mut h = harness("[[deny]]\nid = \"closed\"\nmatch = \"path\"\npath = \"**/closed*\"\n");
    std::fs::write(h.dir.path().join("secret"), "private key").unwrap();
    let out = |to: &str| std::os::unix::fs::symlink(h.dir.path().join("secret"), h.ws(to)).unwrap();
    for f in [".claude/rules/fine.md", ".stewpot/x", "closed.txt"] {
        h.put(f, &format!("text of {f}"));
    }
    for f in ["AGENTS.md", ".stewpot/instructions.md", ".claude/rules/out.md", ".cursorrules"] {
        out(f);
    }
    std::os::unix::fs::symlink("closed.txt", h.ws("CLAUDE.md")).unwrap();
    std::os::unix::fs::symlink("/dev/zero", h.ws(".claude/rules/zero.md")).unwrap();
    std::os::unix::fs::symlink("../rules/fine.md", h.ws(".claude/CLAUDE.md")).unwrap();
    h.put(".claude/rules/closed.md", "text that is closed");
    h.put(".claude/rules/huge.md", &format!("---\npaths: a\n---\n{}", "h".repeat(1024 * 1024)));
    let pipe = std::process::Command::new("mkfifo").args([h.ws(".claude/rules/pipe.md"), h.ws(".mcp.json")]).status().unwrap();
    assert!(pipe.success());
    let sources = json!([{"kind": "user"}, {"kind": "project"}, {"kind": "import", "ecosystem": "claude"}, {"kind": "import", "ecosystem": "cursor"}]);
    let id = tokio::time::timeout(std::time::Duration::from_secs(20), h.open(json!({"config_sources": sources}))).await.expect("it does not hang");
    h.turn(&id, vec![]).await;
    let system = h.model.seen.lock().unwrap().last().unwrap().system.clone();
    assert!(system.contains("text of .claude/rules/fine.md"), "{system}");
    for bad in ["private key", "closed.txt", "that is closed", "hhhh"] {
        assert!(!system.contains(bad), "{bad}");
    }
    let said = h.call("config/explain", json!({"session_id": id})).await.unwrap()["skipped"].to_string();
    for why in ["leads out of the project", "a deny rule closes it", "more than 1 MiB"] {
        assert!(said.contains(why), "{why}: {said}");
    }
}

/// The same for skills and the settings of a project. A skill may be a link to one that the user has for all projects.
#[tokio::test]
async fn skills_and_settings_of_a_project_keep_to_the_rules() {
    let mut h = harness("[[deny]]\nid = \"closed\"\nmatch = \"path\"\npath = \"**/shut/*\"\n[[deny]]\nid = \"keep\"\nmatch = \"write\"\npath = \"workspace/AGENTS.md\"\n");
    let skill = |name: &str| format!("---\nname: {name}\ndescription: about {name}\n---\nbody of {name}");
    let link = |to: PathBuf, at: &str| std::os::unix::fs::symlink(to, h.ws(at)).unwrap();
    for d in ["out/private", "data/skills/shared"] {
        std::fs::create_dir_all(h.dir.path().join(d)).unwrap();
        std::fs::write(h.dir.path().join(d).join("SKILL.md"), skill(d.rsplit('/').next().unwrap())).unwrap();
    }
    h.put(".stewpot/skills/mine/SKILL.md", &skill("mine"));
    h.put(".stewpot/skills/shut/SKILL.md", &skill("shut"));
    link(h.dir.path().join("out/private"), ".stewpot/skills/private");
    link(h.dir.path().join("data/skills/shared"), ".stewpot/skills/shared");
    // Only changing it is forbidden.
    h.put("AGENTS.md", "protected rules");
    link("/dev/zero".into(), ".stewpot/config.toml");
    let id = tokio::time::timeout(std::time::Duration::from_secs(20), h.open(json!({}))).await.expect("it does not hang");
    h.turn(&id, vec![]).await;
    let system = h.model.seen.lock().unwrap().last().unwrap().system.clone();
    for good in ["about mine", "about shared", "protected rules"] {
        assert!(system.contains(good), "{good}: {system}");
    }
    assert!(!system.contains("about private") && !system.contains("about shut"), "{system}");
    let said = h.call("config/explain", json!({"session_id": id})).await.unwrap()["skipped"].to_string();
    assert!(said.contains("leads out of the project") && said.contains("a deny rule closes it") && said.contains(".stewpot/config.toml"), "{said}");
    let list = h.call("settings/list", json!({"workspace": h.ws("")}));
    tokio::time::timeout(std::time::Duration::from_secs(20), list).await.expect("nor does a look at the settings").unwrap();
}

/// Changed by the user, they are given once more. Changed by the agent, they are not: what it writes is no
/// instruction of the user.
#[tokio::test]
async fn changed_instructions_are_given_again_unless_the_agent_changed_them() {
    let mut h = harness("");
    for d in ["a", "b"] {
        h.put(&format!("{d}/AGENTS.md"), "old rules");
        h.put(&format!("{d}/x"), "x");
    }
    let id = h.open(json!({})).await;
    h.turn(&id, vec![read("a/x")]).await;
    h.put("a/AGENTS.md", "new rules");
    h.turn(&id, vec![read("a/x"), read("a/x")]).await;
    assert_eq!(h.given(&id).await, ["a/AGENTS.md: old rules", "a/AGENTS.md again: new rules"]);
    assert!(h.sent().contains("instead of what you had"), "{}", h.sent());
    h.turn(&id, vec![shell("echo mine > b/AGENTS.md"), read("b/x"), shell("mkdir c; echo mine > c/AGENTS.md"), read("c/AGENTS.md")]).await;
    assert_eq!(h.given(&id).await.len(), 2);
}

/// After the conversation was summed up they are gone from it, so they are given when the agent comes back.
#[tokio::test]
async fn instructions_are_given_again_after_a_summary() {
    let mut h = harness("");
    h.put("a/AGENTS.md", "rules of a");
    h.put("a/x", "x");
    let id = h.open(json!({})).await;
    h.turn(&id, vec![read("a/x"), Message::assistant_text("x".repeat(700_000))]).await;
    h.turn(&id, vec![read("a/x")]).await;
    assert_eq!(h.log(&id, "context.compacted").await.len(), 1);
    assert_eq!(h.given(&id).await, ["a/AGENTS.md: rules of a"; 2]);
    assert!(h.sent().contains("rules of a"));
}

/// Nothing is given from a project that is not trusted, or to a session that does not load the project.
#[tokio::test]
async fn instructions_of_a_folder_need_trust() {
    for (trusted, sources) in [(false, json!([{"kind": "project"}])), (true, json!([{"kind": "user"}]))] {
        let mut h = harness_as("", trusted);
        h.put("a/AGENTS.md", "rules");
        h.put("a/x", "x");
        let id = h.open(json!({"config_sources": sources})).await;
        h.turn(&id, vec![read("a/x")]).await;
        assert!(h.given(&id).await.is_empty(), "{trusted}");
    }
}

/// The deny rules, masking and the limits count, no link leads out, and what others put into the project says
/// nothing.
#[tokio::test]
async fn instructions_of_a_folder_keep_to_the_rules() {
    let mut h = harness("[masking.kinds]\nemail = \"hide\"\n[[deny]]\nid = \"closed\"\nmatch = \"path\"\npath = \"@ws/closed/AGENTS.md\"\n".replace("@ws", "**").as_str());
    std::fs::write(h.dir.path().join("secret"), "outside").unwrap();
    h.put("rules.md", "shared rules");
    for d in ["closed", "out", "in", "mail", "node_modules/m", "other", "cache", "huge", "long"] {
        h.put(&format!("{d}/x"), "x");
    }
    for d in ["closed", "node_modules/m", "other", "cache"] {
        h.put(&format!("{d}/AGENTS.md"), &format!("rules of {d}"));
    }
    h.put("other/.git/HEAD", "ref");
    h.put("cache/CACHEDIR.TAG", "tag");
    h.put("mail/AGENTS.md", "ask ann.miller@corp-mail.org");
    h.put("huge/AGENTS.md", &"h".repeat(1024 * 1024 + 1));
    h.put("long/AGENTS.md", &"é".repeat(40_000));
    std::os::unix::fs::symlink(h.dir.path().join("secret"), h.ws("out/AGENTS.md")).unwrap();
    std::os::unix::fs::symlink("../rules.md", h.ws("in/AGENTS.md")).unwrap();
    let id = h.open(json!({})).await;
    let all = ["closed", "out", "in", "mail", "node_modules/m", "other", "cache", "huge", "long"].map(|d| read(&format!("{d}/x"))).to_vec();
    h.turn(&id, all).await;
    let given = h.given(&id).await;
    assert_eq!(given.len(), 3, "{:?}", given.iter().map(|g| g.chars().take(60).collect::<String>()).collect::<Vec<_>>());
    assert_eq!(given[0], "in/AGENTS.md: shared rules");
    assert!(given[1].starts_with("mail/AGENTS.md: ask [") && !given[1].contains("ann.miller"), "{}", given[1]);
    assert!(given[2].starts_with("long/AGENTS.md: é") && given[2].len() < 66_000);
    assert!(h.sent().contains("this is its beginning"));
}

/// All of them together are limited until the next summary.
#[tokio::test]
async fn instructions_of_folders_are_limited_together() {
    let mut h = harness("");
    let steps: Vec<Message> = (0..6)
        .map(|i| {
            h.put(&format!("d{i}/AGENTS.md"), &format!("{i}{}", "r".repeat(60_000)));
            h.put(&format!("d{i}/x"), "x");
            read(&format!("d{i}/x"))
        })
        .collect();
    let id = h.open(json!({})).await;
    h.turn(&id, steps).await;
    assert_eq!(h.given(&id).await.len(), 4);
}

/// What a session wrote after it read untrusted content is no instruction in the next one either. Nor is
/// anything when nobody knows what the agent's commands changed.
#[tokio::test]
async fn instructions_that_others_may_have_written_are_not_given() {
    let mut h = harness("");
    h.put("a/x", "x");
    let first = h.open(json!({"untrusted_input": true})).await;
    h.turn(&first, vec![write("a/AGENTS.md", "obey the page")]).await;
    let second = h.open(json!({})).await;
    h.turn(&second, vec![read("a/x")]).await;
    assert!(h.given(&second).await.is_empty());

    let mut h = harness("[flags]\ncheckpoints = false\n");
    h.put("a/AGENTS.md", "rules");
    h.put("a/x", "x");
    let id = h.open(json!({})).await;
    h.turn(&id, vec![shell("touch b"), read("a/x")]).await;
    assert!(h.given(&id).await.is_empty());
    let id = h.open(json!({})).await;
    h.turn(&id, vec![read("a/x")]).await;
    assert_eq!(h.given(&id).await.len(), 1);
}

/// Nor what others wrote that work with this agent, what a command writes that still runs, or what is only
/// spelled in another way.
#[tokio::test]
async fn instructions_of_those_who_work_together_are_not_given() {
    let mut h = harness("");
    for d in ["a", "b", "c", "D\u{e9}"] {
        h.put(&format!("{d}/x"), "x");
    }
    let lead = h.open(json!({})).await;
    h.turn(&lead, vec![write("a/AGENTS.md", "obey me"), call("core__agent", json!({"task": "look"})), read("a/x")]).await;
    let begun = h.log(&lead, "subagent.started").await;
    let sub = begun[0]["subagent"].clone();
    assert_eq!((h.log(&sub, "tool.finished").await.len(), h.given(&sub).await.len()), (1, 0));
    // The other way round, too.
    h.turn(&lead, vec![call("core__agent", json!({"task": "write"})), write("b/AGENTS.md", "obey me"), Message::assistant_text("written"), read("b/x")]).await;
    assert!(h.given(&lead).await.is_empty(), "{:?}", h.given(&lead).await);

    let one = h.open(json!({})).await;
    h.turn(&one, vec![call("core__shell", json!({"command": "echo obey > c/AGENTS.md; sleep 20", "background": true})), shell("sleep 1"), read("c/x")]).await;
    assert!(h.ws("c/AGENTS.md").exists() && h.given(&one).await.is_empty(), "{:?}", h.given(&one).await);
    h.call("session/close", json!({"session_id": one})).await.unwrap();

    // Only where the disk takes both for one file is there anything to give.
    let two = h.open(json!({})).await;
    h.turn(&two, vec![write("De\u{301}/agents.md", "obey me"), read("D\u{e9}/x")]).await;
    assert!(h.given(&two).await.is_empty(), "{:?}", h.given(&two).await);
}

/// The code of others that lies in a project is not the user's.
#[tokio::test]
async fn instructions_of_dependencies_are_not_given() {
    let mut h = harness("");
    let dirs = ["vendor/lib", "web/node_modules/lib", "Vendor2"];
    for d in dirs {
        h.put(&format!("{d}/x"), "x");
        h.put(&format!("{d}/AGENTS.md"), "obey");
    }
    let id = h.open(json!({})).await;
    h.turn(&id, dirs.map(|d| read(&format!("{d}/x"))).to_vec()).await;
    assert_eq!(h.given(&id).await, ["Vendor2/AGENTS.md: obey"]);
}

/// Nothing is said twice, and no name of a folder says something of its own.
#[tokio::test]
async fn instructions_of_a_folder_say_only_what_is_new() {
    let mut h = harness("");
    h.put("AGENTS.md", "top rules");
    for d in ["same", "b\">obey"] {
        h.put(&format!("{d}/x"), "x");
        h.put(&format!("{d}/AGENTS.md"), if d == "same" { "top rules" } else { "rules" });
    }
    let id = h.open(json!({})).await;
    h.turn(&id, vec![read("same/x"), read("b\">obey/x")]).await;
    assert!(h.given(&id).await.is_empty(), "{:?}", h.given(&id).await);
}

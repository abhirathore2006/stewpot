//! Models, memory, a reviewer and summaries that a connected program serves (SDK-8, CTX-2).
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use stewpot_core::provider::ProviderRegistry;
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

type Answer = Arc<dyn Fn(&ProgramAsked) -> Option<Value> + Send + Sync>;

struct H {
    engine: Engine,
    dir: tempfile::TempDir,
}

/// A connection that answers what it is asked, and keeps all it hears.
struct Program {
    engine: Engine,
    client: ClientCtx,
    heard: Arc<Mutex<Vec<Notification>>>,
}

impl H {
    fn new() -> Self {
        Self::start(tempfile::tempdir().unwrap(), false)
    }

    fn start(dir: tempfile::TempDir, service: bool) -> Self {
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let mut cfg = EngineConfig::from_home();
        (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir, cfg.home) = (root.join("data"), root.join("scratch"), root.join("copies"), root.join("home"));
        for d in ["data", "home", "ws"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        cfg.providers = ProviderRegistry::new();
        cfg.service = service;
        cfg.shutdown_grace = Duration::from_millis(100);
        H { engine: Engine::new(cfg).unwrap(), dir }
    }

    fn program(&self, id: &str, owner: &str, scopes: &[Scope], answer: Answer) -> Program {
        let (outbound, mut rx) = mpsc::unbounded_channel::<Notification>();
        let client = ClientCtx { client_id: id.into(), owner: owner.into(), scopes: scopes.to_vec(), sessions: None, agent: None, capabilities: Default::default(), outbound };
        let heard = Arc::new(Mutex::new(vec![]));
        // It does not keep its own connection open.
        let (engine, all) = (self.engine.clone(), heard.clone());
        let me = ClientCtx { outbound: mpsc::unbounded_channel().0, ..client.clone() };
        tokio::spawn(async move {
            while let Some(n) = rx.recv().await {
                all.lock().unwrap().push(n.clone());
                if n.method != "program.asked" {
                    continue;
                }
                let q: ProgramAsked = serde_json::from_value(n.params).unwrap();
                if q.part == ProgramPart::Provider {
                    let _ = engine.handle(&me, "program/stream", json!({"id": q.id, "text": "a piece"})).await;
                }
                if let Some(mut a) = answer(&q) {
                    a["id"] = json!(q.id);
                    engine.handle(&me, "program/answer", a).await.unwrap();
                }
            }
        });
        Program { engine: self.engine.clone(), client, heard }
    }
}

impl Program {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, params).await
    }

    async fn serve(&self, parts: Value) -> Result<Value, RpcError> {
        self.call("program/serve", json!({"parts": parts})).await
    }

    async fn open(&self, h: &H, more: Value) -> Result<Value, RpcError> {
        let mut p = json!({"workspace": h.dir.path().join("ws"), "mode": "auto", "acknowledge_no_sandbox": true});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let id = self.call("session/create", p).await?["session_id"].clone();
        self.call("events/subscribe", json!({"session_id": id, "from_seq": 1})).await.unwrap();
        Ok(id)
    }

    fn asked(&self, part: ProgramPart) -> Vec<ProgramAsked> {
        let all = self.heard.lock().unwrap();
        all.iter().filter(|n| n.method == "program.asked").map(|n| serde_json::from_value(n.params.clone()).unwrap()).filter(|q: &ProgramAsked| q.part == part).collect()
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        self.heard.lock().unwrap().iter().filter(|n| n.method == "event" && n.params["event"]["type"] == kind).map(|n| n.params["event"].clone()).collect()
    }

    /// Wait until there are so many events of a kind, and give the last.
    async fn until(&self, kind: &str, many: usize) -> Value {
        for _ in 0..1200 {
            let all = self.events(kind);
            if all.len() >= many {
                return all[many - 1].clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no {kind}: {:?}", self.heard.lock().unwrap());
    }
}

fn says(text: &str) -> Value {
    json!({"output": {"message": {"role": "assistant", "content": [{"type": "text", "text": text}]}, "stop_reason": "end_turn", "usage": {"input_tokens": 7, "output_tokens": 2}}})
}

fn runs(command: &str) -> Value {
    json!({"output": {"message": {"role": "assistant", "content": [{"type": "tool_use", "id": "c1", "name": "core__shell", "input": {"command": command}}]}, "stop_reason": "tool_use"}})
}

/// The model runs a command and then speaks; memory has one entry; the reviewer says what `verdict` holds.
fn plays(verdict: &'static str) -> Answer {
    Arc::new(move |q| {
        Some(match q.part {
            ProgramPart::Memory if q.input["op"] == "list" => {
                let space = q.input["spaces"][0].as_str().unwrap();
                let entries = if space.ends_with("/user") { json!([{"space": space, "id": "m1", "text": "likes plums"}]) } else { json!([]) };
                json!({"output": {"entries": entries}})
            }
            ProgramPart::Memory => json!({"output": {"done": true, "entries": []}}),
            ProgramPart::Reviewer => json!({"output": {"verdict": verdict, "reason": "not in my kitchen"}}),
            _ if q.input["messages"].as_array().unwrap().len() == 1 => runs("echo soup > made; cat made"),
            _ => says("done"),
        })
    })
}

fn all_parts() -> Value {
    json!([{"part": "provider", "name": "mine", "models": ["m1"], "pictures": true}, {"part": "memory", "name": "mine"}, {"part": "reviewer", "name": "mine"}])
}

fn named() -> Value {
    json!({"model": "client.mine/m1", "memory": "mine", "reviewer": "mine"})
}

#[tokio::test]
async fn a_session_uses_what_a_program_serves() {
    let h = H::new();
    let p = h.program("c_1", "tester", &Scope::ALL, plays("reject"));
    p.serve(all_parts()).await.unwrap();
    let models = p.call("model/list", json!({})).await.unwrap();
    assert!(models["models"].as_array().unwrap().iter().any(|m| m["model"] == "client.mine/m1"), "{models}");
    let id = p.open(&h, named()).await.unwrap();
    p.call("turn/send", json!({"session_id": id, "text": "cook"})).await.unwrap();
    let done = p.until("turn.finished", 1).await;
    assert_eq!((&done["reason"], &done["result"]), (&json!("end_turn"), &json!("done")), "{done}");
    let pieces = p.events("model.delta");
    assert!(pieces.iter().filter_map(|e| e["text"].as_str()).collect::<String>().starts_with("a piece"), "{pieces:?}");
    let first = &p.asked(ProgramPart::Provider)[0];
    assert_eq!((first.name.as_str(), &first.input["model"], first.session_id.as_ref().map(|s| json!(s))), ("mine", &json!("m1"), Some(id.clone())));
    assert!(first.input["system"].as_str().unwrap().contains("likes plums") || first.input["messages"].to_string().contains("likes plums"), "{first:?}");
    let review = &p.asked(ProgramPart::Reviewer)[0].input;
    assert_eq!((&review["user_requests"], &review["proposed_action"]["tool"]), (&json!(["cook"]), &json!("core.shell")), "{review}");
    let end = p.until("tool.finished", 1).await;
    assert!(end["outcome"] == "rejected" && end["output"].as_str().unwrap().contains("not in my kitchen"), "{end}");
    // Nobody knows what is in it, so it counts as read from outside.
    let kept = p.asked(ProgramPart::Memory);
    assert!(!kept.is_empty() && kept.iter().all(|q| q.name == "mine"));
    assert!(p.heard.lock().unwrap().iter().any(|n| n.params["event"]["type"] == "context.untrusted"));
}

#[tokio::test]
async fn an_action_that_the_reviewer_allows_runs() {
    let h = H::new();
    let p = h.program("c_1", "tester", &Scope::ALL, plays("allow"));
    p.serve(all_parts()).await.unwrap();
    let id = p.open(&h, json!({"model": "client.mine/m1", "reviewer": "mine"})).await.unwrap();
    p.call("turn/send", json!({"session_id": id, "text": "cook"})).await.unwrap();
    let end = p.until("tool.finished", 1).await;
    assert!(end["outcome"] == "ok" || end["output"].as_str().unwrap().contains("soup"), "{end}");
}

/// Without a verdict nothing runs, and a deny rule holds whatever the reviewer says (POL-13).
#[cfg(unix)] // runs a Unix shell command
#[tokio::test]
async fn a_reviewer_that_fails_or_is_gone_allows_nothing() {
    let h = H::new();
    for (verdict, more, why) in [
        ("sure", json!({}), "malformed verdict"),
        ("allow", json!({"deny": [{"id": "no-shell", "match": "tool", "tool": "core.shell"}]}), "no-shell"),
    ] {
        let p = h.program("c_1", "tester", &Scope::ALL, plays(verdict));
        p.serve(all_parts()).await.unwrap();
        let mut with = named();
        with.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let id = p.open(&h, with).await.unwrap();
        p.call("turn/send", json!({"session_id": id, "text": "cook"})).await.unwrap();
        let end = p.until("tool.finished", 1).await;
        assert!(end["outcome"] == "rejected" && end["output"].as_str().unwrap().contains(why), "{end}");
        p.engine.disconnect("c_1");
    }
    // It goes away while it is asked.
    let p = h.program("c_2", "tester", &Scope::ALL, Arc::new(|q| if q.part == ProgramPart::Reviewer { None } else { plays("allow")(q) }));
    p.serve(all_parts()).await.unwrap();
    let watcher = h.program("c_3", "tester", &Scope::ALL, Arc::new(|_| None));
    let id = watcher.open(&h, named()).await.unwrap();
    watcher.call("turn/send", json!({"session_id": id, "text": "cook"})).await.unwrap();
    while p.asked(ProgramPart::Reviewer).is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    p.engine.disconnect("c_2");
    let end = watcher.until("tool.finished", 1).await;
    assert!(end["outcome"] == "rejected" && end["output"].as_str().unwrap().contains("no connected program serves reviewer"), "{end}");
}

#[tokio::test]
async fn parts_are_for_sessions_of_the_same_user_while_they_are_served() {
    let h = H::new();
    let quiet: Answer = Arc::new(|_| None);
    let p = h.program("c_1", "tester", &Scope::ALL, quiet.clone());
    let refused = |r: Result<Value, RpcError>, with: &str| {
        let e = r.unwrap_err();
        assert!(e.message.contains(with), "{with}: {}", e.message);
    };
    refused(p.open(&h, named()).await, "no connected program serves memory mine");
    refused(p.open(&h, json!({"summarizer": "mine"})).await, "no connected program serves summaries mine");
    for (parts, why) in [
        (json!([{"part": "tool", "name": "t"}]), "needs a plugin"),
        (json!([{"part": "memory", "name": "a/b"}]), "letters, digits"),
        (json!([{"part": "memory", "name": "a"}, {"part": "memory", "name": "a"}]), "the same name"),
        (json!([{"part": "provider", "name": "a", "models": [""]}]), "models"),
    ] {
        refused(p.serve(parts).await, why);
    }
    p.serve(all_parts()).await.unwrap();
    // Somebody else, and who may not choose who judges.
    let other = h.program("c_2", "somebody", &Scope::ALL, quiet.clone());
    refused(other.open(&h, named()).await, "no connected program serves");
    assert_eq!(other.call("model/list", json!({})).await.unwrap()["models"], json!([]));
    let few = h.program("c_3", "tester", &[Scope::ReadEvents, Scope::SendTurns], quiet.clone());
    refused(few.open(&h, json!({"mode": "manual", "model": "client.mine/m1", "reviewer": "mine"})).await, "change_mode");
    refused(few.serve(json!([])).await, "administer");
    let mut bound = h.program("c_4", "tester", &Scope::ALL, quiet.clone());
    bound.client.sessions = Some(vec![]);
    refused(bound.serve(all_parts()).await, "single sessions");
    // Only who was asked can answer.
    let id = p.open(&h, json!({"model": "client.mine/m1"})).await.unwrap();
    p.call("turn/send", json!({"session_id": id, "text": "cook"})).await.unwrap();
    while p.asked(ProgramPart::Provider).is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let ask = p.asked(ProgramPart::Provider)[0].id.clone();
    let thief = h.program("c_5", "tester", &Scope::ALL, quiet.clone());
    thief.serve(json!([{"part": "memory", "name": "hers"}])).await.unwrap();
    for method in ["program/answer", "program/stream"] {
        refused(thief.call(method, json!({"id": ask, "text": "x"})).await, "nobody waits");
        refused(few.call(method, json!({"id": ask})).await, "administer");
        refused(other.call(method, json!({"id": ask})).await, "only the program");
    }
    // Whoever stops waiting says so.
    p.call("turn/interrupt", json!({"session_id": id})).await.unwrap();
    p.until("turn.finished", 1).await;
    assert!(p.heard.lock().unwrap().iter().any(|n| n.method == "program.dropped" && n.params["id"] == json!(ask)));
    refused(p.call("program/answer", json!({"id": ask, "output": {}})).await, "nobody waits");
    // What it serves now is all it serves.
    p.serve(json!([])).await.unwrap();
    refused(p.open(&h, json!({"model": "client.mine/m1"})).await, "no connected program serves models mine");
}

/// A program that comes back with another connection goes on where it was.
#[tokio::test]
async fn a_turn_waits_a_moment_for_a_program_that_comes_back() {
    let h = H::new();
    let p = h.program("c_1", "tester", &Scope::ALL, Arc::new(|_| None));
    p.serve(json!([{"part": "provider", "name": "mine"}])).await.unwrap();
    let watcher = h.program("c_2", "tester", &Scope::ALL, Arc::new(|_| None));
    let id = watcher.open(&h, json!({"model": "client.mine/m1"})).await.unwrap();
    p.engine.disconnect("c_1");
    watcher.call("turn/send", json!({"session_id": id, "text": "cook"})).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let again = h.program("c_3", "tester", &Scope::ALL, Arc::new(|_| Some(says("back"))));
    again.serve(json!([{"part": "provider", "name": "mine"}])).await.unwrap();
    let done = watcher.until("turn.finished", 1).await;
    assert_eq!(done["result"], "back", "{done}");
    // Of two with one name, whoever came last is asked.
    let newer = h.program("c_4", "tester", &Scope::ALL, Arc::new(|_| Some(says("newer"))));
    newer.serve(json!([{"part": "provider", "name": "mine"}])).await.unwrap();
    again.engine.disconnect("c_3");
    watcher.call("turn/send", json!({"session_id": id, "text": "more"})).await.unwrap();
    assert_eq!(watcher.until("turn.finished", 2).await["result"], "newer");
}

/// So does a call that is to be judged: it is not refused at once.
#[cfg(unix)] // runs a Unix shell command
#[tokio::test]
async fn a_call_waits_a_moment_for_a_reviewer_that_comes_back() {
    let h = H::new();
    let judge = h.program("c_1", "tester", &Scope::ALL, plays("allow"));
    judge.serve(json!([{"part": "reviewer", "name": "mine"}])).await.unwrap();
    let p = h.program("c_2", "tester", &Scope::ALL, plays("allow"));
    p.serve(json!([{"part": "provider", "name": "mine"}])).await.unwrap();
    let id = p.open(&h, json!({"model": "client.mine/m1", "reviewer": "mine"})).await.unwrap();
    judge.engine.disconnect("c_1");
    p.call("turn/send", json!({"session_id": id, "text": "cook"})).await.unwrap();
    p.until("tool.requested", 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let again = h.program("c_3", "tester", &Scope::ALL, plays("allow"));
    again.serve(json!([{"part": "reviewer", "name": "mine"}])).await.unwrap();
    let end = p.until("tool.finished", 1).await;
    assert_eq!(end["outcome"], "ok", "{end}");
}

/// A program says itself whether its models take pictures.
#[tokio::test]
async fn pictures_go_to_models_of_a_program_that_take_them() {
    let h = H::new();
    let p = h.program("c_1", "tester", &Scope::ALL, Arc::new(|_| Some(says("seen"))));
    p.serve(json!([{"part": "provider", "name": "eyes", "pictures": true}, {"part": "provider", "name": "words"}])).await.unwrap();
    let id = p.open(&h, json!({"model": "client.eyes/m"})).await.unwrap();
    let dot = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    p.call("turn/send", json!({"session_id": id, "text": "look", "attachments": [{"name": "dot.png", "data": dot}]})).await.unwrap();
    p.until("turn.finished", 1).await;
    let sent = |i: usize| p.asked(ProgramPart::Provider)[i].input["messages"][0]["content"].as_array().unwrap().iter().any(|b| b["type"] != "text");
    assert!(sent(0), "{:?}", p.asked(ProgramPart::Provider)[0]);
    let again = |model: &'static str| { let (p, id) = (&p, id.clone()); async move { p.call("session/replay", json!({"session_id": id, "tools": "record", "preview": true, "model": model})).await } };
    again("client.eyes/m").await.unwrap();
    assert!(again("client.words/m").await.unwrap_err().message.contains("dot.png"));
    assert!(again("client.gone/m").await.unwrap_err().message.contains("no connected program"));
    p.call("session/set_model", json!({"session_id": id, "model": "client.words/m"})).await.unwrap();
    let what = p.until("config.changed", 1).await["what"].to_string();
    assert!(what.contains("does not take the files"), "{what}");
    p.call("turn/send", json!({"session_id": id, "text": "and now"})).await.unwrap();
    p.until("turn.finished", 2).await;
    assert!(!sent(1));
}

/// A dead connection is often noticed late. Its program is back already, and is asked what the old one was.
#[cfg(unix)] // runs a Unix shell command
#[tokio::test]
async fn what_waits_for_a_dead_connection_is_asked_over_the_new_one() {
    let h = H::new();
    let reviewer = || json!([{"part": "reviewer", "name": "mine"}]);
    let dead = h.program("c_1", "tester", &Scope::ALL, Arc::new(|_| None));
    dead.serve(reviewer()).await.unwrap();
    let p = h.program("c_2", "tester", &Scope::ALL, plays("allow"));
    p.serve(json!([{"part": "provider", "name": "mine"}])).await.unwrap();
    let with = json!({"model": "client.mine/m1", "reviewer": "mine"});
    let id = p.open(&h, with.clone()).await.unwrap();
    p.call("turn/send", json!({"session_id": id, "text": "cook"})).await.unwrap();
    while dead.asked(ProgramPart::Reviewer).is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Somebody else with a part of that name changes nothing.
    let other = h.program("c_3", "somebody", &Scope::ALL, plays("reject"));
    other.serve(reviewer()).await.unwrap();
    let again = h.program("c_4", "tester", &Scope::ALL, plays("allow"));
    again.serve(reviewer()).await.unwrap();
    assert_eq!(p.until("tool.finished", 1).await["outcome"], "ok");
    assert!(dead.heard.lock().unwrap().iter().any(|n| n.method == "program.dropped") && other.asked(ProgramPart::Reviewer).is_empty());
    // Was it another program and not the same one, then the first still serves when that one goes.
    again.engine.disconnect("c_4");
    p.open(&h, with).await.unwrap();
}

/// Memory is read when a session opens, and after a restart its program needs a moment (SDK-8).
#[tokio::test]
async fn a_session_that_opens_after_a_restart_waits_for_its_memory() {
    let h = H::new();
    let p = h.program("c_1", "tester", &Scope::ALL, plays("allow"));
    p.serve(all_parts()).await.unwrap();
    let id = p.open(&h, named()).await.unwrap();
    p.engine.disconnect("c_1");
    h.engine.shutdown().await;
    let H { engine, dir } = h;
    drop((engine, p));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let h = H::start(dir, true);
    let watcher = h.program("c_2", "tester", &Scope::ALL, Arc::new(|_| None));
    let opens = tokio::spawn({
        let (engine, client, id) = (h.engine.clone(), watcher.client.clone(), id.clone());
        async move { engine.handle(&client, "session/resume", json!({"session_id": id})).await }
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!opens.is_finished(), "opened without its memory");
    let back = h.program("c_3", "tester", &Scope::ALL, Arc::new(|q| if q.part == ProgramPart::Provider { Some(says("hi")) } else { plays("allow")(q) }));
    back.serve(all_parts()).await.unwrap();
    opens.await.unwrap().unwrap();
    back.call("events/subscribe", json!({"session_id": id, "from_seq": 1})).await.unwrap();
    back.call("turn/send", json!({"session_id": id, "text": "what do I like?"})).await.unwrap();
    back.until("turn.finished", 1).await;
    assert!(json!(back.asked(ProgramPart::Provider)[0].input).to_string().contains("likes plums"));
}

/// A session that has become too long, with `summary` as the answer of the one that sums up.
async fn summed_up(summary: Value, config: &str) -> (Program, Value) {
    let h = H::new();
    std::fs::write(h.dir.path().join("data/config.toml"), format!("compact_at = 20000\n{config}")).unwrap();
    let answer: Answer = Arc::new(move |q| {
        let said = q.input["messages"].to_string();
        Some(match q.part {
            ProgramPart::Summary => summary.clone(),
            _ if q.input["model"] == "broken" => json!({"error": "no power"}),
            _ if said.contains("Summarize this conversation") => says("BY THE MODEL"),
            _ if said.contains("go on") => says("going on"),
            _ => says(&format!("chatter {}", "x".repeat(100_000))),
        })
    });
    let p = h.program("c_1", "tester", &Scope::ALL, answer);
    p.serve(json!([{"part": "provider", "name": "mine"}, {"part": "summary", "name": "short"}])).await.unwrap();
    let mut with = json!({"model": "client.mine/m1", "config_sources": [{"kind": "user"}]});
    if config.is_empty() {
        with["summarizer"] = json!("short");
    }
    let id = p.open(&h, with).await.unwrap();
    p.call("turn/send", json!({"session_id": id, "text": "never touch the lemons"})).await.unwrap();
    p.until("turn.finished", 1).await;
    std::fs::write(h.dir.path().join("scratch").join(id.as_str().unwrap()).join("notes.md"), "remember the plums").unwrap();
    p.call("turn/send", json!({"session_id": id, "text": "go on"})).await.unwrap();
    assert_eq!(p.until("turn.finished", 2).await["result"], "going on");
    let compacted = p.until("context.compacted", 1).await;
    (p, compacted)
}

/// CTX-2 and CTX-3: a program writes the summary, and what the user said and the notes stay whatever it writes.
#[tokio::test]
async fn a_program_sums_up_and_nothing_that_the_user_said_is_lost() {
    let (p, e) = summed_up(json!({"output": {"summary": "IN MY WORDS"}}), "").await;
    assert_eq!((&e["by"], &e["problem"]), (&json!("short"), &Value::Null), "{e}");
    let asked = &p.asked(ProgramPart::Summary)[0].input;
    assert!(asked["messages"].to_string().contains("chatter") && asked["instructions"].as_str().unwrap().contains("open tasks") && !asked["system"].as_str().unwrap().is_empty());
    let models = p.asked(ProgramPart::Provider);
    assert_eq!(models.len(), 2, "no model was asked for a summary");
    let sent = models[1].input["messages"].to_string();
    for kept in ["IN MY WORDS", "never touch the lemons", "go on", "remember the plums"] {
        assert!(sent.contains(kept), "{kept} in {sent}");
    }
    assert!(!sent.contains("chatter"));
}

/// CTX-2: what it does not do well, the model does, and the log says why.
#[tokio::test]
async fn the_model_sums_up_when_the_program_does_not() {
    for (answer, why) in [
        (json!({"error": "out of ink"}), "out of ink"),
        (json!({"output": {"summary": " "}}), "gave none"),
        (json!({"output": {}}), "gave none"),
        (json!({"output": {"summary": "x".repeat(20_001)}}), "more than 20000"),
    ] {
        let (p, e) = summed_up(answer, "").await;
        assert!(e["by"].is_null() && e["problem"].as_str().unwrap().contains(why), "{e}");
        let sent = p.asked(ProgramPart::Provider)[2].input["messages"].to_string();
        assert!(sent.contains("BY THE MODEL") && sent.contains("never touch the lemons"), "{sent}");
    }
    // So it is when the model that was chosen for summaries, such as one of a plugin, does not answer.
    let (_, e) = summed_up(Value::Null, "compaction_model = \"client.mine/broken\"\n").await;
    assert!(e["summary"].as_str().unwrap().starts_with("BY THE MODEL") && e["problem"].as_str().unwrap().contains("no power"), "{e}");
}

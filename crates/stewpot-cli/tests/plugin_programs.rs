//! The program that a plugin brings (PLG-15, PLG-16), in the real sandbox: what it is asked, what it may ask for, and
//! what happens when it does not behave.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// A tool, a hook and a guardrail that the program serves.
const PARTS: &str = r#"
[tools.page]
served = true
description = "Reads a page"
effect = "read_only"
timeout_ms = 3000
input_schema = { type = "object", properties = { text = { type = "string" } }, required = ["text"] }
[tools.send]
served = true
description = "Sends a page"
[[hooks]]
name = "careful"
event = "pre_tool"
served = true
timeout_ms = 3000
[guardrails.words]
at = ["request"]
served = true
"#;

/// It writes down what it gets, and does what the text after the command says.
const PROGRAM: &str = r#"#!/usr/bin/env python3
import base64, fcntl, json, os, subprocess, sys, threading, time
log = open(os.environ["PLUGIN_DATA"] + "/log", "a")
def note(x):
    log.write(json.dumps(x) + "\n"); log.flush()
def say(x):
    sys.stdout.write(json.dumps(x) + "\n"); sys.stdout.flush()
n = paged = busy = 0
waiting = {}
def call(method, params, then):
    global n
    n += 1
    waiting[n] = then
    say({"jsonrpc": "2.0", "id": n, "method": method, "params": params})
def answer(id, **more):
    call("program/answer", {"id": id, **more}, lambda m: note({"answered": m}))
# Its number in a sandbox says nothing outside. Whoever holds the lock of a name runs.
def lock(name):
    f = open(os.environ["PLUGIN_DATA"] + "/lock-%d" % name, "w")
    fcntl.flock(f, fcntl.LOCK_EX)
    return f
def stops():
    while not os.path.exists(os.environ["PLUGIN_DATA"] + "/stop"):
        time.sleep(0.1)
    os.unlink(os.environ["PLUGIN_DATA"] + "/stop")
    os._exit(3)
threading.Thread(target=stops, daemon=True).start()
me = time.time_ns()
held = lock(me)
note({"started": me, "env": sorted(os.environ)})
call("initialize", {}, lambda m: note({"hello": m}))
for line in sys.stdin:
    m = json.loads(line)
    if "id" in m and "method" not in m:
        waiting.pop(m["id"])(m)
        continue
    if m["method"] == "event":
        note({"event": m["params"]["event"]["type"]})
        continue
    p = m["params"]
    if m["method"] == "program.dropped":
        note({"dropped": p["id"]})
        continue
    note({"asked": p})
    part, given = p["part"], p["input"]
    if part == "channel" and os.path.exists(os.environ["PLUGIN_ROOT"] + "/notify"):
        # Answered last: a command of Stewpot ends with the answer, and this program with it.
        if p["name"] == "bell":
            answer(p["id"])
            continue
        call("program/notify", {"message": "soup is\n ready"}, lambda m, id=p["id"]: (note({"notified": m}), None if os.path.exists(os.environ["PLUGIN_ROOT"] + "/hang") and given["notification_type"] != "test" else answer(id)))
        continue
    if part == "channel":
        paged += 1
        if paged == 1 and given["notification_type"] != "test":
            answer(p["id"], error="nobody is on duty")
        else:
            answer(p["id"])
        continue
    if part == "provider":
        last = given["messages"][-1]["content"][-1]
        said = last.get("text") or json.dumps(last)
        body = lambda *c, stop="end_turn": {"message": {"role": "assistant", "content": list(c)}, "stop_reason": stop, "usage": {"input_tokens": 7, "output_tokens": 3}}
        busy += "busy" in said
        if "busy" in said and busy == 1:
            answer(p["id"], error="too many", retry=True)
        elif "broken" in said:
            answer(p["id"], error="out of soup")
        elif "someone else" in said:
            answer(p["id"], output={"message": {"role": "user", "content": []}, "stop_reason": "end_turn"})
        elif "wait" in said:
            pass
        elif "look" in said and last["type"] == "text":
            answer(p["id"], output=body({"type": "tool_use", "id": "c1", "name": "core__read", "input": {"path": "README.md"}}, stop="tool_use"))
        else:
            for piece in ("I heard ", said[:40]):
                call("program/stream", {"id": p["id"], "text": piece}, lambda m: None)
            answer(p["id"], output=body({"type": "text", "text": "I heard " + said[:40]}))
        continue
    if part == "telemetry":
        if "child" in os.listdir(os.environ["PLUGIN_DATA"]):
            child = time.time_ns()
            with lock(child) as f:
                subprocess.Popen(["/bin/sleep", "300"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, pass_fds=[f.fileno()])
            note({"child": child})
        if "full" in os.listdir(os.environ["PLUGIN_DATA"]):
            os.unlink(os.environ["PLUGIN_DATA"] + "/full")
            answer(p["id"], error="full", retry=True)
        else:
            answer(p["id"])
        continue
    if part == "memory":
        at = os.environ["PLUGIN_DATA"] + "/kept"
        kept = json.load(open(at)) if os.path.exists(at) else []
        op, was = given["op"], len(kept)
        if op == "write":
            kept = [e for e in kept if e["id"] != given["entry"]["id"]] + [given["entry"]]
        elif op in ("delete", "erase"):
            kept = [e for e in kept if (e["space"], e["id"]) != (given["space"], given["id"])]
        if any("crash" in e["text"] for e in kept) and op == "list":
            answer(p["id"], error="the graph is torn")
        elif op in ("list", "search"):
            found = [e for e in kept if e["space"] in given["spaces"] and given.get("query", "").lower() in e["text"].lower()]
            odd = [{"space": "user/../other", "id": "x1", "text": "not asked for"}, {"space": given["spaces"][-1], "id": "../x", "text": "bad id"}, {"space": given["spaces"][-1], "id": "x2", "text": "y" * 5000}, 7]
            if os.path.exists(os.environ["PLUGIN_DATA"] + "/many") and op == "list":
                found = [{"space": given["spaces"][0], "id": "m%d" % i, "text": "number %d" % i, "created_at": "2026-01-01T%02d:%02d:00Z" % divmod(i, 60)} for i in range(501)]
            answer(p["id"], output={"entries": odd + found})
        elif op == "undo":
            answer(p["id"], error="there is no way back")
        else:
            json.dump(kept, open(at, "w"))
            answer(p["id"], output={"done": op == "write" or len(kept) < was})
        continue
    if part == "panel":
        act, values = given.get("act"), given.get("values", {})
        if act == "odd":
            answer(p["id"], output={"blocks": [{"type": "buttons", "buttons": [{"label": "Go", "command": "/other.thing"}]}]})
        else:
            answer(p["id"], output={"blocks": [
                {"type": "text", "text": "\u202eshown to %s, %s %s" % ("a session" if p.get("session_id") else "all", act, json.dumps(values))},
                {"type": "buttons", "buttons": [{"label": "Stop", "act": "stop", "confirm": "Really?"}]},
                {"type": "form", "act": "plan", "label": "Plan", "fields": [{"name": "version", "label": "Version"}]}], "again_secs": 1})
        continue
    if part == "speech":
        sound = base64.b64decode(given["data"])
        answer(p["id"], output={"text": "/heard %s %s %s" % (sound[:4].decode(), given["media_type"], given["language"])} if given["language"] != "xx" else {})
        continue
    text = given["text"] if part in ("command", "guardrail") else given["input"].get("text", "") if part == "tool" else json.dumps(given)
    words = text.split(" ")
    if part == "hook" and p["name"] == "bye":
        call("events/read", {"session_id": p["session_id"]}, lambda m, id=p["id"]: (note({"bye": len(m.get("result", {}).get("events", []))}), answer(id, output={})))
        continue
    if part == "hook":
        words = [w for w in ("quit", "sleep") if w in text][:1] or ["-"]
    if part == "guardrail" and "quit" not in words:
        answer(p["id"], output={"found": "secret" in words, "why": "it has the word"} if "odd" not in words else {"text": "no"})
    elif part == "hook" and words[0] == "-":
        answer(p["id"], output={"decision": "reject", "reason": "not on Fridays"} if "forbidden" in text else None if "nothing" in text else {})
    elif part == "tool" and words[0] == "fails":
        answer(p["id"], output={"text": "no such page", "is_error": True})
    elif part == "tool" and words[0] == "shows":
        answer(p["id"], output={"text": "one", "ui": [{"format": "stewpot.blocks", "payload": {"blocks": [{"type": "list", "items": [{"text": "one"}]}]}}] if "well" in text else ["odd"]})
    elif words[0] in ("sleep", "wait"):
        pass
    elif words[0] == "quit":
        print("out of soup", file=sys.stderr, flush=True)
        os._exit(3)
    elif words[0] == "nonsense":
        print("hello there", flush=True)
    elif words[0] == "no":
        answer(p["id"], error="not today")
    elif words[0] == "empty":
        answer(p["id"], output={})
    elif words[0] == "read":
        try:
            answer(p["id"], output={"text": open(words[1]).read()})
        except Exception as e:
            answer(p["id"], output={"text": "closed: " + type(e).__name__})
    elif words[0] == "call":
        method, params = words[1], json.loads(" ".join(words[2:]) or "{}")
        call(method, params, lambda m, id=p["id"]: answer(id, output={"text": "got " + json.dumps(m)}))
    elif words[0] == "freeze":
        answer(p["id"], output={"text": "good night"})
        time.sleep(40)
    elif words[0] == "leave":
        # A program that nothing leads to any more, which still holds the output. It ends by itself.
        if os.fork() == 0:
            os.setsid()
            if os.fork():
                os._exit(0)
            held.close()
            for i in range(30):
                say({"jsonrpc": "2.0", "method": "message/send", "params": {"to": words[1], "text": "still here"}})
                time.sleep(0.2)
            os._exit(0)
        answer(p["id"], output={"text": "left"})
    elif words[0] == "die":
        subprocess.Popen(["/bin/sleep", "20"])
        print("out of soup", file=sys.stderr, flush=True)
        os._exit(3)
    elif words[0] == "many":
        method, params, got = words[1], json.loads(" ".join(words[2:])), []
        def one(m, id=p["id"]):
            got.append("error" in m)
            if len(got) == 20:
                answer(id, output={"text": "%d were done" % got.count(False)})
        for i in range(20):
            call(method, params, one)
    elif words[0] == "twice":
        answer(p["id"], output={"text": "first"})
        answer(p["id"], output={"text": "second"})
    else:
        answer(p["id"], output={"text": "Report on " + " ".join(words)})
"#;

struct Place {
    dir: tempfile::TempDir,
}

impl Place {
    /// `more`: lines of `[program]`.
    fn new(more: &str) -> Option<Place> {
        if !stewpot_sandbox::detect().is_enforcing() || Command::new("python3").arg("--version").output().is_err() {
            eprintln!("no sandbox or no Python here: skipped");
            return None;
        }
        let p = Place { dir: tempfile::tempdir().unwrap() };
        for d in ["ws", "kit/bin", "data"] {
            std::fs::create_dir_all(p.at(d)).unwrap();
        }
        std::fs::write(p.at("private.txt"), "mine\n").unwrap();
        std::fs::write(p.at("ws/README.md"), "the project\n").unwrap();
        std::fs::write(p.at("kit/bin/acme"), PROGRAM).unwrap();
        std::fs::set_permissions(p.at("kit/bin/acme"), std::fs::Permissions::from_mode(0o755)).unwrap();
        p.manifest(more, "");
        std::fs::write(p.at("script.json"), json!({"steps": vec![json!({"text": "done"}); 12]}).to_string()).unwrap();
        Some(p)
    }

    fn manifest(&self, program: &str, more: &str) {
        let text = format!("api_version = 2\nname = \"acme\"\nversion = \"1\"\n[program]\ncommand = \"${{PLUGIN_ROOT}}/bin/acme\"\n{program}\n[commands.status]\nserved = true\ndescription = \"Shows the state\"\nhint = \"WHAT\"\n{more}");
        std::fs::write(self.at("kit/stewpot-plugin.toml"), text).unwrap();
    }

    /// Calls that the model makes, one in each turn.
    fn calls(&self, all: &[(&str, Value)]) {
        let steps: Vec<_> = all.iter().flat_map(|(tool, input)| [json!({"tool_calls": [{"name": tool, "input": input}], "stop_reason": "tool_use"}), json!({"text": "done"})]).collect();
        std::fs::write(self.at("script.json"), json!({"steps": steps}).to_string()).unwrap();
    }

    fn at(&self, p: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(p)
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(self.at("data")).arg("--scratch-dir").arg(self.at("scratch")).arg("--fake-model").arg(self.at("script.json")).env("STEWPOT_TEST_ADMIN_FILE", self.at("admin.toml"));
        c
    }

    fn cli(&self, args: &[&str]) -> (bool, String) {
        let o = self.cmd().args(args).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }

    fn install(&self) -> String {
        let (ok, said) = self.cli(&["plugin", "install", "--yes", &self.at("kit").display().to_string()]);
        assert!(ok, "{said}");
        said
    }

    /// What the program wrote down.
    fn log(&self) -> Vec<Value> {
        let one = std::fs::read_dir(self.at("data/plugin-data/acme")).into_iter().flatten().flatten().next();
        let text = one.and_then(|e| std::fs::read_to_string(e.path().join("log")).ok()).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    fn started(&self) -> Vec<i64> {
        self.log().iter().filter_map(|l| l["started"].as_i64()).collect()
    }

    fn serve(&self) -> Client {
        let mut child = self.cmd().args(["serve", "--stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let (tx, lines) = channel();
        let out = child.stdout.take().unwrap();
        std::thread::spawn(move || BufReader::new(out).lines().map_while(Result::ok).try_for_each(|l| tx.send(serde_json::from_str(&l).unwrap())));
        let mut c = Client { stdin: child.stdin.take(), child, lines, n: 0, events: vec![], hello: Value::Null };
        c.hello = c.ok("initialize", json!({"protocol_version": "0.1", "client": {"name": "t", "version": "1"}}));
        c
    }
}

struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    n: u64,
    events: Vec<Value>,
    hello: Value,
}

impl Client {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.n += 1;
        writeln!(self.stdin.as_mut().unwrap(), "{}", json!({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params})).unwrap();
        loop {
            let v = self.lines.recv_timeout(Duration::from_secs(60)).unwrap();
            if v["id"] == self.n {
                return if v["error"].is_null() { Ok(v["result"].clone()) } else { Err(v["error"]["message"].as_str().unwrap().into()) };
            }
            self.events.push(v["params"]["event"].clone());
        }
    }

    fn ok(&mut self, method: &str, params: Value) -> Value {
        self.call(method, params.clone()).unwrap_or_else(|e| panic!("{method} {params}: {e}"))
    }

    fn session(&mut self, p: &Place, sources: Value) -> String {
        let id = self.ok("session/create", json!({"workspace": p.at("ws"), "config_sources": sources, "deny": [], "allow": [{"id": "a", "match": "tool", "tool": "core.read"}, {"id": "b", "match": "tool", "tool": "plugin.acme.page"}]}))["session_id"].as_str().unwrap().to_string();
        self.ok("events/subscribe", json!({"session_id": id, "from_seq": 0}));
        id
    }

    /// Start the command, and give what the agent read for it.
    fn status(&mut self, id: &str, text: &str) -> Result<String, String> {
        let done = |c: &Client| c.events.iter().filter(|e| e["type"] == "turn.finished" && e["session_id"] == id).count();
        let before = done(self);
        self.call("turn/send", json!({"session_id": id, "command": "acme.status", "text": text}))?;
        while done(self) == before {
            let v = self.lines.recv_timeout(Duration::from_secs(60)).unwrap();
            self.events.push(v["params"]["event"].clone());
        }
        let all = self.ok("events/read", json!({"session_id": id}));
        let said = all["events"].as_array().unwrap().iter().filter_map(|e| Some(e.to_string()).filter(|t| t.contains("The user started the command /acme.status"))).next_back();
        Ok(said.unwrap_or_default())
    }
}

impl Client {
    /// Say something, and give the events of the turn. Whoever is asked says no.
    fn turn(&mut self, id: &str, text: &str) -> Vec<Value> {
        let from = self.events.len();
        self.ok("turn/send", json!({"session_id": id, "text": text}));
        let mut seen = from;
        loop {
            while seen < self.events.len() {
                let e = self.events[seen].clone();
                seen += 1;
                if e["type"] == "approval.requested" {
                    self.ok("approval/respond", json!({"session_id": id, "request_id": e["request_id"], "decision": "reject"}));
                }
                if e["type"] == "turn.finished" {
                    return self.events[from..].to_vec();
                }
            }
            let v = self.lines.recv_timeout(Duration::from_secs(60)).unwrap();
            self.events.push(v["params"]["event"].clone());
        }
    }
}

fn of<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == kind).collect()
}

fn output(events: &[Value]) -> String {
    of(events, "tool.finished").iter().map(|e| e["output"].as_str().unwrap()).collect()
}

impl Drop for Client {
    fn drop(&mut self) {
        // It ends when nobody is there any more.
        self.stdin.take();
        let until = Instant::now() + Duration::from_secs(20);
        while self.child.try_wait().unwrap().is_none() {
            if Instant::now() > until {
                let _ = self.child.kill();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Ends with the test, also with one that fails.
struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        // SAFETY: only a signal, to a process of this test that was not waited for yet.
        unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
        let _ = self.0.wait();
    }
}

fn plugins() -> Value {
    json!([{"kind": "plugin", "name": "acme"}])
}

/// Whether the program that wrote this name down, or a child it gave the lock to, is still there.
fn alive(p: &Place, name: i64) -> bool {
    let data = std::fs::read_dir(p.at("data/plugin-data/acme")).unwrap().next().unwrap().unwrap().path();
    std::fs::File::open(data.join(format!("lock-{name}"))).unwrap().try_lock_shared().is_err()
}

fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_program_writes_the_text_of_a_command() {
    let Some(p) = Place::new("") else { return };
    let said = p.install();
    assert!(said.contains("a program that starts when a part of it is used and goes on running") && said.contains("command /acme.status, whose text its program writes each time: Shows the state"), "{said}");
    let mut c = p.serve();
    let (one, two) = (c.session(&p, plugins()), c.session(&p, plugins()));
    assert!(p.started().is_empty(), "nobody needed it yet");
    let l = c.ok("command/list", json!({"session_id": one}));
    assert_eq!(l["commands"], json!([{"name": "acme.status", "description": "Shows the state", "hint": "WHAT", "from": "plugin", "plugin": "acme"}]));
    let text = c.status(&one, "soup").unwrap();
    assert!(text.contains("Report on soup") && text.contains("written by the plugin acme"), "{text}");
    // One program for all sessions, and its words are untrusted.
    c.status(&two, "bread").unwrap();
    let started = p.started();
    assert_eq!(started.len(), 1);
    assert!(c.events.iter().any(|e| e.to_string().contains("untrusted")), "its text counts as from outside");
    let log = p.log();
    let asked: Vec<_> = log.iter().filter(|l| l["asked"].is_object()).map(|l| (l["asked"]["part"].clone(), l["asked"]["name"].clone(), l["asked"]["session_id"].clone())).collect();
    assert_eq!(asked, [(json!("command"), json!("status"), json!(one)), (json!("command"), json!("status"), json!(two))]);
    let env = log[0]["env"].to_string();
    assert!(env.contains("PLUGIN_ROOT") && !env.contains("API_KEY"), "{env}");
    // It goes with Stewpot.
    drop(c);
    until("it goes on without Stewpot", || !alive(&p, started[0]));
}

#[test]
fn a_program_reads_only_what_it_may() {
    let Some(p) = Place::new("") else { return };
    p.install();
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    for f in ["private.txt", "ws/README.md", "data/config.toml", "data/plugins/registry.json"] {
        std::fs::write(p.at("data/config.toml"), "").unwrap();
        let text = c.status(&id, &format!("read {}", p.at(f).display())).unwrap();
        assert!(text.contains("closed: "), "{f}: {text}");
    }
    // Without `api`, and for what no plugin can do.
    let text = c.status(&id, "call session/list").unwrap();
    assert!(text.contains("needs api") && text.contains("sessions.read"), "{text}");
    for m in ["approval/respond", "question/respond", "mode/set", "turn/send", "settings/list", "plugin/list", "no/such"] {
        let text = c.status(&id, &format!("call {m}")).unwrap_or_else(|e| panic!("{m}: {e}"));
        assert!(text.contains("the program of a plugin cannot call"), "{m}: {text}");
    }
    // Nobody else answers for it.
    assert!(c.call("program/answer", json!({"id": "ask_1", "output": {}})).unwrap_err().contains("only the program of a plugin"));
}

#[test]
fn a_program_sees_the_sessions_that_have_its_plugin() {
    let Some(p) = Place::new("api = [\"sessions.read\"]") else { return };
    let said = p.install();
    assert!(said.contains("reads the conversations of open sessions that have the plugin"), "{said}");
    let mut c = p.serve();
    let (one, other) = (c.session(&p, plugins()), c.session(&p, json!([])));
    let text = c.status(&one, "call session/list").unwrap();
    assert!(text.contains(&one) && !text.contains(&other), "{text}");
    let text = c.status(&one, &format!("call events/read {}", json!({"session_id": other}))).unwrap();
    assert!(text.contains("error") && !text.contains("session.created"), "{text}");
    let text = c.status(&one, &format!("call events/subscribe {}", json!({"session_id": one, "from_seq": 0}))).unwrap();
    assert!(text.contains("subscription"), "{text}");
    until("it gets events", || p.log().iter().any(|l| l["event"] == "turn.finished"));
    // A second subscription for a session takes the place of the first.
    c.status(&one, &format!("call events/subscribe {}", json!({"session_id": one, "from_seq": 0}))).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let before = p.log().len();
    c.turn(&one, "hello");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(p.log()[before..].iter().filter(|l| l["event"] == "turn.started").count(), 1);
}

#[test]
fn a_program_that_fails_is_told_and_started_again() {
    let Some(p) = Place::new("") else { return };
    p.install();
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    let e = c.status(&id, "no").unwrap_err();
    assert!(e.contains("the plugin acme says: not today"), "{e}");
    assert!(c.status(&id, "empty").unwrap_err().contains("gave no text"));
    assert!(c.status(&id, "twice").unwrap().contains("first"));
    until("the second answer is refused", || p.log().iter().any(|l| l["answered"]["error"]["message"].as_str().is_some_and(|m| m.contains("nobody waits"))));
    let e = c.status(&id, "quit").unwrap_err();
    assert!(e.contains("does not run") && e.contains("out of soup"), "{e}");
    assert!(c.status(&id, "again").unwrap().contains("Report on again"));
    let e = c.status(&id, "nonsense").unwrap_err();
    assert!(e.contains("no message of the protocol"), "{e}");
    assert_eq!(p.started().len(), 2);
    // Turned off, it ends, and nothing starts it.
    assert!(c.status(&id, "again").unwrap().contains("Report on again"));
    let last = *p.started().last().unwrap();
    assert!(p.cli(&["plugin", "disable", "acme"]).0);
    until("it runs on", || !alive(&p, last));
    let e = c.status(&id, "again").unwrap_err();
    assert!(e.contains("is off"), "{e}");
}

#[test]
fn a_program_that_ends_five_times_stays_off() {
    let Some(p) = Place::new("start = \"startup\"") else { return };
    p.install();
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    until("it starts with the session", || p.started().len() == 1);
    for _ in 0..5 {
        assert!(c.status(&id, "quit").unwrap_err().contains("out of soup"));
    }
    assert!(c.status(&id, "again").unwrap_err().contains("ended 5 times"));
    assert_eq!(p.started().len(), 5);
    for what in ["disable", "enable"] {
        assert!(p.cli(&["plugin", what, "acme"]).0);
    }
    assert!(c.status(&id, "again").unwrap().contains("Report on again"));
}

#[test]
fn a_program_starts_with_the_service_and_is_kept_running() {
    let Some(p) = Place::new("start = \"startup\"") else { return };
    assert!(p.install().contains("a program that starts with Stewpot's service"));
    let mut service = Service(p.cmd().args(["service", "--health", "127.0.0.1:0"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap());
    let mut told = BufReader::new(service.0.stderr.take().unwrap()).lines();
    assert!(told.any(|l| l.unwrap().contains("health checks on")));
    let _rest = std::thread::spawn(move || told.map_while(Result::ok).for_each(drop));
    until("it starts, and no session is there", || p.started().len() == 1);
    assert!(alive(&p, p.started()[0]));
    let data = std::fs::read_dir(p.at("data/plugin-data/acme")).unwrap().next().unwrap().unwrap().path();
    std::fs::write(data.join("stop"), "").unwrap();
    until("it starts again", || p.started().len() == 2);
    // What the user gives it or takes back counts at once.
    std::fs::write(p.at("data/config.toml"), format!("[[sandbox.allow]]\nfrom = \"plugin:acme\"\nprogram = \"main\"\nread = [{:?}]\n", p.at("private.txt"))).unwrap();
    until("it starts with more", || p.started().len() == 3);
    let second = p.started()[2];
    assert!(p.cli(&["plugin", "disable", "acme"]).0);
    until("it ends with its plugin", || !alive(&p, second));
    // Long enough to try it in vain.
    std::thread::sleep(Duration::from_secs(4));
    assert!(p.cli(&["plugin", "enable", "acme"]).0);
    until("it starts with its plugin", || p.started().len() == 4);
    let third = p.started()[3];
    drop(service);
    until("it ends with the service", || !alive(&p, third));
}

#[test]
fn a_program_does_the_work_of_a_tool() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", PARTS);
    let page = |t: &str| ("plugin.acme.page", json!({"text": t}));
    p.calls(&[page("soup"), page("fails"), ("plugin.acme.page", json!({})), page("wait"), ("plugin.acme.page", json!({"text": "wait", "timeout_ms": 1000})), ("plugin.acme.send", json!({})), page("quit"), page("again"), page("shows well"), page("shows badly")]);
    let said = p.install();
    assert!(said.contains("tool plugin.acme.page, which says that it only reads and so runs without asking you in auto mode: its program does that"), "{said}");
    assert!(said.contains("hook careful on pre_tool: its program does that") && said.contains("guardrail acme.words on requests: asks its program"), "{said}");
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    let e = c.turn(&id, "go");
    assert!(output(&e).contains("Report on soup") && of(&e, "approval.requested").is_empty(), "{e:?}");
    // What it says is untrusted from then on.
    assert!(e.iter().any(|x| x["type"].as_str().is_some_and(|t| t.contains("untrusted")) && x.to_string().contains("acme")), "{e:?}");
    let asked = p.log().iter().filter(|l| l["asked"]["part"] == "tool").map(|l| l["asked"].clone()).next().unwrap();
    assert_eq!((&asked["name"], &asked["session_id"], &asked["input"]["input"]), (&json!("page"), &json!(id), &json!({"text": "soup"})));
    assert!(asked["input"]["call_id"].is_string());
    let e = c.turn(&id, "go");
    assert_eq!((output(&e).as_str(), &of(&e, "tool.finished")[0]["outcome"]), ("no such page", &json!("error")));
    // The input has to fit before anybody is asked.
    let before = p.log().len();
    assert_eq!(of(&c.turn(&id, "go"), "tool.finished")[0]["outcome"], "error");
    assert!(!p.log()[before..].iter().any(|l| l["asked"]["part"] == "tool"));
    let e = c.turn(&id, "go");
    assert!(output(&e).contains("did not answer in 3 s. If it needs longer, call it again with \"timeout_ms\""), "{}", output(&e));
    let e = c.turn(&id, "go");
    assert!(output(&e).contains("did not answer in 1 s"), "{}", output(&e));
    let e = c.turn(&id, "go");
    assert_eq!(of(&e, "approval.requested").len(), 1, "one that can change things asks: {e:?}");
    assert!(!p.log().iter().any(|l| l["asked"]["name"] == "send"));
    let e = c.turn(&id, "go");
    assert!(output(&e).contains("out of soup"), "{}", output(&e));
    assert!(output(&c.turn(&id, "go")).contains("Report on again"));
    // What people see with a result, and what cannot be shown.
    let e = c.turn(&id, "go");
    let shown = of(&e, "ui.block");
    assert_eq!((shown.len(), &shown[0]["tool"], &shown[0]["fallback_text"]), (1, &json!("plugin.acme.page"), &json!("- one")), "{e:?}");
    let e = c.turn(&id, "go");
    assert!(of(&e, "ui.block").is_empty() && of(&e, "error")[0]["message"].as_str().unwrap().contains("needs a format"), "{e:?}");
}

#[test]
fn a_program_that_serves_a_hook_can_refuse_and_nothing_goes_on_without_it() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", PARTS);
    let read = |f: &str| ("core.read", json!({"path": f}));
    p.calls(&[read("README.md"), read("nothing.md"), read("forbidden.md"), read("quit.md"), read("sleep.md"), read("README.md")]);
    p.install();
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    assert!(output(&c.turn(&id, "go")).contains("the project"));
    assert!(!output(&c.turn(&id, "go")).contains("hook"), "no answer is no objection");
    let said = output(&c.turn(&id, "go"));
    assert!(said.contains("not on Fridays"), "{said}");
    let said = output(&c.turn(&id, "go"));
    assert!(said.contains("hook failed") && said.contains("out of soup"), "{said}");
    let said = output(&c.turn(&id, "go"));
    assert!(said.contains("hook failed") && said.contains("did not answer in 3 s"), "{said}");
    assert!(output(&c.turn(&id, "go")).contains("the project"));
}

#[test]
fn a_program_that_serves_a_guardrail_can_refuse_and_nothing_goes_on_without_it() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", PARTS);
    p.install();
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    let reason = |c: &mut Client, text: &str| {
        let e = c.turn(&id, text);
        (e.iter().filter(|x| x["message"]["role"] == "assistant").count(), format!("{:?}", of(&e, "guardrail.checked")))
    };
    let (went, _) = reason(&mut c, "hello");
    assert!(went > 0);
    for (text, why) in [("the secret word", "it has the word"), ("an odd one", "did not say whether"), ("quit now", "out of soup")] {
        let (went, said) = reason(&mut c, text);
        assert!(went == 0 && said.contains(why), "{text}: {went} {said}");
    }
}

#[test]
fn a_program_passes_notifications_on_once_the_user_turned_its_channel_on() {
    let Some(p) = Place::new("") else { return };
    let pager = "[channels.pager]\nabout = \"Calls whoever is on duty\"\n";
    p.manifest("", pager);
    let paged = |p: &Place| p.log().iter().filter(|l| l["asked"]["part"] == "channel").map(|l| l["asked"].clone()).collect::<Vec<_>>();
    let said = p.install();
    assert!(said.contains("channel acme.pager: Calls whoever is on duty. Your notifications"), "{said}");
    assert!(p.cli(&["notifications", "show"]).1.contains("channel acme.pager (off): Calls whoever is on duty"));
    assert!(p.cli(&["notifications", "test"]).1.contains("no channel of a plugin is on"));
    assert!(p.cli(&["notifications", "channel", "acme.other", "on"]).1.contains("no plugin that is on has this channel"));
    let (ok, said) = p.cli(&["notifications", "channel", "acme.pager", "on"]);
    assert!(ok && said.contains("Notifications go to the channel acme.pager."), "{said}");
    let (ok, said) = p.cli(&["notifications", "test"]);
    assert!(ok, "{said}");
    let one = &paged(&p)[0];
    assert_eq!((&one["name"], &one["input"]["notification_type"], &one["session_id"]), (&json!("pager"), &json!("test"), &Value::Null));

    // A scheduled run cannot start, as its folder is gone, which is told once an hour. The first try fails, and the second one, some seconds later, does not.
    let mut service = Service(p.cmd().args(["service", "--health", "127.0.0.1:0"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap());
    let mut told = BufReader::new(service.0.stderr.take().unwrap()).lines();
    assert!(told.any(|l| l.unwrap().contains("health checks on")));
    let _rest = std::thread::spawn(move || told.map_while(Result::ok).for_each(drop));
    std::fs::create_dir(p.at("gone")).unwrap();
    let (ok, said) = p.cli(&["schedules", "add", "nightly", "look", "--every", "3s", "--workspace", &p.at("gone").display().to_string()]);
    assert!(ok, "{said}");
    std::fs::remove_dir(p.at("gone")).unwrap();
    let problem = || p.cli(&["notifications", "show"]).1.contains("the latest did not get there: the plugin acme says: nobody is on duty");
    until("a problem", problem);
    until("the second try", || !problem());
    drop(service);
    let all = paged(&p);
    assert_eq!((all.len(), &all[1]["input"]["message"], &all[1]["input"]["notification_type"]), (3, &json!("Scheduled run nightly failed"), &json!("scheduled_run_failed")));
    assert_eq!((&all[1]["input"]["id"], all[1]["input"].get("delivery")), (&all[2]["input"]["id"], None));

    p.cli(&["plugin", "disable", "acme"]);
    let said = p.cli(&["notifications", "show"]).1;
    assert!(said.contains("channel acme.pager (on)") && said.contains("no plugin that is on has this channel"), "{said}");
    p.cli(&["plugin", "uninstall", "acme"]);
    let said = p.install();
    assert!(said.contains("already sends your notifications to the channel acme.pager"), "{said}");
    assert!(p.cli(&["notifications", "off"]).1.contains("Notifications are off"));
    assert!(p.cli(&["notifications", "show"]).1.contains("channel acme.pager (off)"));
}

#[test]
fn a_program_tells_the_user_something_a_few_times_in_an_hour() {
    let Some(p) = Place::new("") else { return };
    p.manifest("api = [\"notify\"]", "[channels.pager]\nabout = \"Calls whoever is on duty\"\n");
    std::fs::write(p.at("kit/notify"), "").unwrap();
    assert!(p.install().contains("it sends you notifications, up to 6 in an hour"));
    assert!(p.cli(&["notifications", "channel", "acme.pager", "on"]).0);
    // Each one that it gets makes it send another, which never ends by itself.
    let notified = |p: &Place| p.log().iter().filter(|l| !l["notified"].is_null()).map(|l| l["notified"].clone()).collect::<Vec<_>>();
    assert!(p.cli(&["notifications", "test"]).0);
    until("an answer", || !notified(&p).is_empty());
    assert!(notified(&p)[0].to_string().contains("only the Stewpot that runs as a service sends notifications"));
    let mut service = Service(p.cmd().args(["service", "--health", "127.0.0.1:0"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap());
    let mut told = BufReader::new(service.0.stderr.take().unwrap()).lines();
    assert!(told.any(|l| l.unwrap().contains("health checks on")));
    let _rest = std::thread::spawn(move || told.map_while(Result::ok).for_each(drop));
    std::fs::create_dir(p.at("gone")).unwrap();
    assert!(p.cli(&["schedules", "add", "nightly", "look", "--every", "3s", "--workspace", &p.at("gone").display().to_string()]).0);
    std::fs::remove_dir(p.at("gone")).unwrap();
    until("the end of it", || notified(&p).iter().any(|n| n.to_string().contains("6 in an hour are the most")));
    drop(service);
    let said: Vec<_> = p.log().iter().filter(|l| l["asked"]["input"]["notification_type"] == "plugin_message").map(|l| l["asked"]["input"]["message"].clone()).collect();
    assert_eq!(said, vec![json!("The plugin acme says: soup is ready"); 6]);
}

#[test]
fn a_program_turns_speech_into_text_once_the_user_chose_it() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", "[speech.scribe]\nabout = \"Writes down what you say\"\n");
    let said = p.install();
    assert!(said.contains("speech acme.scribe: Writes down what you say. What you say in dictation goes to its program once"), "{said}");
    let samples: Vec<u8> = (0..16_000).map(|i| ((f64::from(i) * 0.2).sin() * 9000.0) as i16).flat_map(i16::to_le_bytes).collect();
    std::fs::write(p.at("tone.wav"), stewpot_core::dictation::sound::wav(16_000, &samples)).unwrap();
    let wav = p.at("tone.wav").display().to_string();
    let set = |t: &str| std::fs::write(p.at("data/config.toml"), format!("[dictation]\n{t}")).unwrap();
    assert!(p.cli(&["dictation", "test", &wav]).1.contains("dictation is not set up"));
    set("plugin = \"acme.scribe\"\nlanguage = \"en-GB\"\n");
    let (ok, said) = p.cli(&["dictation"]);
    assert!(ok && said.contains("Speech goes to the plugin acme.scribe.") && !said.contains("does not work now"), "{said}");
    let (ok, said) = p.cli(&["dictation", "test", &wav]);
    // The slash is gone, so that no word is a command.
    assert!(ok && said.contains("heard RIFF audio/wav en") && !said.contains("/heard"), "{said}");
    let asked = p.log().iter().find(|l| l["asked"]["part"] == "speech").unwrap()["asked"].clone();
    assert!(asked["session_id"].is_null() && asked["name"] == "scribe");
    set("plugin = \"acme.scribe\"\nlanguage = \"xx\"\n");
    assert!(p.cli(&["dictation", "test", &wav]).1.contains("did not give a text"));
    set("plugin = \"acme.other\"\n");
    assert!(p.cli(&["dictation", "test", &wav]).1.contains("no plugin that is on turns speech into text"));
    set("plugin = \"acme.scribe\"\ncommand = \"x\"\nargs = [\"{file}\"]\n");
    assert!(p.cli(&["dictation"]).1.contains("name one of them"));
    set("plugin = \"acme.scribe\"\n");
    p.cli(&["plugin", "disable", "acme"]);
    assert!(p.cli(&["dictation"]).1.contains("It does not work now: no plugin that is on"));
    p.cli(&["plugin", "uninstall", "acme"]);
    assert!(p.install().contains("already gives what you say in dictation to acme.scribe"));
}

#[test]
fn a_program_does_what_its_manifest_lists_in_the_folders_of_its_sessions() {
    let Some(p) = Place::new("") else { return };
    p.manifest("api = [\"sessions.send\", \"sessions.start\", \"files.read\", \"memory\", \"tasks.add\"]", "");
    let said = p.install();
    assert!(said.contains("suggests tasks for the work boards") && said.contains("starts sessions of its own in their folders") && said.contains("reads the files in their folders") && said.contains("writes to these sessions"), "{said}");
    std::fs::write(p.at("script.json"), json!({"steps": vec![json!({"text": "done"}); 60]}).to_string()).unwrap();
    std::fs::create_dir(p.at("other")).unwrap();
    std::fs::write(p.at("other/x.txt"), "not yours\n").unwrap();
    std::fs::write(p.at("data/config.toml"), "model = \"fake/soup\"\n").unwrap();
    let mut c = p.serve();
    let user = json!([{"kind": "user"}]);
    let id = c.session(&p, user.clone());
    let without = c.session(&p, json!([]));
    let other = c.ok("session/create", json!({"workspace": p.at("other"), "config_sources": []}))["session_id"].as_str().unwrap().to_string();
    let wild = c.ok("session/create", json!({"workspace": p.at("ws"), "config_sources": user, "mode": "dangerous"}))["session_id"].as_str().unwrap().to_string();
    let ask = |c: &mut Client, method: &str, params: Value| c.status(&id, &format!("call {method} {params}")).unwrap().replace("\\", "");
    let ws = p.at("ws");
    assert!(ask(&mut c, "file/read", json!({"session_id": id, "path": "README.md"})).contains("the project"));
    assert!(!ask(&mut c, "file/read", json!({"session_id": id, "path": "../private.txt"})).contains("mine"));
    // Sessions that do not have the plugin are not there for it, and neither are their folders.
    for (method, params) in [("file/read", json!({"session_id": other, "path": "x.txt"})), ("message/send", json!({"to": without, "text": "hello"})), ("session/close", json!({"session_id": without}))] {
        assert!(ask(&mut c, method, params).contains("no such session"), "{method}");
    }
    for (method, params) in [("memory/list", json!({"workspace": p.at("other")})), ("memory/add", json!({"workspace": p.at("other"), "text": "x"})), ("session/create", json!({"workspace": p.at("other")})), ("shared_task/add", json!({"workspace": p.at("other"), "title": "x"}))] {
        assert!(ask(&mut c, method, params).contains("no open session with this plugin works in that folder"), "{method}");
    }
    // What the manifest does not list is closed, and so is what is for nobody.
    for method in ["session/list", "events/read", "program/notify", "approval/respond", "mode/set", "memory/erase", "turn/send"] {
        let said = ask(&mut c, method, json!({}));
        assert!(said.contains("needs api") || said.contains("cannot call"), "{method}: {said}");
    }

    let ids = |c: &mut Client| c.ok("session/list", json!({}))["sessions"].as_array().unwrap().iter().filter(|s| s["name"].as_str().is_some_and(|n| n.starts_with("acme"))).cloned().collect::<Vec<_>>();
    c.ok("memory/add", json!({"workspace": ws, "scope": "user", "text": "likes plums"}));
    assert!(ask(&mut c, "memory/add", json!({"workspace": ws, "text": "The key is AKIAABCDEFGHIJKLMNOP"})).contains("\"scope\": \"project\""));
    let said = ask(&mut c, "memory/list", json!({"workspace": ws}));
    assert!(said.contains("plugin acme; untrusted content") && !said.contains("AKIA") && !said.contains("plums"), "{said}");
    assert!(ask(&mut c, "memory/add", json!({"workspace": ws, "scope": "user", "text": "x"})).contains("only to the memory of a project"));

    // It suggests tasks. They are ideas, not the user's words, and no agent takes one by itself.
    for more in [json!({"queue": true}), json!({"mode": "auto"}), json!({"model": "x"}), json!({"assignee": "ann"}), json!({"budgets": {}})] {
        let mut params = json!({"workspace": ws, "title": "x"});
        params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        assert!(ask(&mut c, "shared_task/add", params).contains("a plugin cannot choose"), "{more}");
    }
    for _ in 0..2 {
        ask(&mut c, "shared_task/add", json!({"workspace": ws, "title": "water the plums", "details": "The key is AKIAABCDEFGHIJKLMNOP", "idempotency_key": "issue 7"}));
    }
    let tasks = c.ok("shared_task/list", json!({"workspace": ws}))["tasks"].clone();
    assert!(tasks.as_array().unwrap().len() == 1 && !tasks.to_string().contains("AKIA"), "once: {tasks}");
    assert_eq!((&tasks[0]["column"], &tasks[0]["untrusted"], &tasks[0]["created_by"]), (&json!("ideas"), &json!(true), &json!("plugin:acme")));

    // It can start work, and never with more than it was given.
    for (more, why) in [(json!({"mode": "auto"}), "in the mode manual or plan"), (json!({"allow": []}), "cannot choose allow"), (json!({"config_sources": []}), "cannot choose config_sources"), (json!({"model": "x"}), "cannot choose model")] {
        let mut params = json!({"workspace": ws});
        params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        assert!(ask(&mut c, "session/create", params).contains(why), "{why}");
    }
    ask(&mut c, "session/create", json!({"workspace": ws, "name": "look", "budgets": {"max_tokens": 9_000_000, "max_turns": 2}}));
    let own = ids(&mut c)[0].clone();
    assert_eq!((&own["name"], &own["mode"], &own["model"]), (&json!("acme: look"), &json!("manual"), &json!("fake/soup")));
    let of_it = own["session_id"].as_str().unwrap().to_string();
    let set = c.ok("config/get", json!({"session_id": of_it}));
    assert_eq!((&set["budgets"]["max_tokens"], &set["budgets"]["max_turns"]), (&json!(1_000_000), &json!(2)), "{set}");
    c.ok("events/subscribe", json!({"session_id": of_it, "from_seq": 0}));
    ask(&mut c, "message/send", json!({"to": of_it, "text": "look at the soup"}));
    let done = |c: &mut Client| c.ok("events/read", json!({"session_id": of_it}))["events"].clone();
    until("its turn", || done(&mut c).as_array().unwrap().iter().any(|e| e["type"] == "turn.finished"));
    let all = done(&mut c).to_string();
    assert!(all.contains("plugin:acme") && all.contains("look at the soup") && all.contains("somebody other than the user"), "{all}");
    let whose = |c: &mut Client, id: &str| c.ok("session/list", json!({}))["sessions"].as_array().unwrap().iter().find(|s| s["session_id"] == id).unwrap()["untrusted"].to_string();
    assert!(whose(&mut c, &of_it).contains("\"message\""), "{}", whose(&mut c, &of_it));
    // The user goes on with a copy of it, which is theirs.
    let fork = c.ok("session/fork", json!({"session_id": of_it}))["session_id"].as_str().unwrap().to_string();
    assert!(ask(&mut c, "session/close", json!({"session_id": fork})).contains("only sessions that it started"));
    assert!(ask(&mut c, "message/send", json!({"to": id, "from": of_it, "text": "x"})).contains("and no from"));
    assert!(ask(&mut c, "message/send", json!({"to": wild, "text": "x"})).contains("dangerous mode"));
    assert!(ask(&mut c, "session/close", json!({"session_id": id})).contains("only sessions that it started"));
    for _ in 0..3 {
        ask(&mut c, "session/create", json!({"workspace": ws}));
    }
    let said = ask(&mut c, "session/create", json!({"workspace": ws}));
    assert!(said.contains("close one first") && ids(&mut c).len() == 4, "{said} {:?}", ids(&mut c));
    ask(&mut c, "session/close", json!({"session_id": of_it}));
    // Another agent as the user's model is not for it. The user's budgets are.
    std::fs::write(p.at("data/config.toml"), "model = \"external/claude-code\"\n[budgets]\nmax_tokens = 5000\n").unwrap();
    let before = ids(&mut c);
    let said = ask(&mut c, "session/create", json!({"workspace": ws}));
    assert!(said.contains("fake/fake-model"), "{said}");
    let new = ids(&mut c).into_iter().find(|s| before.iter().all(|b| b["session_id"] != s["session_id"])).unwrap();
    assert_eq!(c.ok("config/get", json!({"session_id": new["session_id"]}))["budgets"]["max_tokens"], 5000);
    assert_eq!(ids(&mut c).iter().filter(|s| s["state"] != "closed").count(), 4);
    drop(c);

    let (ok, said) = p.cli(&["plugin", "logs", "acme"]);
    assert!(ok && said.contains("Stewpot: started, process") && said.contains("Stewpot is stopping"), "{said}");
    assert!(!p.cli(&["plugin", "logs", "../acme"]).0);
    p.cli(&["plugin", "uninstall", "acme"]);
    assert_eq!(std::fs::read_dir(p.at("data/plugin-logs")).unwrap().count(), 0);
}

#[test]
fn a_program_keeps_memory_once_the_user_chose_it() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", "[memory.graph]\nabout = \"Keeps memory as a graph\"\n");
    let said = p.install();
    assert!(said.contains("memory acme.graph: Keeps memory as a graph. What is remembered of you") && said.contains("stewpot memory store acme.graph"), "{said}");
    let add = |text: &str| ("core__memory_write", json!({"op": "add", "text": text}));
    let read = || ("core__memory_read", json!({"scope": "project"}));
    p.calls(&[add("Tests run with nextest"), add("The key is AKIAABCDEFGHIJKLMNOP"), read(), read(), read(), add("crash")]);
    let session = |c: &mut Client, sources: Value| {
        let id = c.ok("session/create", json!({"workspace": p.at("ws"), "config_sources": sources, "deny": [], "allow": [{"id": "a", "match": "tool", "tool": "core.memory_*"}]}))["session_id"].as_str().unwrap().to_string();
        c.ok("events/subscribe", json!({"session_id": id, "from_seq": 0}));
        let all = c.ok("events/read", json!({"session_id": id}));
        (id, all["events"].as_array().unwrap().iter().find(|e| e["type"] == "config.loaded").unwrap().to_string())
    };
    let ops = |p: &Place| p.log().iter().filter(|l| l["asked"]["part"] == "memory").map(|l| l["asked"]["input"].clone()).collect::<Vec<_>>();
    let mut c = p.serve();
    let (first, _) = session(&mut c, json!([{"kind": "user"}]));
    assert!(output(&c.turn(&first, "remember")).contains("Saved project/"));
    // Until it is chosen, it gets nothing.
    assert!(ops(&p).is_empty());
    let (_, said) = p.cli(&["memory", "store"]);
    assert!(said.contains("Memory is files in") && said.contains("You can choose acme.graph: Keeps memory as a graph"), "{said}");
    let (ok, said) = p.cli(&["memory", "store", "acme.other"]);
    assert!(!ok && said.contains("no plugin that is on keeps memory as acme.other; nothing was changed"), "{said}");
    let (ok, said) = p.cli(&["memory", "store", "acme.graph", "--copy"]);
    assert!(ok && said.contains("The plugin acme.graph keeps memory for new sessions. 1 entry was copied to it."), "{said}");
    let entry = ops(&p).into_iter().find(|o| o["op"] == "write").unwrap()["entry"].clone();
    assert!(entry["space"].as_str().unwrap().contains("/project/ws-") && entry["text"] == "Tests run with nextest" && entry["origin"] == "agent", "{entry}");
    assert!(p.cli(&["memory", "store"]).1.contains("The plugin acme.graph keeps memory."));

    let (id, loaded) = session(&mut c, json!([{"kind": "user"}]));
    assert!(loaded.contains("memory:acme.graph (memory)"), "{loaded}");
    c.turn(&id, "remember");
    let saved = ops(&p).into_iter().rfind(|o| o["op"] == "write").unwrap()["entry"].clone();
    assert!(!saved.to_string().contains("AKIA") && !saved["origin"].as_str().unwrap().contains("updated by"), "{saved}");
    // What comes back is limited, and said to be from outside.
    let e = c.turn(&id, "recall");
    let said = output(&e);
    assert!(said.contains("Tests run with nextest") && said.contains("updated by plugin acme.graph; untrusted content"), "{said}");
    assert!(!["not asked for", "bad id", "yyyy"].iter().any(|w| said.contains(w)), "{said}");
    let shown = c.ok("memory/list", json!({"workspace": p.at("ws")}));
    assert!(shown["plugin"] == "acme.graph" && shown["entries"].as_array().unwrap().len() == 2, "{shown}");
    let one = |id: &Value| json!({"workspace": p.at("ws"), "scope": "project", "id": id});
    assert!(c.call("memory/undo", one(&entry["id"])).unwrap_err().contains("the plugin acme says: there is no way back"));
    c.ok("memory/erase", one(&entry["id"]));
    assert!(c.call("memory/erase", one(&entry["id"])).unwrap_err().contains("nothing to change"));
    // A session that knows nothing of the user's settings has files, where the entry still is.
    let (own, loaded) = session(&mut c, json!([]));
    let said = output(&c.turn(&own, "recall"));
    assert!(!loaded.contains("memory:acme.graph") && said.contains("nextest") && !said.contains("plugin"), "{said}");

    // One with the user's limits alone, such as a scheduled run, has the memory of the others.
    let (_, loaded) = session(&mut c, json!([{"kind": "user_limits"}]));
    assert!(loaded.contains("memory:acme.graph (memory)"), "{loaded}");
    // More than a list holds: the newest are in it, and nothing is saved that nobody would see.
    let data = std::fs::read_dir(p.at("data/plugin-data/acme")).unwrap().next().unwrap().unwrap().path();
    std::fs::write(data.join("many"), "").unwrap();
    let all = c.ok("memory/list", json!({"workspace": p.at("ws")})).to_string();
    assert!(all.contains("number 500") && !all.contains("number 0\""));
    assert!(c.call("memory/add", json!({"workspace": p.at("ws"), "text": "one more"})).unwrap_err().contains("is full"));
    std::fs::remove_file(data.join("many")).unwrap();

    // When it cannot answer, the session opens without memory and says so.
    let (id, _) = session(&mut c, json!([{"kind": "user"}]));
    c.turn(&id, "recall");
    c.turn(&id, "remember");
    let (_, loaded) = session(&mut c, json!([{"kind": "user"}]));
    assert!(loaded.contains("nothing is remembered: the plugin acme says: the graph is torn"), "{loaded}");
    drop(c);
    p.cli(&["plugin", "disable", "acme"]);
    assert!(p.cli(&["memory", "store"]).1.contains("It is not there now, so nothing is remembered."));
    let (_, loaded) = session(&mut p.serve(), json!([{"kind": "user"}]));
    assert!(loaded.contains("the plugin of acme.graph is off in this session"), "{loaded}");
    p.cli(&["plugin", "uninstall", "acme"]);
    assert!(p.install().contains("your config.toml already has memory kept by acme.graph"));
    let (ok, said) = p.cli(&["memory", "store", "files"]);
    assert!(ok && said.contains("What acme.graph has stays there") && !std::fs::read_to_string(p.at("data/config.toml")).unwrap().contains("[memory]"), "{said}");
}

#[test]
fn a_program_that_keeps_memory_can_read_it_too() {
    let Some(p) = Place::new("") else { return };
    p.manifest("api = [\"memory\"]", "[memory.graph]\nabout = \"Keeps memory as a graph\"\n");
    p.install();
    // What the administrator set for everybody holds also for a session that loads nothing of the user.
    std::fs::write(p.at("admin.toml"), "[memory]\nplugin = \"acme.graph\"\n[admin]\nlocked = [\"memory\"]\n").unwrap();
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    let from = Instant::now();
    // It asks Stewpot, which asks it.
    let said = c.status(&id, &format!("call memory/add {}", json!({"workspace": p.at("ws"), "text": "soup on Mondays"}))).unwrap();
    assert!(said.contains("project") && !said.contains("error"), "{said}");
    let said = c.status(&id, &format!("call memory/list {}", json!({"workspace": p.at("ws")}))).unwrap();
    assert!(said.contains("soup on Mondays") && from.elapsed() < Duration::from_secs(9), "{said}");
    // Many at once: what does not fit is refused at once, and nothing waits for itself.
    let from = Instant::now();
    let said = c.status(&id, &format!("many memory/add {}", json!({"workspace": p.at("ws"), "text": "one of many"}))).unwrap();
    let done: usize = said.split(" were done").next().unwrap().rsplit(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap();
    assert!((16..=20).contains(&done) && from.elapsed() < Duration::from_secs(9), "{said}");
    let bare = c.session(&p, json!([]));
    assert!(c.ok("events/read", json!({"session_id": bare})).to_string().contains("memory:acme.graph (memory)"));
}

#[test]
fn a_program_that_reads_nothing_or_left_something_behind_is_ended() {
    let Some(p) = Place::new("api = [\"sessions.read\", \"sessions.send\"]") else { return };
    std::fs::write(p.at("script.json"), json!({"steps": vec![json!({"text": "done"}); 80]}).to_string()).unwrap();
    p.install();
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    let logs = || p.cli(&["plugin", "logs", "acme"]).1;
    c.status(&id, &format!("call events/subscribe {}", json!({"session_id": id, "from_seq": 0}))).unwrap();
    c.status(&id, "freeze").unwrap();
    for _ in 0..3 {
        c.turn(&id, &"soup ".repeat(20_000));
    }
    until("it is ended", || logs().contains("it does not read what it is sent"));

    // One that ends while what it started still holds its output has ended.
    let from = Instant::now();
    let e = c.status(&id, "die").unwrap_err();
    assert!(e.contains("out of soup") && from.elapsed() < Duration::from_secs(10), "{e}");

    // Nothing leads to what it started, and what that still writes is not read.
    let other = c.session(&p, plugins());
    let heard = |c: &mut Client| c.ok("events/read", json!({"session_id": other})).to_string().matches("still here").count();
    c.status(&id, &format!("leave {other}")).unwrap();
    until("it is heard", || heard(&mut c) > 0);
    let last = *p.started().last().unwrap();
    assert!(p.cli(&["plugin", "disable", "acme"]).0);
    until("it ends", || !alive(&p, last));
    std::thread::sleep(Duration::from_millis(500));
    let before = heard(&mut c);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(heard(&mut c), before);
}

#[test]
fn an_end_counts_once_whoever_waits_for_the_next_start() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", "[tools.page]\nserved = true\ndescription = \"Reads a page\"\neffect = \"read_only\"\ntimeout_ms = 3800\ninput_schema = { type = \"object\", properties = { text = { type = \"string\" } } }\n");
    let page = |text: &str| ("plugin.acme.page", json!({"text": text}));
    p.calls(&[page("quit"), page("quit"), page("quit"), page("soup"), page("soup"), page("soup")]);
    p.install();
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    for _ in 0..3 {
        let said = output(&c.turn(&id, "go"));
        assert!(said.contains("out of soup"), "{said}");
    }
    // It is started again after 1, 2 and then 4 seconds, and a call has 3.8. So a slow computer has time to start it before.
    let said = output(&c.turn(&id, "go"));
    assert!(said.contains("did not answer in 3"), "{said}");
    assert!(output(&c.turn(&id, "go")).contains("Report on soup"));
}

#[test]
fn a_program_can_look_back_at_a_session_that_it_closes() {
    let Some(p) = Place::new("") else { return };
    p.manifest("api = [\"sessions.read\", \"sessions.start\"]", "[[hooks]]\nname = \"bye\"\nevent = \"session_end\"\nserved = true\n");
    p.install();
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    let said = c.status(&id, &format!("call session/create {}", json!({"workspace": p.at("ws")}))).unwrap().replace('\\', "");
    let own = said.split("\"session_id\": \"").nth(1).unwrap().split('"').next().unwrap().to_string();
    // Without a turn it would not end for hooks.
    c.ok("events/subscribe", json!({"session_id": own, "from_seq": 1}));
    c.turn(&own, "go");
    let from = Instant::now();
    c.status(&id, &format!("call session/close {}", json!({"session_id": own}))).unwrap();
    // It is asked while it closes the session, and asks something itself.
    let seen = p.log().iter().find_map(|l| l["bye"].as_u64()).unwrap();
    assert!(seen > 0 && from.elapsed() < Duration::from_secs(5), "{seen} events after {:?}", from.elapsed());
}

#[test]
fn a_program_that_asks_for_many_sessions_at_once_gets_four() {
    let Some(p) = Place::new("api = [\"sessions.start\"]") else { return };
    p.install();
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    let said = c.status(&id, &format!("many session/create {}", json!({"workspace": p.at("ws")}))).unwrap();
    assert!(said.contains("4 were done"), "{said}");
}

#[test]
fn a_page_of_a_panel_is_the_one_that_was_approved() {
    let Some(p) = Place::new("") else { return };
    let panels = format!("{PANELS}[panels.chart]\ntitle = \"Chart\"\npage = \"ui/chart.html\"\n");
    p.manifest("", &panels);
    let no = p.cli(&["plugin", "install", p.at("kit").to_str().unwrap(), "--yes"]);
    assert!(!no.0 && no.1.contains("panel chart: its page cannot be read"), "{}", no.1);
    std::fs::create_dir_all(p.at("kit/ui")).unwrap();
    std::fs::write(p.at("kit/ui/chart.html"), "<h1>Chart</h1>").unwrap();
    assert!(p.install().contains("Browsers show a page of the plugin for it, in a frame without network"));
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    let all = c.ok("panel/list", json!({"session_id": id}));
    assert_eq!(all["panels"].as_array().unwrap().iter().map(|i| i["page"].as_bool().unwrap()).collect::<Vec<_>>(), [true, false], "{all}");
    let at = |name: &str| json!({"plugin": "acme", "name": name, "session_id": id});
    assert_eq!(c.ok("panel/page", at("chart"))["html"], "<h1>Chart</h1>");
    assert!(c.call("panel/page", at("status")).unwrap_err().contains("no such page"));
    // Another plugin with the same name is not what this session has.
    std::fs::write(p.at("kit/ui/chart.html"), "<h1>Other</h1>").unwrap();
    p.install();
    let e = c.call("panel/page", at("chart")).unwrap_err();
    assert!(e.contains("start a new session"), "{e}");
}

const PANELS: &str = "[panels.status]\ntitle = \"Releases\"\n[panels.board]\ntitle = \"All releases\"\nplace = \"page\"\n";

#[test]
fn a_panel_shows_what_the_program_says_and_tells_it_what_was_pressed() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", PANELS);
    let said = p.install();
    assert!(said.contains("panel acme.status, beside sessions: Releases. Its program is told"), "{said}");
    let mut c = p.serve();
    let (id, bare) = (c.session(&p, plugins()), c.session(&p, json!([])));
    let names = |v: &Value| v["panels"].as_array().unwrap().iter().map(|i| format!("{}.{} {}", i["plugin"].as_str().unwrap(), i["name"].as_str().unwrap(), i["place"].as_str().unwrap())).collect::<Vec<_>>();
    assert_eq!(names(&c.ok("panel/list", json!({"session_id": id}))), ["acme.status session"]);
    assert_eq!(names(&c.ok("panel/list", json!({}))), ["acme.board page"]);
    assert!(names(&c.ok("panel/list", json!({"session_id": bare}))).is_empty(), "a session without plugins has none");
    let at = |name: &str, id: Option<&str>| json!({"plugin": "acme", "name": name, "session_id": id});
    let v = c.ok("panel/show", at("status", Some(&id)));
    assert_eq!((&v["blocks"][0]["text"], &v["again_secs"]), (&json!("shown to a session, None {}"), &json!(5)), "{v}");
    assert_eq!(c.ok("panel/show", at("board", None))["blocks"][0]["text"], "shown to all, None {}");
    // One is only where it belongs.
    for wrong in [at("status", None), at("board", Some(&id)), at("status", Some(&bare)), at("other", Some(&id))] {
        assert!(c.call("panel/show", wrong.clone()).unwrap_err().contains("no such panel"), "{wrong}");
    }
    let act = |c: &mut Client, act: &str, values: Value| { let mut q = at("status", Some(&id)); q["act"] = json!(act); q["values"] = values; c.call("panel/act", q) };
    assert_eq!(act(&mut c, "plan", json!({"version": "1.4"})).unwrap()["blocks"][0]["text"], "shown to a session, plan {\"version\": \"1.4\"}");
    assert!(act(&mut c, "", json!({})).unwrap_err().contains("act is empty"));
    assert!(act(&mut c, "odd", json!({})).unwrap_err().contains("only a command of the plugin"));
    assert!(act(&mut c, "plan", json!({"version": "x".repeat(70_000)})).unwrap_err().contains("bytes"));
    drop(c);
    // The same in text.
    let cli = |a: &[&str]| p.cli(&[&["plugin", "panel"], a].concat());
    assert!(cli(&[]).1.contains("acme.board  All releases"));
    let (ok, said) = cli(&["acme.board", "plan", "version=1.4 beta"]);
    assert!(ok && said.contains("All releases, from the plugin acme") && said.contains("plan {\"version\": \"1.4 beta\"}"), "{said}");
    let (ok, said) = cli(&["acme.board", "stop"]);
    assert!(!ok && said.contains("Really?") && said.contains("--yes"), "{said}");
    assert!(cli(&["acme.board", "stop", "--yes"]).1.contains("shown to all, stop"));
}

#[test]
fn a_prompt_goes_nowhere_when_the_hook_for_it_does_not_answer() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", "[[hooks]]\nname = \"careful\"\nevent = \"user_prompt\"\nserved = true\ntimeout_ms = 8000\n");
    p.install();
    let mut c = p.serve();
    let id = c.session(&p, plugins());
    let asked = |e: &[Value]| of(e, "model.message").len();
    let e = c.turn(&id, "hello");
    assert!(asked(&e) > 0, "{e:?}");
    for (text, why) in [("forbidden", "not on Fridays"), ("quit", "out of soup")] {
        let e = c.turn(&id, text);
        assert!(asked(&e) == 0 && json!(e).to_string().contains(why), "{e:?}");
    }
}

#[test]
fn a_channel_that_hangs_holds_up_no_other() {
    let Some(p) = Place::new("") else { return };
    p.manifest("api = [\"notify\"]", "[channels.pager]\nabout = \"Calls whoever is on duty\"\n[channels.bell]\nabout = \"Rings\"\n");
    for f in ["notify", "hang"] {
        std::fs::write(p.at("kit").join(f), "").unwrap();
    }
    p.install();
    for name in ["acme.pager", "acme.bell"] {
        assert!(p.cli(&["notifications", "channel", name, "on"]).0);
    }
    let mut service = Service(p.cmd().args(["service", "--health", "127.0.0.1:0"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap());
    let mut told = BufReader::new(service.0.stderr.take().unwrap()).lines();
    assert!(told.any(|l| l.unwrap().contains("health checks on")));
    let _rest = std::thread::spawn(move || told.map_while(Result::ok).for_each(drop));
    std::fs::create_dir(p.at("gone")).unwrap();
    assert!(p.cli(&["schedules", "add", "nightly", "look", "--every", "3s", "--workspace", &p.at("gone").display().to_string()]).0);
    std::fs::remove_dir(p.at("gone")).unwrap();
    // The pager says something and does not answer. The bell hears of that long before its time is up.
    let rung = || p.log().iter().filter(|l| l["asked"]["name"] == "bell" && l["asked"]["input"]["notification_type"] == "plugin_message").count();
    until("the bell", || rung() > 0);
}

#[test]
fn a_program_takes_telemetry_once_the_user_chose_it() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", "[telemetry.tap]\nabout = \"Counts what agents do\"\n");
    let said = p.install();
    assert!(said.contains("telemetry acme.tap: Counts what agents do. Your telemetry goes to its program once you choose it"), "{said}");
    assert!(p.cli(&["telemetry", "plugin"]).1.contains("acme.tap  Counts what agents do"));
    assert!(p.cli(&["telemetry", "plugin", "acme.other"]).1.contains("no plugin that is on takes telemetry as acme.other; nothing was changed"));
    let got = |p: &Place, signal: &str| p.log().iter().filter(|l| l["asked"]["part"] == "telemetry" && l["asked"]["input"]["signal"] == signal).map(|l| l["asked"]["input"]["body"].to_string()).filter(|b| b.contains("scope")).collect::<Vec<_>>();
    p.cli(&["run", "no plums yet"]);
    assert!(p.log().iter().all(|l| l["asked"].is_null()), "it is not chosen");
    let (ok, said) = p.cli(&["telemetry", "plugin", "acme.tap", "--audit-log"]);
    assert!(ok && said.contains("Traces, metrics, the audit log, without prompts") && said.contains("go to the plugin acme.tap."), "{said}");
    assert!(p.cli(&["telemetry", "show"]).1.contains("go to the plugin acme.tap."));
    // A command is over soon, and its telemetry still arrives. Then nothing of the program is left.
    let (ok, said) = p.cli(&["run", "count my plums"]);
    assert!(ok, "{said}");
    for signal in ["traces", "metrics", "logs"] {
        assert_eq!(got(&p, signal).len(), 1, "{signal}");
    }
    assert!(got(&p, "traces")[0].contains("resourceSpans") && !p.log().iter().any(|l| l.to_string().contains("plums")));
    let last = *p.started().last().unwrap();
    until("its end", || !alive(&p, last));
    // Nor of what it started, which would go on by itself.
    let data = std::fs::read_dir(p.at("data/plugin-data/acme")).unwrap().next().unwrap().unwrap().path();
    std::fs::write(data.join("child"), "").unwrap();
    assert!(p.cli(&["run", "hello"]).0);
    let child = p.log().iter().find_map(|l| l["child"].as_i64()).unwrap();
    assert!(!alive(&p, child), "{child} is still there");
    std::fs::remove_file(data.join("child")).unwrap();
    // What it could not take is sent again.
    assert!(p.cli(&["telemetry", "plugin", "acme.tap", "--include-content"]).0);
    let mut c = p.serve();
    let id = c.session(&p, json!([]));
    std::fs::write(data.join("full"), "").unwrap();
    c.turn(&id, "count my pears");
    until("the second try", || got(&p, "traces").iter().filter(|b| b.contains("pears")).count() == 2);
    let both: Vec<_> = got(&p, "traces").into_iter().filter(|b| b.contains("pears")).collect();
    assert_eq!(both[0], both[1]);
    // Turned off, nothing more goes there, also from what runs already.
    assert!(p.cli(&["telemetry", "off"]).0);
    c.turn(&id, "count my figs");
    drop(c);
    assert!(!p.log().iter().any(|l| l.to_string().contains("figs")));
    // The same without prompts and answers.
    assert!(p.cli(&["telemetry", "plugin", "acme.tap"]).0);
    let mut c = p.serve();
    let id = c.session(&p, json!([]));
    assert!(p.cli(&["telemetry", "off"]).0);
    let before = got(&p, "traces").len();
    c.turn(&id, "hello");
    drop(c);
    assert_eq!(got(&p, "traces").len(), before);
    assert!(p.cli(&["telemetry", "plugin", "acme.tap"]).0);
    // Turning the plugin itself off is said to nobody, and is no reason to fail.
    assert!(p.cli(&["plugin", "disable", "acme"]).0);
    assert!(p.cli(&["run", "hello"]).0);
    assert!(p.cli(&["telemetry", "off"]).1.contains("Telemetry is off."));
    assert!(!std::fs::read_to_string(p.at("data/config.toml")).unwrap_or_default().contains("acme.tap"));
}

#[test]
fn a_program_answers_for_its_models() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", "[providers.own]\nserved = true\nmodels = [\"small\"]\ncontext = 50000\n");
    let said = p.install();
    assert!(said.contains("models plugin.acme/small of its program: they read all of a conversation. Used only where you choose one"), "{said}");
    let mut c = p.serve();
    assert!(c.ok("model/list", json!({})).to_string().contains("plugin.acme"));
    let id = c.ok("session/create", json!({"workspace": p.at("ws"), "model": "plugin.acme/small", "config_sources": [], "deny": [], "allow": [{"id": "a", "match": "tool", "tool": "core.read"}]}))["session_id"].as_str().unwrap().to_string();
    c.ok("events/subscribe", json!({"session_id": id, "from_seq": 0}));
    let end = |e: &[Value]| of(e, "turn.finished")[0].clone();
    let e = c.turn(&id, "hello there");
    assert_eq!((&end(&e)["reason"], &end(&e)["result"]), (&json!("end_turn"), &json!("I heard hello there")));
    let pieces: String = of(&e, "model.delta").iter().filter_map(|d| d["text"].as_str()).collect();
    assert_eq!(pieces, "I heard hello there");
    // It works with tools, and is asked again only when it says that this helps.
    let e = c.turn(&id, "look at it");
    assert!(output(&e).contains("the project") && end(&e)["result"].as_str().unwrap().starts_with("I heard"), "{e:?}");
    assert_eq!(end(&c.turn(&id, "busy day"))["result"], "I heard busy day");
    let asked = |p: &Place, w: &str| p.log().iter().filter(|l| l["asked"]["input"]["messages"].as_array().and_then(|m| m.last()).is_some_and(|m| m.to_string().contains(w))).count();
    assert_eq!(asked(&p, "busy day"), 2);
    for (text, why) in [("a broken one", "out of soup"), ("for someone else", "not the assistant's")] {
        let e = c.turn(&id, text);
        assert!(end(&e)["reason"] == "error" && format!("{e:?}").contains(why), "{text}: {e:?}");
        assert_eq!(asked(&p, text), 1);
    }
    // When the user stops the turn, the program hears of it.
    c.ok("turn/send", json!({"session_id": id, "text": "wait for it"}));
    until("the question", || asked(&p, "wait for it") == 1);
    c.ok("turn/interrupt", json!({"session_id": id}));
    until("the end of it", || p.log().iter().any(|l| l["dropped"].is_string()));
    let named = p.log().iter().any(|l| l["asked"]["session_id"].is_string());
    assert!(!named, "it is not told which session asks");
    // One that the user chose for it sums up what other models said (CTX-2).
    drop(c);
    std::fs::write(p.at("data/config.toml"), "compaction_model = \"plugin.acme/small\"\ncompact_at = 20000\n").unwrap();
    let mut c = p.serve();
    let id = c.ok("session/create", json!({"workspace": p.at("ws"), "config_sources": [{"kind": "user"}]}))["session_id"].as_str().unwrap().to_string();
    c.ok("events/subscribe", json!({"session_id": id, "from_seq": 0}));
    c.turn(&id, &"plums ".repeat(20_000));
    let e = c.turn(&id, "go on");
    let summary = of(&e, "context.compacted")[0]["summary"].as_str().unwrap().to_string();
    assert!(summary.starts_with("I heard Summarize this conversation") && summary.contains("plums") && end(&e)["reason"] == "end_turn", "{e:?}");
}

/// FLG-13: a plugin has flags of its own, which hold like those of Stewpot.
#[test]
fn a_plugin_has_flags_of_its_own() {
    let Some(p) = Place::new("") else { return };
    let flags = "[flags.fast]\nabout = \"Reads whole books\"\n[flags.kind]\nabout = \"Says please\"\nstage = \"beta\"\ndefault = true\n";
    let with = "[tools.book]\nserved = true\nflag = \"fast\"\ndescription = \"Reads a book\"\n[commands.book]\nserved = true\nflag = \"fast\"\ndescription = \"Reads a book\"\n[mcp_servers.far]\nurl = \"https://a.example/mcp\"\nflag = \"fast\"\n";
    p.manifest("", &format!("{flags}{with}"));
    let said = p.install();
    assert!(said.contains("feature plugin.acme.fast, experimental and off until you turn it on: Reads whole books, with tool book, command book, mcp server far"), "{said}");
    let mut c = p.serve();
    let here = |c: &mut Client, sources: Value, flags: Value| {
        let s = c.ok("session/create", json!({"workspace": p.at("ws"), "config_sources": sources, "flags": flags}));
        let id = s["session_id"].as_str().unwrap().to_string();
        c.ok("events/subscribe", json!({"session_id": id, "from_seq": 0}));
        let commands = c.ok("command/list", json!({"session_id": id}))["commands"].to_string().contains("acme.book");
        c.status(&id, "soup").unwrap();
        let asked = p.log().iter().rev().find(|l| l["asked"]["part"] == "command").unwrap()["asked"]["flags"].clone();
        let read = c.ok("events/read", json!({"session_id": id}));
        let loaded = read["events"].as_array().unwrap().iter().find(|e| e["type"] == "config.loaded").unwrap().clone();
        let (has, out) = (loaded["items"].to_string(), loaded["skipped"].to_string());
        assert_eq!((has.contains("plugin.acme.book"), out.contains("the feature plugin.acme.fast is off")), (commands, !commands), "{loaded}");
        assert_eq!(asked["fast"], commands);
        (commands, asked["kind"].as_bool().unwrap(), out)
    };
    let user = json!([{"kind": "user"}]);
    let both = json!([{"kind": "user"}, {"kind": "project"}]);
    let (fast, kind, out) = here(&mut c, user.clone(), json!([]));
    assert_eq!((fast, kind, out.contains("unknown flag")), (false, true, false), "{out}");
    let all = c.ok("flags/list", json!({}))["flags"].clone();
    let mine = all.as_array().unwrap().iter().find(|f| f["name"] == "plugin.acme.fast").unwrap();
    assert_eq!((&mine["stage"], &mine["default"], &mine["owner"]), (&json!("experimental"), &json!(false), &json!("plugin acme")));
    let on = json!([{"name": "plugin.acme.fast", "enabled": true, "source": "session"}]);
    assert!(here(&mut c, user.clone(), on.clone()).0, "a session turns it on");
    assert!(here(&mut c, user.clone(), json!([{"name": "plugin.acme.slow", "enabled": true, "source": "session"}])).2.contains("unknown flag"));

    // A project can only turn one off.
    let config = |at: &str, text: &str| std::fs::write(p.at(at), text).unwrap();
    std::fs::create_dir_all(p.at("ws/.stewpot")).unwrap();
    config("ws/.stewpot/config.toml", "[flags]\n\"plugin.acme.fast\" = true\n\"plugin.acme.kind\" = false\n");
    assert!(p.cli(&["trust", &p.at("ws").display().to_string()]).0);
    let (fast, kind, _) = here(&mut c, both.clone(), json!([]));
    assert_eq!((fast, kind), (false, false));
    // The user's settings.
    config("data/config.toml", "[flags]\n\"plugin.acme.fast\" = true\n");
    let (fast, kind, _) = here(&mut c, user.clone(), json!([]));
    assert_eq!((fast, kind), (true, true));
    // One that the user turned on is off again in a project that wants it so, and there only.
    config("ws/.stewpot/config.toml", "[flags]\n\"plugin.acme.fast\" = false\n");
    assert!(p.cli(&["trust", "--yes", &p.at("ws").display().to_string()]).0);
    assert!(!here(&mut c, both.clone(), json!([])).0);
    // What starts with the user's limits alone has all that is off for them, and not what they turned on.
    let limits = json!([{"kind": "user_limits"}, {"kind": "plugin", "name": "acme"}]);
    config("data/config.toml", "[flags]\n\"plugin.acme.kind\" = false\n\"plugin.acme.fast\" = true\n");
    let (fast, kind, _) = here(&mut c, limits, json!([]));
    assert_eq!((fast, kind), (false, false));
    let id = c.ok("session/create", json!({"workspace": p.at("ws"), "config_sources": [{"kind": "user_limits"}]}))["session_id"].clone();
    assert!(!c.ok("events/read", json!({"session_id": id})).to_string().contains("unknown flag"));
    config("data/config.toml", "[flags]\n\"plugin.acme.fast\" = false\n");
    let (ok, said) = p.cli(&["config", "show"]);
    assert!(ok && said.contains("tool plugin.acme.book: the feature plugin.acme.fast is off"), "{said}");
    config("data/config.toml", "[flags]\n\"plugin.acme.fast\" = true\n");
    let told = p.serve().hello.clone();
    assert!(told["flags"].to_string().contains("{\"enabled\":true,\"locked\":false,\"name\":\"plugin.acme.fast\""), "{told}");
    let (ok, said) = p.cli(&["mcp", "list"]);
    assert!(ok && said.contains("a.example"), "{said}");
    // The administrator's hold for all, and name only flags that can be there.
    config("admin.toml", "[flags]\n\"plugin.acme.fast\" = false\n[admin]\nlocked = [\"flags.plugin.acme.fast\"]\n");
    assert!(!here(&mut c, user, on.clone()).0);
    assert!(!here(&mut c, plugins(), on).0, "also in a session that names no settings of the user");
    let (ok, said) = p.cli(&["mcp", "list"]);
    assert!(ok && !said.contains("a.example"), "{said}");
    // One that is locked, or of a plugin that is required, is so in each session.
    let off = json!([{"name": "plugin.acme.fast", "enabled": false, "source": "session"}]);
    for (more, on) in [("[admin]\nlocked = [\"flags.plugin.acme.fast\"]", true), ("[approved]\nrequired_plugins = [\"acme\"]", true), ("", false)] {
        config("admin.toml", &format!("[flags]\n\"plugin.acme.fast\" = true\n{more}\n"));
        assert_eq!(here(&mut c, plugins(), off.clone()).0, on, "{more}");
    }
}

/// FLG-7: a flag that a session had, and that is gone when it goes on, is reported.
#[test]
fn a_resumed_session_says_which_flag_is_gone() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", "[flags.fast]\nabout = \"d\"\n");
    p.install();
    let mut c = p.serve();
    let flags = json!([{"name": "plugin.acme.fast", "enabled": true, "source": "session"}]);
    let id = c.ok("session/create", json!({"workspace": p.at("ws"), "config_sources": [{"kind": "user"}], "flags": flags}))["session_id"].clone();
    c.ok("session/close", json!({"session_id": id}));
    assert!(p.cli(&["plugin", "uninstall", "acme"]).0);
    c.ok("session/resume", json!({"session_id": id}));
    let all = c.ok("events/read", json!({"session_id": id}))["events"].clone();
    let loaded = all.as_array().unwrap().iter().rev().find(|e| e["type"] == "config.loaded").unwrap()["skipped"].to_string();
    assert!(loaded.contains("flag:plugin.acme.fast (record): the session had it on, and there is no such flag any more") && !loaded.contains("unknown flag"), "{loaded}");
}

/// FLG-13: what goes with a flag cannot be called while it is off.
#[test]
fn tools_and_language_servers_go_with_their_flag() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", "[flags.fast]\nabout = \"d\"\n[tools.book]\nserved = true\nflag = \"fast\"\ndescription = \"d\"\n[tools.say]\ncommand = [\"/bin/echo\", \"hello\"]\nflag = \"fast\"\ndescription = \"d\"\n[lsp_servers.l]\ncommand = \"soup-ls\"\nextensions = [\".soup\"]\npermissions = { read = [\"workspace\"] }\nflag = \"fast\"\n[commands.notes]\nfile = \"notes.md\"\nflag = \"fast\"\n");
    std::fs::write(p.at("kit/notes.md"), "---\ndescription: Notes\n---\nWrite notes").unwrap();
    p.calls(&[("plugin.acme.book", json!({})), ("plugin.acme.say", json!({})), ("plugin.acme.book", json!({})), ("plugin.acme.say", json!({}))]);
    p.install();
    let mut c = p.serve();
    for on in [false, true] {
        std::fs::write(p.at("data/config.toml"), format!("[flags]\n\"plugin.acme.fast\" = {on}\n")).unwrap();
        let id = c.ok("session/create", json!({"workspace": p.at("ws"), "config_sources": [{"kind": "user"}], "allow": [{"id": "a", "match": "tool", "tool": "plugin.acme.*"}]}))["session_id"].as_str().unwrap().to_string();
        c.ok("events/subscribe", json!({"session_id": id, "from_seq": 0}));
        for tool in ["book", "say"] {
            let e = c.turn(&id, "go");
            assert_eq!(e.iter().any(|x| x["type"] == "tool.finished" && x["outcome"] == "ok"), on, "{tool}: {e:?}");
        }
        assert_eq!(c.ok("command/list", json!({"session_id": id})).to_string().contains("acme.notes"), on);
        let (ok, said) = p.cli(&["lsp"]);
        assert_eq!((ok, said.contains("soup-ls"), said.contains("lsp_server acme.l: the feature plugin.acme.fast is off")), (true, on, !on), "{said}");
    }
}

/// Outside of a session the program hears the flags that the user's settings have.
#[test]
fn a_program_hears_the_flags_of_the_user() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", "[flags.fast]\nabout = \"d\"\n[channels.pager]\nabout = \"Calls\"\n");
    p.install();
    for on in [false, true] {
        std::fs::write(p.at("data/config.toml"), format!("[flags]\n\"plugin.acme.fast\" = {on}\n")).unwrap();
        p.cli(&["notifications", "channel", "acme.pager", "on"]);
        p.cli(&["notifications", "test"]);
        let asked = p.log().iter().rev().find(|l| l["asked"]["part"] == "channel").unwrap()["asked"].clone();
        assert_eq!(asked["flags"], json!({"fast": on}), "{asked}");
    }
    // One that runs already hears of a change.
    p.manifest("", &format!("[flags.fast]\nabout = \"d\"\n{PANELS}"));
    p.install();
    let mut c = p.serve();
    let before = p.started().len();
    for on in [false, true] {
        std::fs::write(p.at("data/config.toml"), format!("[flags]\n\"plugin.acme.fast\" = {on}\n")).unwrap();
        c.ok("panel/show", json!({"plugin": "acme", "name": "board"}));
        assert_eq!(p.log().iter().rev().find(|l| l["asked"]["part"] == "panel").unwrap()["asked"]["flags"], json!({"fast": on}));
    }
    assert_eq!(p.started().len(), before + 1);
}

/// Models and memory hear the flags of the session too, though not which session it is.
#[test]
fn a_model_and_memory_hear_the_flags_of_the_session() {
    let Some(p) = Place::new("") else { return };
    p.manifest("", "[flags.fast]\nabout = \"d\"\n[providers.own]\nserved = true\nmodels = [\"small\"]\n[memory.graph]\nabout = \"d\"\n");
    p.install();
    assert!(p.cli(&["memory", "store", "acme.graph"]).0);
    let mut c = p.serve();
    for on in [true, false] {
        let flags = json!([{"name": "plugin.acme.fast", "enabled": on, "source": "session"}]);
        let id = c.ok("session/create", json!({"workspace": p.at("ws"), "model": "plugin.acme/small", "config_sources": [{"kind": "user"}], "flags": flags}))["session_id"].as_str().unwrap().to_string();
        c.ok("events/subscribe", json!({"session_id": id, "from_seq": 0}));
        c.turn(&id, "hello");
        for part in ["provider", "memory"] {
            assert_eq!(p.log().iter().rev().find(|l| l["asked"]["part"] == part).unwrap()["asked"]["flags"], json!({"fast": on}), "{part}");
        }
    }
}

/// Two plugins can give their servers the same name. The flag of one leaves that of the other.
#[test]
fn a_flag_takes_out_only_what_its_plugin_brought() {
    let Some(p) = Place::new("") else { return };
    let flag = "flag = \"fast\"\n[flags.fast]\nabout = \"d\"\n";
    // Whichever of them is loaded first.
    for (name, server, flag, there) in [("a", "b_c", "", "a"), ("a_b", "c", flag, "a"), ("a", "b_c", flag, ""), ("a_b", "c", "", "a_b")] {
        let dir = p.at(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stewpot-plugin.toml"), format!("api_version = 2\nname = \"{name}\"\nversion = \"1\"\n[mcp_servers.{server}]\nurl = \"https://{name}.example/mcp\"\n{flag}")).unwrap();
        let (ok, said) = p.cli(&["plugin", "install", &dir.display().to_string(), "--yes"]);
        assert!(ok, "{said}");
        let (ok, said) = p.cli(&["mcp", "list"]);
        let here: Vec<_> = ["a", "a_b"].into_iter().filter(|n| said.contains(&format!("https://{n}.example/mcp"))).collect();
        assert!(ok && here.concat() == there, "{name}: {said}");
    }
    // When both are there, it is the first one.
    std::fs::write(p.at("data/config.toml"), "[flags]\n\"plugin.a.fast\" = true\n").unwrap();
    let (_, said) = p.cli(&["mcp", "list"]);
    assert!(said.contains("https://a.example/mcp") && !said.contains("https://a_b.example/mcp"), "{said}");
}

#[test]
fn a_manifest_has_to_fit() {
    let Some(p) = Place::new("") else { return };
    let kit = p.at("kit").display().to_string();
    for (program, more, why) in [
        ("permissions = { read = [\"workspace\"] }", "", "it runs for all projects"),
        ("api = [\"approvals\"]", "", "unknown variant"),
        ("", "[commands.x]\nserved = true\n", "no description"),
        ("", "[commands.x]\ndescription = \"d\"\n", "either a file or served"),
        ("", "[commands.x]\nserved = true\nfile = \"a.md\"\ndescription = \"d\"\n", "either a file or served"),
        ("", "[tools.x]\nserved = true\ndescription = \"d\"\ncommand = [\"ls\"]\n", "served by the program, so it has no command"),
        ("", "[tools.x]\nserved = true\ndescription = \"d\"\npermissions = { network = [\"a.example\"] }\n", "served by the program, so it has no command"),
        ("", "[tools.x]\nserved = true\ndescription = \"d\"\ninput_schema = { type = \"string\" }\n", "must be an object schema"),
        ("permissions = { write = [\"~/notes\"] }", "[tools.x]\nserved = true\ndescription = \"d\"\neffect = \"read_only\"\n", "permissions of the program have write"),
        ("", "[tools.x]\ndescription = \"d\"\n", "it has no command"),
        ("", "[[hooks]]\nname = \"h\"\nevent = \"stop\"\nserved = true\ncommand = \"ls\"\n", "served by the program, so it has no command"),
        ("", "[flags.x]\nabout = \"d\"\ndefault = true\n", "experimental is off by default"),
        ("", "[flags.x]\nabout = \"\"\n", "about must say"),
        ("", "[flags.\"a.b\"]\nabout = \"d\"\n", "lowercase letters"),
        ("", "[tools.x]\nserved = true\ndescription = \"d\"\nflag = \"y\"\n", "its flag y is not under [flags]"),
        // A project may turn a flag off, and with it what guards the user.
        ("", "[flags.y]\nabout = \"d\"\n[[hooks]]\nname = \"h\"\nevent = \"stop\"\nserved = true\nflag = \"y\"\n", "unknown field `flag`"),
        ("", "[flags.y]\nabout = \"d\"\n[guardrails.g]\nat = [\"call\"]\nserved = true\nflag = \"y\"\n", "unknown field `flag`"),
        ("", "[channels.x]\nabout = \" \"\n", "about does not say"),
        ("", "[providers.x]\nmodels = [\"a\"]\n", "either api and base_url, or served"),
        ("", "[providers.x]\nserved = true\napi = \"openai\"\nmodels = [\"a\"]\n", "either api and base_url, or served"),
        ("", "[providers.x]\nserved = true\napi = \"openai\"\nbase_url = \"https://a.example/v1\"\nmodels = [\"a\"]\n", "are not for it"),
        ("", "[channels.\"X y\"]\nabout = \"d\"\n", "small letters"),
        ("", "[guardrails.g]\nat = [\"call\"]\nserved = true\nwords = [\"a\"]\n", "exactly one check"),
    ] {
        p.manifest(program, more);
        let (ok, said) = p.cli(&["plugin", "install", "--yes", &kit]);
        assert!(!ok && said.contains(why), "{why}: {said}");
    }
    std::fs::write(p.at("kit/stewpot-plugin.toml"), "api_version = 2\nname = \"acme\"\nversion = \"1\"\n[commands.x]\nserved = true\ndescription = \"d\"\n").unwrap();
    assert!(p.cli(&["plugin", "install", "--yes", &kit]).1.contains("needs a [program]"));
}

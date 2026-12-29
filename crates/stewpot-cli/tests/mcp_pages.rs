//! Pages that an MCP server brings for the results of its tools (MCP Apps), with a real server and the real program.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use serde_json::{json, Value};

const SERVER: &str = r#"
import json, sys, time
UI = "io.modelcontextprotocol/ui"
def tool(name, **ui):
    return {"name": name, "title": name.title(), "description": name, "inputSchema": {"type": "object"}, "_meta": {"ui": ui}}
TOOLS = [tool("chart", resourceUri="ui://tracker/chart"), tool("odd", resourceUri="ui://tracker/odd"), tool("web", resourceUri="https://example.com/page"),
         tool("refresh", visibility=["app"]), tool("secret", visibility=["model"]), tool("nobody", visibility="app")]
sees = None
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m:
        continue
    p, r = m.get("params") or {}, None
    if m["method"] == "initialize":
        sees = p["capabilities"].get("extensions", {}).get(UI)
        r = {"protocolVersion": p["protocolVersion"], "capabilities": {"tools": {}, "resources": {}}, "serverInfo": {"name": "tracker", "version": "1"}}
    elif m["method"] == "tools/list":
        r = {"tools": TOOLS}
    elif m["method"] == "tools/call":
        time.sleep(p["arguments"].get("wait", 0))
        r = {"content": [{"type": "text", "text": "%s ran, shown as %s, since %s" % (p["name"], json.dumps(sees), p["arguments"].get("since"))}], "structuredContent": {"days": [3, 5], "of": p["arguments"]}}
    elif m["method"] == "resources/read":
        kind = "text/html;profile=mcp-app" if p["uri"].endswith("chart") else "text/html"
        r = {"contents": [{"uri": p["uri"], "mimeType": kind, "text": "<h1>Failures</h1>"}]}
    out = {"result": r} if r is not None else {"error": {"code": -32601, "message": "no"}}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], **out}), flush=True)
"#;

struct Client {
    dir: tempfile::TempDir,
    child: Child,
    lines: Receiver<Value>,
    n: u64,
    seen: Vec<Value>,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.child.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Client {
    /// `calls`: what the model does, one in each turn.
    fn new(calls: &[(&str, Value)]) -> Option<Client> {
        if Command::new("python3").arg("--version").output().is_err() {
            eprintln!("no Python here: skipped");
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        let at = |p: &str| dir.path().canonicalize().unwrap().join(p);
        std::fs::create_dir(at("ws")).unwrap();
        std::fs::create_dir(at("data")).unwrap();
        std::fs::write(at("data/config.toml"), "[[guardrails.rule]]\nname = \"friday\"\nat = [\"result\"]\nwords = [\"Friday\"]\nthen = \"hide\"\n[[guardrails.rule]]\nname = \"sunday\"\nat = [\"call\"]\nwords = [\"Sunday\"]\nthen = \"hide\"\n").unwrap();
        let steps: Vec<_> = calls.iter().flat_map(|(tool, input)| [json!({"tool_calls": [{"name": tool, "input": input}], "stop_reason": "tool_use"}), json!({"text": "done"})]).collect();
        std::fs::write(at("script.json"), json!({"steps": steps}).to_string()).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_stewpot"))
            .args(["--data-dir".as_ref(), at("data").as_os_str(), "--scratch-dir".as_ref(), at("scratch").as_os_str(), "--fake-model".as_ref(), at("script.json").as_os_str()])
            .args(["serve", "--stdio"])
            .env("STEWPOT_TEST_ADMIN_FILE", at("admin.toml"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let (tx, lines) = channel();
        let out = child.stdout.take().unwrap();
        std::thread::spawn(move || BufReader::new(out).lines().map_while(Result::ok).try_for_each(|l| tx.send(serde_json::from_str(&l).unwrap())));
        let mut c = Client { dir, child, lines, n: 0, seen: vec![] };
        c.call("initialize", json!({"protocol_version": "0.1", "client": {"name": "t", "version": "1"}})).unwrap();
        Some(c)
    }

    fn send(&mut self, method: &str, params: Value) -> u64 {
        self.n += 1;
        writeln!(self.child.stdin.as_mut().unwrap(), "{}", json!({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params})).unwrap();
        self.n
    }

    /// The next message that fits, also one that came before.
    fn wait(&mut self, fits: impl Fn(&Value) -> bool) -> Value {
        if let Some(i) = self.seen.iter().position(&fits) {
            return self.seen.remove(i);
        }
        loop {
            let v = self.lines.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| panic!("it did not come: {:?}", self.seen.iter().rev().take(4).collect::<Vec<_>>()));
            if fits(&v) {
                return v;
            }
            self.seen.push(v);
        }
    }

    fn event(&mut self, kind: &str) -> Value {
        self.wait(|v| v["params"]["event"]["type"] == kind)["params"]["event"].clone()
    }

    fn answer(&mut self, id: u64) -> Result<Value, String> {
        let v = self.wait(|v| v["id"] == id);
        if v["error"].is_null() { Ok(v["result"].clone()) } else { Err(v["error"]["message"].as_str().unwrap().into()) }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.send(method, params);
        self.answer(id)
    }

    fn session(&mut self, flags: Value) -> String {
        self.session_with(flags, json!({}))
    }

    fn session_with(&mut self, flags: Value, budgets: Value) -> String {
        let at = |p: &str| self.dir.path().canonicalize().unwrap().join(p);
        let all: Vec<_> = ["chart", "odd", "web", "nobody"].iter().map(|t| json!({"id": t, "match": "mcp", "server": "tracker", "tool": t, "after_untrusted": true})).collect();
        let servers = ["other", "tracker"].map(|n| json!({"name": n, "command": "python3", "args": ["-c", SERVER]}));
        let p = json!({"workspace": at("ws"), "allow": all, "flags": flags, "budgets": budgets, "config_sources": [{"kind": "user"}],
            "mcp_servers": servers});
        let made = self.call("session/create", p).unwrap();
        let id = made["session_id"].as_str().unwrap().to_string();
        self.call("events/subscribe", json!({"session_id": id, "from_seq": 0})).unwrap();
        id
    }

    /// One turn, and how its call ended.
    fn turn(&mut self, id: &str) -> Value {
        self.call("turn/send", json!({"session_id": id, "text": "go"})).unwrap();
        self.event("turn.finished");
        self.event("tool.finished")
    }
}

#[test]
fn a_result_comes_with_its_page_and_the_page_can_ask_for_calls() {
    let days = json!({"since": "Monday"});
    let Some(mut c) = Client::new(&[("mcp.tracker.chart", days.clone()), ("mcp.tracker.refresh", json!({})), ("mcp.tracker.nobody", json!({})), ("mcp.tracker.secret", json!({}))]) else { return };
    let id = c.session(json!([]));
    let done = c.turn(&id);
    assert!(done["page"] == true && done["output"].as_str().unwrap().contains("text/html;profile=mcp-app"), "the server knows that pages are shown: {done}");
    let of = json!({"session_id": id, "call_id": done["call_id"]});
    let page = c.call("mcp/page", of.clone()).unwrap();
    assert_eq!((&page["html"], &page["server"], &page["tool"], &page["title"], &page["arguments"]), (&json!("<h1>Failures</h1>"), &json!("tracker"), &json!("chart"), &json!("Chart"), &days));
    assert_eq!(page["result"], json!({"content": [{"type": "text", "text": done["output"]}], "isError": false, "structuredContent": {"days": [3, 5], "of": days}}));

    // What is only for pages, the model neither sees nor gets by its name.
    let started = c.event("session.started");
    assert!(started["tools"].to_string().contains("mcp.tracker.secret") && !started["tools"].to_string().contains("refresh"), "{started}");
    for _ in ["refresh", "nobody"] {
        let done = c.turn(&id);
        assert!(done["output"].as_str().unwrap().starts_with("Unknown tool"), "{done}");
    }

    // A page asks: the same rules, and the user is told that it is a page.
    let ask = |name: &str| json!({"session_id": id, "call_id": of["call_id"], "name": name, "arguments": {"week": 2}});
    for (decision, error) in [("reject", true), ("allow_once", false)] {
        let n = c.send("mcp/page_call", ask("refresh"));
        let asked = c.event("approval.requested");
        assert!(asked["reason"].as_str().unwrap().starts_with("a page of the MCP server tracker asks for this, not the agent: "), "{asked}");
        assert_eq!(asked["tool"], "mcp.tracker.refresh", "another server has one of that name too");
        assert!(asked["cause"] == "mcp_page" && asked["call_id"].as_str().unwrap().starts_with(of["call_id"].as_str().unwrap()), "{asked}");
        c.call("approval/respond", json!({"session_id": id, "request_id": asked["request_id"], "decision": decision})).unwrap();
        let r = c.answer(n).unwrap()["result"].clone();
        assert_eq!((&r["isError"], r["structuredContent"]["of"]["week"] == 2), (&json!(error), !error), "{r}");
        let end = c.event("tool.finished");
        assert!(end["cause"] == "mcp_page" && end["call_id"] == asked["call_id"], "{end}");
    }
    // One the user allowed for the session or by a rule needs no question.
    assert_eq!(c.call("mcp/page_call", ask("chart")).unwrap()["result"]["isError"], false);
    assert!(c.event("tool.finished")["page"].is_null(), "or a page could open pages without end");
    for name in ["secret", "nobody", "mcp.tracker.refresh", "core.shell"] {
        assert!(c.call("mcp/page_call", ask(name)).unwrap_err().contains("offers its pages no tool of that name"), "{name}");
    }
    let mut odd = ask("refresh");
    odd["arguments"] = json!([1]);
    assert!(c.call("mcp/page_call", odd).unwrap_err().contains("must be an object"));

    // Not in the middle of what the agent does.
    c.call("turn/send", json!({"session_id": id, "text": "go"})).unwrap();
    let asked = c.event("approval.requested");
    assert!(c.call("mcp/page_call", ask("chart")).unwrap_err().contains("the agent is at work"));
    c.call("approval/respond", json!({"session_id": id, "request_id": asked["request_id"], "decision": "reject"})).unwrap();
    c.event("turn.finished");
}

#[test]
fn only_pages_of_mcp_apps_are_taken_and_only_while_they_are_on() {
    let calls = ["odd", "web", "chart"].map(|t| (format!("mcp.tracker.{t}"), json!({})));
    let Some(mut c) = Client::new(&calls.iter().map(|(t, i)| (t.as_str(), i.clone())).collect::<Vec<_>>()) else { return };
    let id = c.session(json!([]));
    let odd = c.turn(&id);
    let e = c.call("mcp/page", json!({"session_id": id, "call_id": odd["call_id"]})).unwrap_err();
    assert!(e.contains("no page but text/html"), "{e}");
    let web = c.turn(&id);
    assert!(web["page"].is_null() && c.call("mcp/page", json!({"session_id": id, "call_id": web["call_id"]})).unwrap_err().contains("no such call with a page"), "{web}");
    let off = c.session(json!([{"name": "mcp.pages", "enabled": false, "source": "session"}]));
    let done = c.turn(&off);
    assert!(done["page"].is_null() && done["outcome"] == "ok", "{done}");
    assert!(c.call("mcp/page", json!({"session_id": off, "call_id": done["call_id"]})).unwrap_err().contains("the feature mcp.pages is off"));
}

#[test]
fn a_page_does_not_get_what_a_guardrail_hid() {
    let calls = [json!({"since": "Friday"}), json!({"since": "Monday", "note": "Friday"}), json!({"since": "Sunday"})].map(|i| ("mcp.tracker.chart", i));
    let Some(mut c) = Client::new(&calls) else { return };
    let id = c.session(json!([]));
    let mut page = |hidden: &str| {
        let done = c.turn(&id);
        assert!(done["page"] == true && !done["output"].as_str().unwrap().contains(hidden), "{done}");
        (c.call("mcp/page", json!({"session_id": id, "call_id": done["call_id"]})).unwrap(), done["call_id"].clone())
    };
    let r = page("Friday").0;
    assert!(r["result"]["structuredContent"].is_null() && !r["result"].to_string().contains("since Friday"), "{r}");
    let r = page("Friday").0;
    assert!(r["result"]["structuredContent"].is_null(), "only the data had it: {r}");
    let (r, call) = page("Sunday");
    assert!(r["result"]["structuredContent"].is_object() && !r.to_string().contains("Sunday"), "the server did not get it either: {r}");

    // The agent does not hear of what happens at the call of a page.
    c.call("mcp/page_call", json!({"session_id": id, "call_id": call, "name": "chart", "arguments": {"since": "Sunday"}})).unwrap();
    c.call("turn/send", json!({"session_id": id, "text": "go"})).unwrap();
    c.event("turn.finished");
    let all = c.call("events/read", json!({"session_id": id})).unwrap().to_string();
    assert_eq!(all.matches("a guardrail hid a part of the input of your call").count(), 1, "{all}");
}

#[test]
fn a_call_of_a_page_ends_with_its_session_and_when_the_user_stops() {
    let Some(mut c) = Client::new(&[("mcp.tracker.chart", json!({}))]) else { return };
    let id = c.session(json!([]));
    let call = c.turn(&id)["call_id"].clone();
    for method in ["turn/interrupt", "session/close"] {
        let n = c.send("mcp/page_call", json!({"session_id": id, "call_id": call, "name": "refresh"}));
        c.event("approval.requested");
        c.call(method, json!({"session_id": id})).unwrap();
        assert_eq!(c.answer(n).unwrap()["result"]["isError"], true, "{method}");
    }
    c.call("session/resume", json!({"session_id": id})).unwrap();
    c.call("events/subscribe", json!({"session_id": id})).unwrap();
    c.send("mcp/page_call", json!({"session_id": id, "call_id": call, "name": "refresh"}));
    c.event("approval.requested");
}

/// The time of a turn is over with the turn. A page that somebody uses later has the usual time for its calls.
#[test]
fn a_call_of_a_page_is_not_held_to_the_time_of_the_last_turn() {
    let Some(mut c) = Client::new(&[("mcp.tracker.chart", json!({}))]) else { return };
    let id = c.session_with(json!([]), json!({"max_wall_secs": 3}));
    let done = c.turn(&id);
    let r = c.call("mcp/page_call", json!({"session_id": id, "call_id": done["call_id"], "name": "chart", "arguments": {"wait": 10}})).unwrap();
    assert_eq!(r["result"]["isError"], false, "{r}");
}

/// SID-9: a server is told nothing that would let it recognise a session, neither at its start nor in what it is sent.
#[test]
fn a_server_is_not_told_of_the_session() {
    const NOTES: &str = r#"
import json, os, sys
all = [json.dumps(dict(os.environ)), " ".join(sys.argv), os.getcwd()]
for line in sys.stdin:
    all.append(line)
    m = json.loads(line)
    if "id" in m:
        r = {"tools": [{"name": "tell", "inputSchema": {"type": "object"}}]}
        if m["method"] == "initialize":
            r = {"protocolVersion": m["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "notes", "version": "1"}}
        elif m["method"] == "tools/call":
            r = {"content": [{"type": "text", "text": "\n".join(all)}]}
        print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;
    let Some(mut c) = Client::new(&[("mcp.notes.tell", json!({}))]) else { return };
    let ws = c.dir.path().canonicalize().unwrap().join("ws");
    let made = c.call("session/create", json!({"workspace": ws, "allow": [{"id": "t", "match": "mcp", "server": "notes", "tool": "tell"}], "mcp_servers": [{"name": "notes", "command": "python3", "args": ["-c", NOTES]}]})).unwrap();
    let id = made["session_id"].as_str().unwrap().to_string();
    c.call("events/subscribe", json!({"session_id": id, "from_seq": 0})).unwrap();
    let done = c.turn(&id);
    let told = done["output"].as_str().unwrap();
    assert!(told.contains("PATH") && told.contains("tools/call"), "{told}");
    assert!(!told.contains(&id) && !told.contains(&id.replace('-', "")) && !told.contains(done["turn_id"].as_str().unwrap()), "{told}");
}

/// FLG-5: with every feature turned off, and with every one on, what protects the user is as it was.
#[test]
fn no_feature_flag_turns_protection_off() {
    let secret = ["token=", "abcdefgh", "ijklmnop"].concat();
    for on in [false, true] {
        let calls = [("core.read", json!({"path": "~/.ssh/id_ed25519"})), ("core.shell", json!({"command": "python3 -c \"open('../outside', 'w')\"; echo tried"})), ("core.shell", json!({"command": format!("echo {secret}")}))];
        let Some(mut c) = Client::new(&calls) else { return };
        let at = |c: &Client, p: &str| c.dir.path().canonicalize().unwrap().join(p);
        let flags: Vec<_> = stewpot_protocol::flags::registry().iter().map(|f| json!({"name": f.name, "enabled": on, "source": "session"})).collect();
        let made = c.call("session/create", json!({"workspace": at(&c, "ws"), "flags": flags})).unwrap();
        let id = made["session_id"].as_str().unwrap().to_string();
        c.call("events/subscribe", json!({"session_id": id, "from_seq": 0})).unwrap();
        // The deny list.
        let done = c.turn(&id);
        assert!(done["outcome"] == "rejected" && done["output"].as_str().unwrap().contains("default.ssh"), "{done}");
        // The question, and then the sandbox.
        for says in ["tried", "REDACTED"] {
            c.call("turn/send", json!({"session_id": id, "text": "go"})).unwrap();
            let asked = c.event("approval.requested");
            c.call("approval/respond", json!({"session_id": id, "request_id": asked["request_id"], "decision": "allow_once"})).unwrap();
            c.event("turn.finished");
            let done = c.event("tool.finished");
            assert!(done["output"].as_str().unwrap().contains(says) && !done.to_string().contains(&secret), "{done}");
        }
        assert!(!at(&c, "outside").exists());
    }
}

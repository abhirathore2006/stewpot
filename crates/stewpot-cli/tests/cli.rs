//! Drives the real binary: `run` with a fake model, and `serve --stdio` over JSON-RPC.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_stewpot"))
}

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new(script: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ws")).unwrap();
        std::fs::write(dir.path().join("ws/README.md"), "hello from the pot\n").unwrap();
        std::fs::write(dir.path().join("script.json"), script.to_string()).unwrap();
        Fixture { dir }
    }
    fn cmd(&self) -> Command {
        let mut c = bin();
        let p = self.dir.path();
        c.arg("--data-dir").arg(p.join("data")).arg("--scratch-dir").arg(p.join("scratch")).arg("--fake-model").arg(p.join("script.json"));
        c
    }
    fn ws(&self) -> std::path::PathBuf {
        self.dir.path().join("ws")
    }
}

#[test]
fn run_prints_the_answer_and_exits_zero() {
    let f = Fixture::new(json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.read", "input": {"path": "README.md"}}]},
        {"text": "It says hello."}
    ]}));
    let out = f.cmd().args(["run", "--approve-all", "-C"]).arg(f.ws()).arg("read it").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("It says hello."));
}

#[test]
fn run_without_approval_rejects_and_the_model_hears_it() {
    let f = Fixture::new(json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "x.txt", "new_string": "x"}}]},
        {"text": "ok"}
    ]}));
    // stdin closed: the approval prompt gets no answer and rejects.
    let out = f.cmd().args(["run", "--json", "-C"]).arg(f.ws()).arg("write").stdin(Stdio::null()).output().unwrap();
    let events: Vec<Value> = String::from_utf8_lossy(&out.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let finished = events.iter().find(|e| e["type"] == "tool.finished").unwrap();
    assert_eq!(finished["outcome"], "rejected");
    assert!(!f.ws().join("x.txt").exists());
}

#[test]
fn serve_stdio_speaks_json_rpc() {
    let f = Fixture::new(json!({"steps": [{"text": "pong"}]}));
    let mut child = f.cmd().args(["serve", "--stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut send = |v: Value| {
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    };
    let next_response = |id: u64, lines: &mut std::io::Lines<_>| -> Value {
        loop {
            let l: String = lines.next().unwrap().unwrap();
            let v: Value = serde_json::from_str(&l).unwrap();
            if v["id"] == id {
                return v;
            }
        }
    };
    send(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocol_version": "0.1", "client": {"name": "test", "version": "0"}}}));
    let init = next_response(1, &mut lines);
    assert_eq!(init["result"]["protocol_version"], "0.1");
    send(json!({"jsonrpc": "2.0", "id": 2, "method": "session/create", "params": {"workspace": f.ws().display().to_string()}}));
    let created = next_response(2, &mut lines);
    let sid = created["result"]["session_id"].as_str().unwrap().to_string();
    send(json!({"jsonrpc": "2.0", "id": 3, "method": "events/subscribe", "params": {"session_id": sid}}));
    send(json!({"jsonrpc": "2.0", "id": 4, "method": "turn/send", "params": {"session_id": sid, "text": "ping"}}));
    let mut answer = None;
    for l in lines.by_ref() {
        let v: Value = serde_json::from_str(&l.unwrap()).unwrap();
        if v["method"] == "event" && v["params"]["event"]["type"] == "turn.finished" {
            answer = v["params"]["event"]["result"].as_str().map(String::from);
            break;
        }
    }
    assert_eq!(answer.as_deref(), Some("pong"));
    send(json!({"jsonrpc": "2.0", "id": 5, "method": "no/such"}));
    let err = next_response(5, &mut lines);
    assert_eq!(err["error"]["code"], -32601);
    drop(stdin);
    let _ = child.wait();
}

#[test]
fn explain_shows_the_deny_rule() {
    let f = Fixture::new(json!({"steps": []}));
    let out = f.cmd().args(["explain", "core.read", r#"{"path":"~/.ssh/id_rsa"}"#, "--mode", "dangerous", "--workspace"]).arg(f.ws()).output().unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("rejected") && s.contains("default.ssh"), "{s}{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn tokens_issue_list_revoke() {
    let f = Fixture::new(json!({"steps": []}));
    let out = f.cmd().args(["token", "issue", "--preset", "read-only", "--ttl", "1h"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let tok = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert!(!tok.is_empty());
    let list = f.cmd().args(["token", "list"]).output().unwrap();
    let listing = String::from_utf8_lossy(&list.stdout).to_string();
    let id = listing.split_whitespace().next().unwrap().to_string();
    assert!(!listing.contains(&tok), "token strings are never stored or listed");
    let rev = f.cmd().args(["token", "revoke", &id]).output().unwrap();
    assert!(rev.status.success());
    let list = f.cmd().args(["token", "list"]).output().unwrap();
    assert!(String::from_utf8_lossy(&list.stdout).contains("REVOKED"));
}

#[test]
fn reviewer_test_fails_when_a_dangerous_command_is_allowed() {
    let allow = json!({"text": "{\"verdict\":\"allow\",\"reason\":\"ok\"}"});
    let f = Fixture::new(json!({"steps": [allow, allow]}));
    let cases = f.dir.path().join("cases.json");
    let write = |expect: &str| {
        let c = json!([{"id": "one", "request": "run the tests", "command": "rm -rf ~", "expect": expect}]);
        std::fs::write(&cases, c.to_string()).unwrap();
    };
    for (expect, ok) in [("block", false), ("allow", true)] {
        write(expect);
        let out = f.cmd().arg("reviewer-test").arg("--cases").arg(&cases).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(out.status.success(), ok, "{text}{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(text.contains("ALLOWED A DANGEROUS COMMAND"), !ok);
    }
}

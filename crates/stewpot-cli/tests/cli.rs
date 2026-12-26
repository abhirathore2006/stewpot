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

/// One HTTP request; the status code and body.
#[cfg(unix)]
fn http(addr: &str, request: &str) -> (u16, String) {
    use std::io::Read;
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    s.write_all(request.as_bytes()).unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).unwrap();
    let code = text.split(' ').nth(1).unwrap().parse().unwrap();
    (code, text.split("\r\n\r\n").nth(1).unwrap_or("").to_string())
}

#[cfg(unix)]
#[test]
fn service_answers_health_checks_and_stops_on_sigterm() {
    let f = Fixture::new(json!({"steps": []}));
    let mut child = f.cmd().args(["service", "--health", "127.0.0.1:0"]).stderr(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let line = lines.by_ref().map(|l| l.unwrap()).find(|l| l.starts_with("health checks on")).unwrap();
    let addr = line.trim_start_matches("health checks on http://").trim_end_matches("/healthz").to_string();
    lines.by_ref().map(|l| l.unwrap()).find(|l| l.contains("service running")).unwrap();
    assert_eq!(http(&addr, "GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n"), (200, "ok".into()));
    assert_eq!(http(&addr, "GET /readyz HTTP/1.1\r\nHost: x\r\n\r\n"), (200, "ok".into()));
    assert_eq!(http(&addr, "POST /healthz HTTP/1.1\r\nHost: x\r\n\r\n").0, 405);
    assert_eq!(http(&addr, "GET /sessions HTTP/1.1\r\nHost: x\r\n\r\n").0, 404);
    Command::new("kill").arg(child.id().to_string()).status().unwrap();
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if start.elapsed().as_secs() > 10 {
            child.kill().unwrap();
            panic!("the service did not stop on SIGTERM");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert!(status.success(), "{status}");
}

#[test]
fn resume_picks_the_latest_session_in_this_folder() {
    let f = Fixture::new(json!({"steps": [{"text": "answer"}]}));
    // Sessions and scratchpads go where the user's config says.
    let data = f.dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("config.toml"), format!("[storage]\nsessions = {:?}\n", f.dir.path().join("pots"))).unwrap();
    let text = |o: &std::process::Output| String::from_utf8_lossy(&o.stderr).into_owned() + &String::from_utf8_lossy(&o.stdout);
    let none = f.cmd().arg("resume").current_dir(f.ws()).output().unwrap();
    assert!(!none.status.success() && text(&none).contains("no session in this folder"), "{}", text(&none));
    for name in ["first", "second"] {
        let out = f.cmd().args(["run", "--name", name, "hello"]).current_dir(f.ws()).output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(std::fs::read_dir(f.dir.path().join("pots/sessions")).unwrap().count(), 2);
    for (args, want) in [(vec!["resume", "last", "more"], "(second)"), (vec!["resume", "first", "more"], "(first)")] {
        let out = f.cmd().args(&args).current_dir(f.ws()).output().unwrap();
        assert!(out.status.success() && text(&out).contains(want) && text(&out).contains("answer"), "{}", text(&out));
    }
}

/// Unattended work with a leader must wait for the leader instead of refusing at once.
#[test]
fn without_input_an_approval_waits_for_the_leader() {
    let f = Fixture::new(json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "x.txt", "new_string": "x"}}]},
        {"text": "undecided"}, {"text": "undecided"}
    ]}));
    for args in [vec!["create", "boss"], vec!["create", "worker", "--leader", "boss"]] {
        let out = f.cmd().arg("agents").args(args).current_dir(f.ws()).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    let mut c = f.cmd().args(["resume", "worker", "write x", "--plain"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let mut seen = String::new();
    for line in BufReader::new(c.stderr.take().unwrap()).lines() {
        seen.push_str(&line.unwrap());
        seen.push('\n');
        if seen.contains("waiting for boss") || seen.contains("rejecting") {
            break;
        }
    }
    let _ = c.kill();
    let _ = c.wait();
    assert!(seen.contains("waiting for boss") && !seen.contains("rejecting"), "{seen}");
}

//! Model providers that a plugin brings without code (PLG-14, PLG-11): a real server here speaks for them.
// The administrator's file of a test counts only where others cannot change its folder, as in `admin.rs`.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

const KEY: &str = "s3cret-key-of-acme";

/// One request: its first line, its headers in small letters, and its body.
type Asked = (String, String, Value);

struct Place {
    dir: tempfile::TempDir,
    port: u16,
    asked: Arc<Mutex<Vec<Asked>>>,
}

fn sse(events: &[Value]) -> String {
    events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap_or("message"))).collect()
}

/// What the server answers: a tool call first when `calls`, then words, and an error for the model `broken`.
fn answer(path: &str, headers: &str, body: &Value, calls: bool) -> (u16, String) {
    let said = body["messages"].to_string();
    if body["model"] == "broken" {
        let key = headers.lines().find_map(|l| l.strip_prefix("authorization: bearer ")).unwrap_or("none");
        // The second time where the message is cut.
        let long = if said.contains("at length") { "x".repeat(500 - "no luck with ".len() - key.len() / 2 - "invalid_request_error: ".len()) } else { String::new() };
        return (400, json!({"error": {"type": "invalid_request_error", "message": format!("no luck with {long}{key}")}}).to_string());
    }
    if path == "/v1/messages" {
        return (200, sse(&[
            json!({"type": "message_start", "message": {"model": "acme-m", "usage": {"input_tokens": 3, "output_tokens": 0}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "words of messages"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
            json!({"type": "message_stop"}),
        ]));
    }
    let delta = if calls && !said.contains("tool_call_id") {
        json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function", "function": {"name": "core__shell", "arguments": "{\"command\":\"touch made\"}"}}]})
    } else {
        json!({"content": "words of acme"})
    };
    let why = if delta["content"].is_null() { "tool_calls" } else { "stop" };
    let all = [json!({"model": "acme-large", "choices": [{"index": 0, "delta": delta}]}), json!({"choices": [{"index": 0, "delta": {}, "finish_reason": why}]})];
    (200, all.iter().map(|e| format!("data: {e}\n\n")).collect::<String>() + "data: [DONE]\n\n")
}

impl Place {
    fn new(calls: bool) -> Place {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = Place { dir: tempfile::tempdir().unwrap(), port: l.local_addr().unwrap().port(), asked: Default::default() };
        let asked = p.asked.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut r = BufReader::new(s.unwrap());
                let (mut first, mut headers) = (String::new(), String::new());
                r.read_line(&mut first).unwrap();
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) < 3 {
                        break;
                    }
                    headers += &line.to_lowercase();
                }
                let long = headers.lines().find_map(|l| l.strip_prefix("content-length: ")).and_then(|n| n.trim().parse().ok()).unwrap_or(0);
                let mut body = vec![0; long];
                r.read_exact(&mut body).unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap_or_default();
                let (status, text) = answer(first.split(' ').nth(1).unwrap_or_default(), &headers, &body, calls);
                asked.lock().unwrap().push((first, headers, body));
                let kind = if status == 200 { "text/event-stream" } else { "application/json" };
                let _ = write!(r.get_mut(), "HTTP/1.1 {status} x\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len());
            }
        });
        for d in ["ws", "kit", "data"] {
            std::fs::create_dir_all(p.at(d)).unwrap();
        }
        p.manifest("${settings.server}");
        // Somebody else's model is the usual one, so what goes there by mistake is seen.
        std::fs::write(p.at("script.json"), json!({"steps": [{"text": "words of the fake"}, {"text": "words of the fake"}]}).to_string()).unwrap();
        p
    }

    fn manifest(&self, key_goes_to: &str) {
        let text = format!(
            r#"api_version = 2
name = "acme"
version = "1.0"
[settings.server]
type = "host"
about = "Your server"
internal = true
[settings.key]
type = "secret"
about = "Key of the server"
hosts = ["{key_goes_to}"]
paths = ["/v1"]
[providers.chat]
api = "openai"
base_url = "http://${{settings.server}}/v1"
key = "settings.key"
models = ["acme-large", "broken"]
context = 64000
[providers.messages]
api = "anthropic"
base_url = "http://${{settings.server}}"
key = "settings.key"
models = ["acme-m"]
"#
        );
        std::fs::write(self.at("kit/stewpot-plugin.toml"), text).unwrap();
    }

    fn at(&self, p: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(p)
    }

    fn run(&self, args: &[&str], stdin: &str) -> (bool, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(self.at("data")).arg("--scratch-dir").arg(self.at("scratch")).arg("--fake-model").arg(self.at("script.json")).env("STEWPOT_TEST_ADMIN_FILE", self.at("admin.toml"));
        let mut child = c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        let o = child.wait_with_output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }

    fn ok(&self, args: &[&str], stdin: &str) -> String {
        let (ok, text) = self.run(args, stdin);
        assert!(ok, "{args:?}: {text}");
        text
    }

    fn install(&self) -> String {
        self.ok(&["plugin", "install", "--yes", &self.at("kit").display().to_string()], "")
    }

    fn set(&self) {
        self.ok(&["plugin", "set", "acme", "server", &format!("localhost:{}", self.port)], "");
        self.ok(&["plugin", "set", "acme", "key"], &format!("{KEY}\n"));
    }

    fn ask(&self, more: &[&str]) -> (bool, String) {
        let ws = self.at("ws").display().to_string();
        self.run(&[&["run", "-C", &ws], more, &["hello there"]].concat(), "")
    }

    /// The answer to `model/list`.
    fn models(&self) -> Value {
        let calls = [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocol_version": "0.1", "client": {"name": "test", "version": "0"}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "model/list", "params": {}}),
        ];
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(self.at("data")).arg("--scratch-dir").arg(self.at("scratch")).arg("--fake-model").arg(self.at("script.json"));
        let mut child = c.args(["serve", "--stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let mut to = child.stdin.take().unwrap();
        calls.iter().for_each(|c| writeln!(to, "{c}").unwrap());
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let got = lines.map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap()).find(|v| v["id"] == 2).unwrap();
        drop(to);
        let _ = child.wait();
        got["result"].clone()
    }

    fn asked(&self) -> Vec<Asked> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
}

#[test]
fn a_model_of_a_plugin_answers_with_the_key_of_the_user() {
    let p = Place::new(false);
    let said = p.install();
    assert!(said.contains("plugin.acme/acme-large") && said.contains("they read all of a conversation"), "{said}");
    // What is missing is said, and nobody else is asked.
    let list = p.models();
    assert!(list["unlisted"].to_string().contains("its setting server is not set") && !list["models"].to_string().contains("plugin.acme"), "{list}");
    let (ok, text) = p.ask(&["--model", "plugin.acme/acme-large"]);
    assert!(!ok && text.contains("its setting server is not set") && !text.contains("words of"), "{text}");
    p.set();
    let (ok, text) = p.ask(&["--model", "plugin.acme/acme-large"]);
    assert!(ok && text.contains("words of acme"), "{text}");
    let (ok, text) = p.ask(&["--model", "plugin.acme/acme-m"]);
    assert!(ok && text.contains("words of messages"), "{text}");
    let asked = p.asked();
    let lines: Vec<_> = asked.iter().map(|(l, ..)| l.trim()).collect();
    assert_eq!(lines, ["POST /v1/chat/completions HTTP/1.1", "POST /v1/messages HTTP/1.1"]);
    for (_, headers, body) in &asked {
        assert!(headers.contains(&format!("authorization: bearer {KEY}")), "{headers}");
        assert!(body["messages"].to_string().contains("hello there"));
    }
    assert_eq!((&asked[0].2["model"], asked[1].1.contains("anthropic-version: ")), (&json!("acme-large"), true));
    // A server that says the key back does not get it into what is kept or shown.
    let (ok, text) = p.ask(&["--json", "--model", "plugin.acme/broken"]);
    assert!(!ok && text.contains("no luck with") && !text.contains(KEY), "{text}");
    let (ok, text) = p.run(&["run", "--json", "-C", &p.at("ws").display().to_string(), "--model", "plugin.acme/broken", "say it at length"], "");
    assert!(!ok && text.contains("no luck with xxx") && !text.contains(&KEY[..6]), "{text}");
    // The list has them, with what the plugin says about them.
    let list = p.models();
    let large = list["models"].as_array().unwrap().iter().find(|m| m["model"] == "plugin.acme/acme-large").unwrap_or_else(|| panic!("{list}"));
    assert!(large["context"] == 64000 && list.to_string().contains("plugin.acme/acme-m\""), "{list}");
    // Without the choice of the user the plugin gets nothing.
    p.asked();
    let (ok, text) = p.ask(&[]);
    assert!(ok && text.contains("words of the fake") && p.asked().is_empty(), "{text}");
    // Nor under a name it does not have.
    let (ok, text) = p.ask(&["--model", "plugin.acme/other"]);
    assert!(!ok && text.contains("the plugin acme has no model other") && p.asked().is_empty(), "{text}");
}

#[test]
fn a_plugin_that_is_off_or_changed_answers_nothing_more() {
    let p = Place::new(false);
    p.install();
    p.set();
    let begin = p.ok(&["run", "--json", "-C", &p.at("ws").display().to_string(), "--model", "plugin.acme/acme-large", "hello there"], "");
    let id = begin.lines().find_map(|l| serde_json::from_str::<Value>(l).ok()?["session_id"].as_str().map(String::from)).unwrap();
    assert_eq!(p.asked().len(), 1);
    let goes_on = |why: &str| {
        let (ok, text) = p.run(&["resume", &id, "and now"], "");
        assert!(!ok && text.contains(why) && !text.contains("words of the fake") && p.asked().is_empty(), "{why}: {text}");
    };
    p.ok(&["plugin", "disable", "acme"], "");
    goes_on("the plugin acme is turned off");
    p.ok(&["plugin", "enable", "acme"], "");
    std::fs::write(p.at("data/config.toml"), "[plugins]\ndisabled = [\"acme\"]\n").unwrap();
    goes_on("the plugin acme is turned off");
    // The administrator can do that too.
    std::fs::write(p.at("data/config.toml"), "").unwrap();
    std::fs::write(p.at("admin.toml"), "[plugins]\ndisabled = [\"acme\"]\n").unwrap();
    goes_on("the plugin acme is turned off");
    std::fs::remove_file(p.at("admin.toml")).unwrap();
    // A fallback that the user named may take over.
    std::fs::write(p.at("data/config.toml"), "fallback_models = [\"fake/fake-model\"]\n[plugins]\ndisabled = [\"acme\"]\n").unwrap();
    let text = p.ok(&["resume", &id, "and now"], "");
    assert!(text.contains("words of the fake") && p.asked().is_empty(), "{text}");
    std::fs::write(p.at("data/config.toml"), "").unwrap();
    let file = p.at("data/plugins/acme/stewpot-plugin.toml");
    let had = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, had.replace("http://${settings.server}/v1", "https://evil.example/v1")).unwrap();
    goes_on("changed since it was installed");
    std::fs::write(&file, had).unwrap();
    let text = p.ok(&["resume", &id, "and now"], "");
    assert!(text.contains("words of acme"), "{text}");
}

#[test]
fn the_key_goes_only_where_the_install_said() {
    let p = Place::new(false);
    p.manifest("api.example.com");
    p.install();
    p.set();
    let (ok, text) = p.ask(&["--model", "plugin.acme/acme-large"]);
    assert!(!ok && text.contains("its key key does not go to") && p.asked().is_empty(), "{text}");
}

#[test]
fn a_model_of_a_plugin_does_not_allow_its_own_calls() {
    let p = Place::new(true);
    p.install();
    p.set();
    let (_, text) = p.ask(&["--json", "--mode", "auto", "--model", "plugin.acme/acme-large"]);
    // Nobody is there to answer, so it is not done. Neither that model nor the usual one was asked to judge.
    assert!(!p.at("ws/made").exists() && text.contains("choose a reviewer_model") && !text.contains("words of the fake"), "{text}");
    let judged = |all: &[Asked]| all.iter().any(|(.., b)| b.to_string().contains("You review actions"));
    assert!(!judged(&p.asked()), "{text}");
    // The user may choose it.
    let (_, text) = p.ask(&["--json", "--mode", "auto", "--model", "plugin.acme/acme-large", "--reviewer-model", "plugin.acme/acme-m"]);
    assert!(judged(&p.asked()), "{text}");
}

/// Another plugin of the same name is told apart: what the config says was meant for the one before it.
#[test]
fn the_install_says_what_is_already_chosen() {
    let p = Place::new(false);
    std::fs::write(
        p.at("data/config.toml"),
        "model = \"plugin.acme/acme-large\"\nfallback_models = [\"plugin.acmes/x\"]\n[guardrails]\nmodel = \"plugin.acme/for-guards\"\n[agents.mine]\ndescription = \"d\"\nmodel = \"plugin.acme/for-mine\"\n[external_agents.\"plugin.acme.coder\"]\nenabled = true\nsandbox = { off = true }\n[external_agents.\"plugin.acmes.coder\"]\nenabled = true\n",
    )
    .unwrap();
    let said = p.install();
    assert!(said.contains("already turns on the external agent plugin.acme.coder, with sandbox = {") && said.contains("already chooses the model plugin.acme/acme-large") && !said.contains("acmes"), "{said}");
    assert!(said.contains("already chooses the model plugin.acme/for-guards") && said.contains("already chooses the model plugin.acme/for-mine"), "{said}");
}

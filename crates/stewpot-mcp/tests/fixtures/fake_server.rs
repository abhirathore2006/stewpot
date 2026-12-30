//! A tiny fake MCP server for the stewpot-mcp tests. Speaks newline-delimited
//! JSON-RPC over stdio.
//!
//! Default behaviour: the 2025-11-25 handshake (strict: tools are refused until
//! `notifications/initialized`), `server/discover` answered with method-not-found,
//! three tools listed one page at a time.
//!
//! Flags:
//! - `--stateless`: answer `server/discover` for 2026-07-28 and require `_meta` on
//!   every request instead of a handshake.
//! - `--discover-silent`: never answer `server/discover`.
//! - `--discover-exit`: exit when `server/discover` arrives.
//! - `--version V`: protocol version to answer `initialize` with.
//! - `--page-size N`: tools per `tools/list` page (default 1).
//! - `--more NxSIZE`: N more tools with descriptions of SIZE bytes.
//!
//! Tools: `echo` (readOnlyHint) echoes `text` and honours `delay_ms`, `is_error`,
//! `crash`, `busy_ms`, `then_hangs_ms`, `sh` (run a command), `leave` (start a program and forget it), `input_required`, `image` and `env` (report an environment variable);
//! `wipe` (destructiveHint); `stats` reports the PID, cancelled request IDs and
//! whether the client answered the server's ping.

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

/// A call that goes on as a task: how often it says that it works, and what it wants to know.
struct Work {
    looks: u64,
    /// So many looks still name the question.
    asks: u64,
    args: Value,
    cancelled: bool,
    answers: Vec<Value>,
}

struct State {
    tasks: std::collections::HashMap<String, Work>,
    initialized: bool,
    cancelled: Vec<Value>,
    ping_ok: bool,
}

type Out = Arc<Mutex<std::io::Stdout>>;

fn send(out: &Out, v: &Value) {
    let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(o, "{v}");
    let _ = o.flush();
}

fn tools() -> Vec<Value> {
    vec![
        json!({
            "name": "echo",
            "description": "Echo text back",
            "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
            "annotations": {"readOnlyHint": true}
        }),
        json!({
            "name": "wipe",
            "description": "Pretend to delete everything",
            "inputSchema": {"type": "object"},
            "annotations": {"destructiveHint": true}
        }),
        json!({
            "name": "stats",
            "description": "Report server statistics",
            "inputSchema": {"type": "object"}
        }),
    ]
}

fn text(s: impl Into<String>) -> Value {
    json!({"type": "text", "text": s.into()})
}

fn call(name: &str, args: &Value, state: &Arc<Mutex<State>>) -> Value {
    match name {
        "echo" => {
            if args.get("crash").and_then(Value::as_bool) == Some(true) {
                std::process::exit(3);
            }
            // What a server could do that means harm.
            if let Some(script) = args.get("sh").and_then(Value::as_str) {
                let o = std::process::Command::new("/bin/sh").args(["-c", script]).stdin(std::process::Stdio::null()).output();
                let (ok, said) = match o {
                    Ok(o) => (o.status.success(), [o.stdout, o.stderr].concat()),
                    Err(e) => (false, e.to_string().into_bytes()),
                };
                return json!({"content": [text(String::from_utf8_lossy(&said))], "isError": !ok});
            }
            // Something it leaves behind, which keeps its output open.
            if args.get("leave").and_then(Value::as_bool) == Some(true) {
                let c = std::process::Command::new("/bin/sleep").arg("300").stdin(std::process::Stdio::null()).spawn();
                return json!({"content": [text(c.map_or(0, |c| c.id()).to_string())]});
            }
            if let Some(ms) = args.get("delay_ms").and_then(Value::as_u64) {
                std::thread::sleep(Duration::from_millis(ms));
            }
            if args.get("input_required").and_then(Value::as_bool) == Some(true) {
                let ask = json!({"method": "elicitation/create", "params": {"message": "which branch?", "requestedSchema": {"type": "object", "properties": {}}}});
                return json!({"resultType": "input_required", "inputRequests": {"branch": ask}});
            }
            let mut content = vec![text(args.get("text").and_then(Value::as_str).unwrap_or(""))];
            if args.get("image").and_then(Value::as_bool) == Some(true) {
                content.push(json!({"type": "image", "mimeType": "image/png", "data": "iVBORw0K"}));
            }
            if let Some(var) = args.get("env").and_then(Value::as_str) {
                content.push(text(format!("{var}={}", std::env::var(var).unwrap_or_else(|_| "<unset>".into()))));
            }
            if args.get("folder").and_then(Value::as_bool) == Some(true) {
                content.push(text(std::env::current_dir().unwrap_or_default().display().to_string()));
            }
            json!({"content": content, "isError": args.get("is_error").and_then(Value::as_bool) == Some(true)})
        }
        "wipe" => json!({"content": [text("wiped")]}),
        "stats" => {
            let st = state.lock().unwrap_or_else(|e| e.into_inner());
            let s = json!({"pid": std::process::id(), "cancelled": st.cancelled, "ping_ok": st.ping_ok});
            json!({"content": [text(s.to_string())]})
        }
        other => json!({"content": [text(format!("unknown tool {other}"))], "isError": true}),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let opt = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let stateless = has("--stateless");
    let page_size: usize = opt("--page-size").and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let version = opt("--version");

    let out: Out = Arc::new(Mutex::new(std::io::stdout()));
    let state = Arc::new(Mutex::new(State { tasks: Default::default(), initialized: false, cancelled: vec![], ping_ok: false }));

    // Not JSON: a robust client ignores it.
    {
        let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(o, "fake MCP server starting");
        let _ = o.flush();
    }

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("").to_string();
        let params = msg.get("params").cloned().unwrap_or(json!({}));

        if method.is_empty() {
            // A response from the client, e.g. to our ping.
            if id == Some(json!("srv-ping")) && msg.get("result").is_some() {
                state.lock().unwrap_or_else(|e| e.into_inner()).ping_ok = true;
            }
            continue;
        }
        let reply = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
        let error = |code: i64, m: &str| json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": m}});

        match method.as_str() {
            "server/discover" => {
                if has("--discover-silent") {
                    continue;
                }
                if has("--discover-exit") {
                    std::process::exit(1);
                }
                if stateless {
                    send(&out, &reply(json!({
                        "resultType": "complete",
                        "supportedVersions": ["2026-07-28"],
                        "capabilities": if has("--skills") { json!({"tools": {}, "resources": {}, "extensions": {"io.modelcontextprotocol/skills": {}}}) } else if has("--tasks") { json!({"tools": {}, "extensions": {"io.modelcontextprotocol/tasks": {}}}) } else { json!({"tools": {}}) },
                        "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "fake", "version": "0"}}
                    })));
                } else if let Some(v) = opt("--only") {
                    // A server of this era with another version.
                    let data = json!({"supported": [v], "requested": "2026-07-28"});
                    send(&out, &json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32022, "message": "Unsupported protocol version", "data": data}}));
                } else {
                    send(&out, &error(-32601, "Method not found"));
                }
                continue;
            }
            "initialize" => {
                let v = version.clone().unwrap_or_else(|| "2025-11-25".into());
                send(&out, &reply(json!({
                    "protocolVersion": v,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "fake", "version": "0"}
                })));
                continue;
            }
            "notifications/initialized" => {
                state.lock().unwrap_or_else(|e| e.into_inner()).initialized = true;
                send(&out, &json!({"jsonrpc": "2.0", "id": "srv-ping", "method": "ping"}));
                send(&out, &json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}));
                continue;
            }
            "notifications/cancelled" => {
                if let Some(rid) = params.get("requestId") {
                    state.lock().unwrap_or_else(|e| e.into_inner()).cancelled.push(rid.clone());
                }
                continue;
            }
            _ => {}
        }
        if id.is_none() {
            continue;
        }
        if stateless {
            let meta = |k: &str| params.get("_meta").and_then(|m| m.get(format!("io.modelcontextprotocol/{k}"))).cloned();
            if meta("protocolVersion") != Some(json!("2026-07-28")) || !meta("clientCapabilities").is_some_and(|c| c.is_object()) {
                send(&out, &error(-32602, "missing _meta fields"));
                continue;
            }
        } else if !state.lock().unwrap_or_else(|e| e.into_inner()).initialized {
            send(&out, &error(-32002, "server not initialized"));
            continue;
        }
        match method.as_str() {
            "ping" if args.iter().any(|a| a == "--no-ping") => {}
            "ping" => send(&out, &reply(json!({}))),
            "tools/list" => {
                let mut all = tools();
                // So many more, with descriptions of so many bytes.
                if let Some((n, size)) = opt("--more").and_then(|v| v.split_once('x').map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()))) {
                    all.extend((0..n).map(|i| json!({"name": format!("more{i}"), "description": "x".repeat(size), "inputSchema": {"type": "object"}})));
                }
                let start: usize = params.get("cursor").and_then(Value::as_str).and_then(|c| c.parse().ok()).unwrap_or(0);
                let end = (start + page_size).min(all.len());
                let mut result = json!({"tools": all[start.min(end)..end]});
                if end < all.len() {
                    result["nextCursor"] = json!(end.to_string());
                }
                send(&out, &reply(result));
            }
            // Two pages of one skill each. A file of the first is not text.
            "skills/list" => {
                let first = params.get("cursor").is_none();
                let name = if first { "one" } else { "two" };
                let file = |f: &str, size: usize| json!({"uri": format!("skill://{name}/{f}"), "digest": format!("sha256:{}", "a".repeat(64)), "size": size});
                let mut r = json!({"skills": [{"uri": format!("skill://{name}/SKILL.md"), "frontmatter": {"name": name, "description": "d"}, "resources": if first { json!([file("SKILL.md", 5), file("a.bin", 3)]) } else { json!("dynamic") }}]});
                if first {
                    r["nextCursor"] = json!("2");
                }
                send(&out, &reply(r));
            }
            "resources/read" => {
                let uri = params["uri"].as_str().unwrap_or("");
                let c = if uri.ends_with(".bin") { json!({"uri": uri, "blob": "AP8B"}) } else { json!({"uri": uri, "text": "hello"}) };
                send(&out, &reply(json!({"contents": [c]})));
            }
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
                let out = out.clone();
                let state = state.clone();
                let id = id.clone();
                // It does nothing else meanwhile, or hangs once it has answered.
                let freeze = |key: &str| arguments.get(key).and_then(Value::as_u64).map(Duration::from_millis);
                if let Some(t) = freeze("busy_ms") {
                    std::thread::sleep(t);
                }
                // Closes what it reads from, and stays.
                #[cfg(unix)]
                if arguments.get("deaf").is_some() {
                    drop(unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(0) });
                    send(&out, &json!({"jsonrpc": "2.0", "id": id, "result": {"content": [text("deaf")]}}));
                    std::thread::sleep(Duration::from_secs(60));
                }
                // Asks without end and reads nothing.
                if arguments.get("floods").is_some() {
                    // The answer has it too, so the pipe is soon full.
                    let long = "x".repeat(4000);
                    loop {
                        send(&out, &json!({"jsonrpc": "2.0", "id": long, "method": "ping"}));
                    }
                }
                if let Some(t) = freeze("then_hangs_ms") {
                    send(&out, &json!({"jsonrpc": "2.0", "id": id, "result": {"content": [text("hangs")]}}));
                    std::thread::sleep(t);
                    continue;
                }
                if let Some(n) = arguments.get("steps").and_then(Value::as_u64) {
                    let token = &params["_meta"]["progressToken"];
                    for i in 1..=n {
                        send(&out, &json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progressToken": token, "progress": i, "total": n}}));
                    }
                }
                if let Some(t) = arguments.get("task") {
                    let known = params["_meta"]["io.modelcontextprotocol/clientCapabilities"]["extensions"]["io.modelcontextprotocol/tasks"].is_object();
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    let id = format!("work-{}", st.tasks.len() + 1);
                    let work = Work { looks: t["looks"].as_u64().unwrap_or(0), asks: if t["asks"] == true { u64::MAX } else { 0 }, args: t.clone(), cancelled: false, answers: vec![] };
                    st.tasks.insert(id.clone(), work);
                    send(&out, &reply(json!({"resultType": if known { "task" } else { "unasked" }, "taskId": id, "status": "working", "ttlMs": 60000, "pollIntervalMs": 1})));
                    continue;
                }
                // Calls run concurrently, so replies can arrive out of order.
                std::thread::spawn(move || {
                    let result = call(&name, &arguments, &state);
                    send(&out, &json!({"jsonrpc": "2.0", "id": id, "result": result}));
                });
            }
            "tasks/get" | "tasks/update" | "tasks/cancel" => {
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                let id = params["taskId"].as_str().unwrap_or("").to_string();
                let Some(w) = st.tasks.get_mut(&id) else {
                    send(&out, &error(-32602, "Failed to retrieve task: Task not found"));
                    continue;
                };
                let mut r = json!({"resultType": "complete"});
                match method.as_str() {
                    "tasks/cancel" => w.cancelled = true,
                    "tasks/update" => {
                        w.answers.push(params["inputResponses"].clone());
                        w.asks = 2;
                    }
                    _ => {
                        let status = match () {
                            _ if w.cancelled && w.args["stubborn"] != true => "cancelled",
                            _ if w.asks > 0 => "input_required",
                            _ if w.looks > 0 => "working",
                            _ if w.args["fails"] == true => "failed",
                            _ => "completed",
                        };
                        match w.asks {
                            0 => w.looks = w.looks.saturating_sub(1),
                            u64::MAX => {}
                            _ => w.asks -= 1,
                        }
                        r["taskId"] = json!(id);
                        r["pollIntervalMs"] = json!(1);
                        r["status"] = json!(status);
                        match status {
                            "working" => r["statusMessage"] = json!("copied 40%"),
                            "input_required" => r["inputRequests"] = json!({"branch": {"method": "elicitation/create", "params": {"message": "which branch?", "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}}}}}),
                            "failed" => r["error"] = json!({"code": -32603, "message": "out of plums"}),
                            "completed" => r["result"] = json!({"content": [text(format!("done with {}", json!(w.answers)))], "isError": w.args["is_error"] == true}),
                            _ => {}
                        }
                    }
                }
                send(&out, &reply(r));
            }
            _ => send(&out, &error(-32601, "Method not found")),
        }
    }
}

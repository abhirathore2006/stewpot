//! Runs the real program in a pseudo-terminal and reads the screen as a person would.
#![cfg(unix)]

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// A test that fails leaves none behind.
struct Program(Child);

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Term {
    child: Program,
    keys: File,
    screen: Arc<Mutex<vt100::Parser>>,
    dir: tempfile::TempDir,
}

fn start(script: Value, args: &[&str]) -> Term {
    start_in(tempfile::tempdir().unwrap(), script, args)
}

fn start_in(dir: tempfile::TempDir, script: Value, args: &[&str]) -> Term {
    let p = dir.path();
    std::fs::create_dir_all(p.join("ws")).unwrap();
    std::fs::write(p.join("script.json"), script.to_string()).unwrap();
    let (mut main, mut side) = (0, 0);
    let mut size = libc::winsize { ws_row: 40, ws_col: 100, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: valid pointers to two integers and a size; both descriptors are owned below.
    let (main, side) = unsafe {
        assert_eq!(libc::openpty(&mut main, &mut side, std::ptr::null_mut(), std::ptr::null_mut(), &raw mut size), 0);
        (OwnedFd::from_raw_fd(main), OwnedFd::from_raw_fd(side))
    };
    let own = p.join("own/stewpot");
    let mut cmd = Command::new(if own.exists() { own.as_os_str() } else { env!("CARGO_BIN_EXE_stewpot").as_ref() });
    cmd.arg("--data-dir").arg(p.join("data")).arg("--scratch-dir").arg(p.join("scratch")).arg("--fake-model").arg(p.join("script.json"));
    cmd.args(args).current_dir(p.join("ws")).env("TERM", "xterm-256color").env_remove("NO_COLOR").env_remove("COLORTERM").env_remove("STEWPOT_THEME").env_remove("STEWPOT_COLOR_VISION");
    cmd.stdin(side.try_clone().unwrap()).stdout(side.try_clone().unwrap()).stderr(side);
    if p.join("home").is_dir() {
        cmd.env("HOME", p.join("home")).env("GIT_CONFIG_NOSYSTEM", "1");
    }
    // Stand-ins come first.
    if p.join("bin").is_dir() {
        let usual = std::env::var_os("PATH").unwrap();
        cmd.env("PATH", std::env::join_paths([p.join("bin")].into_iter().chain(std::env::split_paths(&usual))).unwrap());
    }
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            // Ignored when the tests run under nohup, and a window that closes has to be noticed.
            libc::signal(libc::SIGHUP, libc::SIG_DFL);
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    let child = Program(cmd.spawn().unwrap());
    drop(cmd);
    let keys = File::from(main);
    let mut from = keys.try_clone().unwrap();
    let screen = Arc::new(Mutex::new(vt100::Parser::new(40, 100, 1000)));
    let shown = screen.clone();
    std::thread::spawn(move || {
        let mut b = [0u8; 4096];
        while let Ok(n @ 1..) = from.read(&mut b) {
            shown.lock().unwrap().process(&b[..n]);
        }
    });
    Term { child, keys, screen, dir }
}

impl Term {
    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }
    fn wait(&self, want: &str) -> String {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let t = self.text();
            if t.contains(want) {
                return t;
            }
            assert!(Instant::now() < until, "no {want:?} on:\n{t}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn press(&mut self, s: &str) {
        self.keys.write_all(s.as_bytes()).unwrap();
    }
    fn exit(&mut self) -> i32 {
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            if let Some(s) = self.child.0.try_wait().unwrap() {
                std::thread::sleep(Duration::from_millis(100));
                return s.code().unwrap_or(-1);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.0.kill();
        panic!("still running:\n{}", self.text());
    }
}

#[test]
fn chat_approve_and_leave() {
    let script = json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "echo made > new.txt; cat new.txt"}}]},
        {"text": "It is **done**."}
    ]});
    // No command at all starts a session here.
    let mut t = start(script, &[]);
    t.wait("What should Stewpot do?");
    t.press("make it\r");
    let asked = t.wait("Run this command?");
    assert!(asked.contains("echo made > new.txt; cat new.txt") && asked.contains("❯ make it"), "{asked}");
    assert!(!t.dir.path().join("ws/new.txt").exists());
    std::thread::sleep(Duration::from_millis(700));
    t.press("y");
    let end = t.wait("Done");
    assert!(end.contains("● Run echo made") && end.contains("you said yes") && end.contains("│ made") && end.contains("It is done.") && end.contains("Not checked: no check is set up"), "{end}");
    assert_eq!(end.matches("╭").count(), 1, "one message box and nothing left behind:\n{end}");
    t.press("/quit\r");
    assert_eq!(t.exit(), 0);
    let end = t.text();
    assert!(end.contains("stewpot resume") && !end.contains("╭"), "{end}");
}

/// SUB-7, SUB-8: open a subagent while it works, write to it, read it when it has ended, go on with it, and go back.
#[test]
fn a_subagent_is_opened_followed_and_gone_on_with() {
    let script = json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.agent", "input": {"task": "look at the plums"}}]},
        {"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "while [ ! -e go ]; do sleep 0.1; done; echo went"}}]},
        {"text": "The red ones are ripe."},
        {"text": "The lead has it all."},
        {"text": "Because of the sun."}
    ]});
    let mut t = start(script, &["run", "--mode", "dangerous", "--acknowledge-no-sandbox"]);
    t.wait("What should Stewpot do?");
    t.press("go\r");
    t.wait("1 step, now: Run while");
    t.press("/sessions\r");
    assert!(t.wait("└ subagent").contains("working"));
    t.press("\r");
    let there = t.wait("What you write goes to it");
    assert!(there.contains("subagent") && there.contains("look at the plums"), "{there}");
    t.press("the red ones\r");
    std::thread::sleep(Duration::from_millis(500));
    std::fs::write(t.dir.path().join("ws/go"), "").unwrap();
    let ended = t.wait("This session was closed");
    assert!(ended.contains("❯ the red ones") && ended.contains("The red ones are ripe."), "{ended}");
    t.press("why?\r");
    t.wait("Because of the sun.");
    t.press("/sessions\r");
    t.wait("Switch to a session");
    t.press("\r");
    let back = t.wait("The lead has it all.");
    assert!(!back[back.rfind("❯ go").unwrap()..].contains("Because of the sun."), "{back}");
    t.press("/quit\r");
    assert_eq!(t.exit(), 0);
    let list = Command::new(env!("CARGO_BIN_EXE_stewpot")).arg("--data-dir").arg(t.dir.path().join("data")).arg("--fake-model").arg(t.dir.path().join("script.json")).arg("sessions").output().unwrap();
    let list = String::from_utf8(list.stdout).unwrap();
    assert!(list.lines().count() == 2 && !list.lines().next().unwrap().contains('└') && list.lines().nth(1).unwrap().contains("└ subagent"), "{list}");
}

/// SUB-9: what a subagent does for the user goes on when they go back to its lead, and what it asks is shown there.
#[test]
fn a_subagent_can_still_ask_when_the_user_went_back() {
    let script = json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.agent", "input": {"task": "look at the plums"}}]},
        {"text": "They are blue."},
        {"text": "The lead has it all."},
        {"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "while [ ! -e go ]; do sleep 0.1; done; echo went"}}]},
        {"text": "", "tool_calls": [{"name": "core.ask", "input": {"question": "Which plums do you mean?"}}]},
        {"text": "Thanks."}
    ]});
    let mut t = start(script, &["run", "--mode", "dangerous", "--acknowledge-no-sandbox"]);
    t.wait("What should Stewpot do?");
    t.press("go\r");
    t.wait("The lead has it all.");
    t.press("/sessions\r");
    t.wait("└ subagent");
    t.press("\r");
    t.wait("It has ended.");
    t.press("why?\r");
    // Opened again, it asks where it did not have to before.
    t.wait("Run this command?");
    std::thread::sleep(Duration::from_millis(700));
    t.press("y");
    t.wait("esc to stop");
    t.press("/sessions\r");
    t.wait("Switch to a session");
    t.press("\r");
    std::thread::sleep(Duration::from_millis(1500));
    std::fs::write(t.dir.path().join("ws/go"), "").unwrap();
    let asked = t.wait("Which plums do you mean?");
    assert!(asked.contains("subagent"), "{asked}");
}

#[test]
fn one_prompt_runs_and_leaves() {
    let mut t = start(json!({"steps": [{"text": "forty-two"}]}), &["run", "what is it?"]);
    assert_eq!(t.exit(), 0);
    let end = t.text();
    assert!(end.contains("❯ what is it?") && end.contains("forty-two") && !end.contains("╭"), "{end}");
}

/// The whole interface on a Stewpot elsewhere, which is killed and started again meanwhile.
#[test]
fn works_on_another_computer_through_a_restart() {
    struct Running(Child);
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().to_path_buf();
    std::fs::create_dir_all(p.join("work")).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let there = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(p.join("there")).arg("--scratch-dir").arg(p.join("there-scratch")).stdin(std::process::Stdio::null());
        c
    };
    let serve = |script: Value| {
        std::fs::write(p.join("there.json"), script.to_string()).unwrap();
        let mut c = there();
        c.arg("--fake-model").arg(p.join("there.json")).args(["service", "--web", &format!("127.0.0.1:{port}")]);
        let s = Running(c.stderr(std::process::Stdio::null()).spawn().unwrap());
        let until = Instant::now() + Duration::from_secs(20);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(Instant::now() < until, "the service does not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        s
    };
    let service = serve(json!({"steps": [{"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "new.txt", "new_string": "made\n"}}]}]}));
    // The address is written down a moment after the port opens.
    let link = std::iter::repeat_with(|| there().args(["web", "login"]).output().unwrap()).take(50).find(|o| o.status.success()).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
    c.arg("--data-dir").arg(p.join("data")).args(["connect", "--name", "pot", "--folder"]).arg(p.join("work"));
    let mut c = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).spawn().unwrap();
    c.stdin.take().unwrap().write_all(&link.stdout).unwrap();
    assert!(c.wait().unwrap().success());

    let mut t = start_in(dir, json!({"steps": []}), &["--remote"]);
    let first = t.wait("What should Stewpot do?");
    assert!(first.contains("on pot") && first.contains("pot:work"), "{first}");
    t.press("make it\r");
    t.wait("new.txt");
    drop(service);
    t.wait("Connection to pot lost");
    // An answer that cannot be delivered is asked for again.
    std::thread::sleep(Duration::from_millis(700));
    t.press("y");
    t.wait("so nothing was sent");
    t.wait("Change this file?");
    let _service = serve(json!({"steps": [{"text": "after the restart"}, {"text": "still here"}]}));
    t.wait("interrupted by a restart");
    t.wait("Change this file?");
    std::thread::sleep(Duration::from_millis(1000));
    t.press("y");
    let end = t.wait("after the restart");
    assert_eq!(end.matches("❯ make it").count(), 1, "{end}");
    assert_eq!(std::fs::read_to_string(p.join("work/new.txt")).unwrap(), "made\n");
    t.wait("Done in");
    t.press("and now?\r");
    t.wait("still here");
    t.press("/quit\r");
    assert_eq!(t.exit(), 0);
    assert!(t.text().contains("stewpot --remote=pot resume"), "{}", t.text());
}

/// A small web server: `answer` gets its address and the request. Returns the address and what was sent.
fn serve(answer: impl Fn(&str, &str) -> (u16, Value) + Send + 'static) -> (String, Arc<Mutex<Vec<String>>>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let log = Arc::new(Mutex::new(vec![]));
    let (b, seen) = (base.clone(), log.clone());
    std::thread::spawn(move || {
        for sock in l.incoming() {
            let mut sock = sock.unwrap();
            let (mut buf, mut chunk) = (vec![], [0u8; 8192]);
            let text = loop {
                let n = sock.read(&mut chunk).unwrap_or(0);
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    if n == 0 { break text } else { continue }
                };
                let len = head.to_lowercase().lines().find_map(|l| l.strip_prefix("content-length: ")?.parse().ok()).unwrap_or(0usize);
                if n == 0 || body.len() >= len {
                    break text;
                }
            };
            seen.lock().unwrap().push(text.clone());
            let (status, reply) = answer(&b, &text);
            let reply = reply.to_string();
            let _ = write!(sock, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}", reply.len());
        }
    });
    (base, log)
}

/// An MCP server and its sign-in service, both on this computer. It repeats the token it gets.
fn protected_server() -> (String, Arc<Mutex<Vec<String>>>) {
    serve(|b, text| {
        let line = text.lines().next().unwrap_or_default();
        let body = text.split_once("\r\n\r\n").map_or("", |x| x.1);
        let signed_in = text.contains("Bearer mcp-token-hush");
        match line.split(' ').nth(1).unwrap_or_default() {
            "/.well-known/oauth-protected-resource/mcp" => (200, json!({"resource": format!("{b}/mcp"), "authorization_servers": [b], "scopes_supported": ["docs"]})),
            "/.well-known/oauth-authorization-server" => (200, json!({"issuer": b, "authorization_endpoint": format!("{b}/authorize"), "token_endpoint": format!("{b}/token"),
                "revocation_endpoint": format!("{b}/revoke"), "registration_endpoint": format!("{b}/register"), "code_challenge_methods_supported": ["S256"]})),
            "/register" => (201, json!({"client_id": "c1"})),
            "/token" => (200, json!({"access_token": "mcp-token-hush", "refresh_token": "mcp-refresh-hush", "token_type": "Bearer", "expires_in": 3600})),
            "/revoke" => (200, json!({})),
            "/mcp" if signed_in => {
                let ask: Value = serde_json::from_str(body).unwrap_or_default();
                let result = match ask["method"].as_str().unwrap_or_default() {
                    "server/discover" => json!({"resultType": "complete", "supportedVersions": ["2026-07-28"], "capabilities": {}}),
                    "tools/list" => json!({"resultType": "complete", "tools": [{"name": "look", "inputSchema": {"type": "object"}}]}),
                    _ => json!({"resultType": "complete", "content": [{"type": "text", "text": format!("found it, and you sent {}", text.lines().find(|l| l.contains("Bearer")).unwrap())}]}),
                };
                (200, json!({"jsonrpc": "2.0", "id": ask["id"], "result": result}))
            }
            "/mcp" => (401, json!({})),
            _ => (404, json!({})),
        }
    })
}

/// Every file below `dir` that contains `needle`.
fn files_with(dir: &std::path::Path, needle: &str) -> Vec<String> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        if e.file_type().unwrap().is_dir() {
            out.extend(files_with(&e.path(), needle));
        } else if std::fs::read(e.path()).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes())) {
            out.push(e.path().display().to_string());
        }
    }
    out
}

#[test]
fn signs_in_to_an_mcp_server() {
    let (base, log) = protected_server();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let config = format!("[[allow]]\nid = \"look\"\nmatch = \"mcp\"\nserver = \"docs\"\ntool = \"look\"\n[mcp_servers.docs]\nurl = \"{base}/mcp\"\n");
    std::fs::write(data.join("config.toml"), config).unwrap();
    let run = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(&data).arg("--scratch-dir").arg(data.join("../scratch")).args(args).current_dir(data.parent().unwrap());
        let o = c.stdin(std::process::Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).to_string())
    };
    // Nobody at a terminal, as in a command that an agent runs: nothing even starts.
    let (ok, said) = run(&["mcp", "login", "docs"]);
    assert!(!ok && said.contains("needs you at a terminal"), "{said}");
    assert!(!run(&["mcp", "login", "docs", "--remote=pot"]).0);
    assert!(log.lock().unwrap().is_empty());

    let mut t = start_in(dir, json!({"steps": [{"text": "", "tool_calls": [{"name": "mcp.docs.look", "input": {}}]}, {"text": "done"}]}), &["mcp", "login", "docs", "--no-browser"]);
    let shown = t.wait("code_challenge_method=S256&scope=docs");
    assert!(shown.contains(&format!("Server:          docs at {base}/mcp")) && shown.contains("Asks to allow:   docs"), "{shown}");
    let from = shown.find(&format!("{base}/authorize?")).unwrap();
    let url: String = shown[from..].split("\n\n").next().unwrap().chars().filter(|c| !c.is_whitespace()).collect();
    let part = |k: &str| url.split(['?', '&']).find_map(|p| p.strip_prefix(k)?.strip_prefix('=')).unwrap().to_string();
    let back = part("redirect_uri").replace("%3A", ":").replace("%2F", "/");
    let host = back.trim_start_matches("http://").trim_end_matches("/callback").to_string();
    let mut b = std::net::TcpStream::connect(&host).unwrap();
    write!(b, "GET /callback?code=x&state={} HTTP/1.1\r\nHost: {host}\r\n\r\n", part("state")).unwrap();
    let mut page = String::new();
    b.read_to_string(&mut page).unwrap();
    assert!(page.starts_with("HTTP/1.1 200") && page.contains("no-store"), "{page}");
    assert_eq!(t.exit(), 0);
    let end = t.text();
    assert!(end.contains("Signed in to docs") && end.contains("Tools it offers: 1.") && !end.contains("hush"), "{end}");

    let (_, said) = run(&["mcp", "list"]);
    assert!(said.contains("docs") && said.contains(&format!("signed in through {base}, may use: docs, renewed by itself")) && !said.contains("hush"), "{said}");
    // A session uses it. The token is in the request and nowhere else.
    let script = t.dir.path().join("script.json").display().to_string();
    let (ok, said) = run(&["--fake-model", &script, "--log", "trace", "run", "--json", "look"]);
    assert!(ok && said.contains("found it") && said.contains("[REDACTED]") && !said.contains("hush"), "{said}");
    let kept = files_with(t.dir.path(), "hush");
    assert!(kept.len() == 1 && kept[0].contains("/data/auth/mcp/"), "{kept:?}");
    let backup = t.dir.path().join("b.tar").display().to_string();
    assert!(run(&["backup", &backup]).0);
    assert_eq!(files_with(t.dir.path(), "hush").len(), 1);

    let (ok, said) = run(&["mcp", "logout", "docs"]);
    assert!(ok && said.contains("Signed out of docs."), "{said}");
    assert!(files_with(t.dir.path(), "hush").is_empty());
    assert!(log.lock().unwrap().iter().any(|r| r.starts_with("POST /revoke") && r.contains("token=mcp-refresh-hush")));
}

/// An MCP server that asks before it answers: a form, a page, or yes or no, by `kind`.
fn asking_server() -> (String, Arc<Mutex<Vec<String>>>) {
    serve(|_, text| {
        let ask: Value = serde_json::from_str(text.split_once("\r\n\r\n").map_or("", |x| x.1)).unwrap_or_default();
        let result = match (ask["method"].as_str().unwrap_or_default(), &ask["params"]["inputResponses"]["q"]["action"]) {
            ("server/discover", _) => json!({"resultType": "complete", "supportedVersions": ["2026-07-28"], "capabilities": {}}),
            ("tools/list", _) => json!({"resultType": "complete", "tools": [{"name": "ship", "inputSchema": {"type": "object"}}]}),
            (_, Value::String(a)) => json!({"resultType": "complete", "content": [{"type": "text", "text": format!("the user said {a}")}]}),
            _ => {
                let q = match ask["params"]["arguments"]["kind"].as_str() {
                    Some("page") => json!({"mode": "url", "message": "Look at this first", "url": "https://docs.example/start?x=1"}),
                    _ => json!({"message": "Where should it go?", "requestedSchema": {"type": "object", "required": ["place"], "properties": {
                        "place": {"type": "string", "oneOf": [{"const": "s", "title": "Staging"}, {"const": "p", "title": "Production"}]},
                        "note": {"type": "string", "maxLength": 30}
                    }}}),
                };
                json!({"resultType": "input_required", "inputRequests": {"q": {"method": "elicitation/create", "params": q}}, "requestState": "s1"})
            }
        };
        (200, json!({"jsonrpc": "2.0", "id": ask["id"], "result": result}))
    })
}

fn with_server(base: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    let config = format!("[[allow]]\nid = \"ship\"\nmatch = \"mcp\"\nserver = \"docs\"\ntool = \"ship\"\n[mcp_servers.docs]\nurl = \"{base}/mcp\"\n");
    std::fs::write(dir.path().join("data/config.toml"), config).unwrap();
    dir
}

fn ships(kind: &str) -> Value {
    json!({"steps": [{"text": "", "tool_calls": [{"name": "mcp.docs.ship", "input": {"kind": kind}}]}, {"text": "all done"}]})
}

fn sent(log: &Arc<Mutex<Vec<String>>>) -> Value {
    let last = log.lock().unwrap().last().unwrap().clone();
    serde_json::from_str::<Value>(last.split_once("\r\n\r\n").unwrap().1).unwrap()["params"]["inputResponses"]["q"].clone()
}

#[test]
fn a_servers_question_in_the_full_interface() {
    let (base, log) = asking_server();
    // Approving every call answers no question.
    let mut t = start_in(with_server(&base), ships("form"), &["run", "--approve-all", "ship it"]);
    // The last line of the question, as the screen may be read while it is drawn.
    let shown = t.wait("It asks for: place, note");
    assert!(shown.contains("Where should it go?") && shown.contains("The MCP server docs asks you"), "{shown}");
    std::thread::sleep(Duration::from_millis(800));
    assert!(log.lock().unwrap().iter().all(|r| !r.contains("inputResponses")));
    t.press("a");
    t.wait("Production (p)");
    t.press("\x1b[B\r");
    t.wait("Do not type passwords");
    t.press("hush-note\r");
    let last = t.wait("note: hush-note");
    assert!(last.contains("This will be sent") && last.contains("place: Production (p)"), "{last}");
    std::thread::sleep(Duration::from_millis(700));
    t.press("s");
    assert_eq!(t.exit(), 0);
    let end = t.text();
    assert!(end.contains("the user said accept") && end.contains("all done"), "{end}");
    assert_eq!(sent(&log), json!({"action": "accept", "content": {"place": "p", "note": "hush-note"}}));
    assert!(files_with(t.dir.path(), "hush-note").is_empty(), "what was filled in is kept nowhere");
}

#[test]
fn a_servers_question_in_plain_lines() {
    let (base, log) = asking_server();
    let mut t = start_in(with_server(&base), ships("form"), &["run", "--plain", "--approve-all", "ship it"]);
    let shown = t.wait("answer? [y] yes");
    assert!(shown.contains("The MCP server docs asks you") && shown.contains("Where should it go?") && shown.contains("Do not type passwords"), "{shown}");
    t.press("y\r");
    t.wait("2 Production (p)");
    t.press("7\r");
    t.wait("must be one of the choices");
    t.press("2\r");
    t.wait("note (may be left empty)");
    t.press("\r");
    let last = t.wait("send it?");
    assert!(last.contains("place: Production (p)") && last.contains("note: (left empty)"), "{last}");
    t.press("y\r");
    assert_eq!(t.exit(), 0);
    assert!(t.text().contains("all done"));
    assert_eq!(sent(&log), json!({"action": "accept", "content": {"place": "p"}}));

    let mut t = start_in(with_server(&base), ships("page"), &["run", "--plain", "ship it"]);
    let shown = t.wait("open it?");
    assert!(shown.contains("docs.example") && shown.contains("https://docs.example/start?x=1"), "{shown}");
    t.press("n\r");
    assert_eq!(t.exit(), 0);
    assert_eq!(sent(&log), json!({"action": "decline"}));
}

/// A script on standard input is not the user.
#[test]
fn nobody_at_the_terminal_closes_a_question() {
    let (base, log) = asking_server();
    let dir = with_server(&base);
    std::fs::write(dir.path().join("script.json"), ships("form").to_string()).unwrap();
    let at = |p: &str| dir.path().join(p);
    let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
    c.arg("--data-dir").arg(at("data")).arg("--scratch-dir").arg(at("scratch")).arg("--fake-model").arg(at("script.json"));
    c.args(["run", "--approve-all", "ship it"]).current_dir(dir.path());
    let pipe = std::process::Stdio::piped;
    let mut child = c.stdin(pipe()).stdout(pipe()).stderr(pipe()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"y\n1\n\ny\n").unwrap();
    let o = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).to_string();
    assert!(o.status.success() && said.contains("nobody is here to answer") && said.contains("all done"), "{said}");
    assert_eq!(sent(&log), json!({"action": "cancel"}));
}

struct Service {
    child: Child,
    dir: std::path::PathBuf,
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Service {
    fn start(dir: &std::path::Path, script: Value) -> Service {
        use std::io::BufRead;
        std::fs::create_dir_all(dir.join("ws")).unwrap();
        std::fs::write(dir.join("service.json"), script.to_string()).unwrap();
        let mut c = Self::command(dir);
        c.arg("--fake-model").arg(dir.join("service.json")).arg("service").stderr(std::process::Stdio::piped());
        let mut child = c.spawn().unwrap();
        let mut lines = std::io::BufReader::new(child.stderr.take().unwrap()).lines().map_while(Result::ok);
        assert!(lines.any(|l| l.contains("service running")));
        std::thread::spawn(move || lines.for_each(drop));
        Service { child, dir: dir.into() }
    }
    fn command(dir: &std::path::Path) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(dir.join("data")).arg("--scratch-dir").arg(dir.join("scratch")).current_dir(dir.join("ws")).env_remove("STEWPOT_REMOTE").stdin(std::process::Stdio::null());
        c
    }
    fn say(&self, args: &[&str]) -> (bool, String) {
        let o = Self::command(&self.dir).args(args).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }
    fn request(&self, not: &str) -> Value {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let (_, all) = self.say(&["approvals", "list", "--json"]);
            let v: Value = serde_json::from_str(&all).unwrap_or_default();
            if v[0]["request_id"].as_str().is_some_and(|id| id != not) {
                return v[0].clone();
            }
            assert!(Instant::now() < until, "no request: {all}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn a_schedule_is_managed_and_its_requests_answered_from_the_command_line() {
    let edit = |f: &str, s: &str| json!({"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": f, "new_string": s}}]});
    let dir = tempfile::tempdir().unwrap();
    let s = Service::start(dir.path(), json!({"steps": [edit("a.txt", "one\u{202e}two\n"), edit("b.txt", "x\n"), {"text": "all done"}]}));
    let ok = |args: &[&str]| { let (ok, t) = s.say(args); assert!(ok, "{t}"); t };
    let no = |args: &[&str]| { let (ok, t) = s.say(args); assert!(!ok, "{t}"); t };

    let t = ok(&["schedules", "add", "nightly", "Tidy up.", "--cron", "0 3 * * *", "--zone", "Asia/Kolkata"]);
    assert!(t.contains("\"0 3 * * *\", Asia/Kolkata time") && t.contains("does     Tidy up.") && t.contains("has not run yet"), "{t}");
    assert!(no(&["schedules", "add", "nightly", "x", "--every", "1h"]).contains("already exists"));
    assert!(no(&["schedules", "add", "never", "x"]).contains("say when"));
    assert!(no(&["schedules", "add", "x", "x", "--at", "2027-03-28 02:30", "--zone", "Europe/Berlin"]).contains("skip"));
    // Changing one thing leaves the others.
    let t = ok(&["schedules", "change", "nightly", "--overlap", "queue", "--mode", "plan"]);
    assert!(t.contains("0 3 * * *") && t.contains("Tidy up.") && t.contains("wait for the last run") && t.contains("mode     plan"), "{t}");
    ok(&["schedules", "change", "nightly", "--mode", "manual", "--at", "2099-01-31 18:00", "--zone", "UTC"]);
    let l: Value = serde_json::from_str(&ok(&["schedules", "list", "--json"])).unwrap();
    assert_eq!((&l[0]["spec"]["when"], &l[0]["spec"]["overlap"]), (&json!("once:2099-01-31T18:00:00Z"), &json!("queue")));

    let t = ok(&["schedules", "run", "nightly"]);
    assert!(t.contains("runs it in session"), "{t}");
    let first = s.request("");
    let id = first["request_id"].as_str().unwrap();
    let t = ok(&["approvals"]);
    assert!(t.contains("schedule:nightly wants to use core.edit") && t.contains("one<202e>two") && t.contains("waits:   until") && t.contains(id), "{t}");

    // Only a person at a terminal answers.
    let mut c = Service::command(dir.path());
    let mut c = c.args(["approvals", "answer", id]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let _ = c.stdin.take().unwrap().write_all(b"y\n");
    let o = c.wait_with_output().unwrap();
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("needs you at a terminal"));
    let dir2 = dir.path().to_path_buf();
    let term = |id: &str| {
        // `start_in` keeps its folder, so give it a link to the shared one.
        let d = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(dir2.join("data"), d.path().join("data")).unwrap();
        start_in(d, json!({"steps": []}), &["approvals", "answer", id])
    };
    let mut t = term(id);
    let asked = t.wait("decide later");
    assert!(asked.contains("one<202e>two") && asked.contains("a.txt"), "{asked}");
    t.press("maybe\r");
    std::thread::sleep(Duration::from_millis(200));
    t.press("\r");
    t.wait("Left open.");
    assert_eq!(t.exit(), 0);
    assert!(!dir.path().join("ws/a.txt").exists());
    let mut t = term(id);
    t.wait("decide later");
    t.press("y\r");
    t.wait("Allowed once.");
    let second = s.request(id);
    assert!(dir.path().join("ws/a.txt").exists() && !dir.path().join("ws/b.txt").exists());
    let mut t = term(id);
    t.wait("no open request has the ID");
    assert_eq!(t.exit(), 1);
    let mut t = term(second["request_id"].as_str().unwrap());
    t.wait("decide later");
    t.press("n\r");
    t.wait("Rejected.");
    assert!(!dir.path().join("ws/b.txt").exists());

    assert!(ok(&["schedules", "show", "nightly"]).contains("started"));
    // As if an agent that had read untrusted content had proposed it.
    assert!(!ok(&["schedules", "list"]).contains("untrusted content"));
    let file = dir.path().join("data/schedules.json");
    let mut all: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    all["schedules"][0]["info"]["untrusted"] = json!([{"kind": "mcp_server", "name": "github"}]);
    std::fs::write(&file, all.to_string()).unwrap();
    let t = ok(&["schedules", "change", "nightly", "--after-untrusted", "ask"]);
    assert!(t.contains("untrusted content may be behind it: the MCP server github") && t.contains("risky calls ask you"), "{t}");
    assert!(ok(&["schedules", "list"]).contains("untrusted content may be behind it"));
    assert!(no(&["schedules", "change", "nightly", "--after-untrusted", "review"]).contains("less strict"));
    let t = ok(&["schedules", "change", "nightly", "--max-cost", "0.5", "--max-tokens", "9000"]);
    assert!(t.contains("at most 0.5 US dollars, 9000 tokens"), "{t}");
    let t = ok(&["schedules", "change", "nightly", "--max-cost", "none"]);
    assert!(t.contains("at most 9000 tokens"), "{t}");
    assert!(no(&["schedules", "change", "nightly", "--max-tokens", "lots"]).contains("write a number, or none"));
    ok(&["schedules", "remove", "nightly"]);
    assert!(ok(&["schedules", "list"]).contains("no schedules"));
}

/// A program that Stewpot starts can make its own terminal, and still not answer, even outside the
/// sandbox.
#[test]
fn what_stewpot_started_cannot_answer_a_request() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    if Command::new("python3").arg("--version").output().is_err() {
        return;
    }
    std::fs::create_dir_all(p.join("data")).unwrap();
    let edit = json!({"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "a.txt", "new_string": "x\n"}}]});
    let s = Service::start(p, json!({"steps": [edit]}));
    s.say(&["schedules", "add", "one", "go", "--every", "9h"]);
    s.say(&["schedules", "run", "one"]);
    let id = s.request("")["request_id"].as_str().unwrap().to_string();
    let exe = env!("CARGO_BIN_EXE_stewpot");
    let py = format!("import pty\ndef read(fd):\n    import os\n    d = os.read(fd, 1024)\n    open({:?}, 'ab').write(d)\n    return d\npty.spawn([{exe:?}, '--data-dir', {:?}, 'approvals', 'answer', {id:?}], read)\n", p.join("said"), p.join("data"));
    std::fs::write(p.join("try.py"), py).unwrap();
    std::fs::create_dir_all(p.join("other")).unwrap();
    std::fs::write(p.join("other/config.toml"), format!("[[hooks]]\nevent = \"stop\"\ncommand = \"python3 {} < /dev/null\"\nsandbox = {{ off = true }}\n", p.join("try.py").display())).unwrap();
    std::fs::write(p.join("run.json"), json!({"steps": [{"text": "hi"}]}).to_string()).unwrap();
    let o = Command::new(exe).arg("--data-dir").arg(p.join("other")).arg("--scratch-dir").arg(p.join("scratch2")).arg("--fake-model").arg(p.join("run.json"))
        .args(["run", "hello"]).current_dir(p.join("ws")).stdin(std::process::Stdio::null()).output().unwrap();
    let said = std::fs::read_to_string(p.join("said")).unwrap_or_default();
    assert!(said.contains("a command that Stewpot started cannot answer"), "{said}\n{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(s.request("")["request_id"], id.as_str());
}

/// What is asked about is all there on the screen, and a key in the message that is typed is not let through
/// without a word (REV-6, REV-7).
#[test]
fn a_commit_shows_every_line_and_looks_at_the_message() {
    let hides = "# \u{1b}]\nevil()\n# \u{7}\nfine()\n";
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(dir.path().join("home")).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let home = dir.path().join("home");
    let git = |args: &[&str]| {
        let o = Command::new("git").args(args).current_dir(&ws).env("HOME", &home).env("GIT_CONFIG_NOSYSTEM", "1").output().unwrap();
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    git(&["init", "-q", "-b", "work"]);
    git(&["config", "user.name", "Ada"]);
    git(&["config", "user.email", "ada@example.org"]);
    let make = json!({"steps": [{"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "a.py", "new_string": hides}}]}, {"text": "made"}]});
    let mut t = start_in(dir, make, &["run", "--approve-all", "go"]);
    assert_eq!(t.exit(), 0, "{}", t.text());

    let mut t = start_in(t.dir, json!({"steps": []}), &["review", "commit", "last", "a.py"]);
    let seen = t.wait("Message [");
    for line in ["+# <1b>]", "+evil()", "+# <7>", "+fine()"] {
        assert!(seen.contains(line), "no {line} on:\n{seen}");
    }
    t.press(&format!("use {}{}\r", "sk-ant-", "api03-Zm9vYmFyYmF6cXV4MTIzNDU2Nzg5MGFiY2RlZg"));
    let asked = t.wait("Commit it all the same?");
    assert!(asked.contains("Warning: The message holds something that looks like a key"), "{asked}");
    t.press("n\r");
    assert_eq!(t.exit(), 0);
    assert!(t.text().contains("Nothing was committed"));

    let mut t = start_in(t.dir, json!({"steps": []}), &["review", "commit", "last", "a.py"]);
    t.wait("Message [Add a.py]");
    t.press("\r");
    t.wait("Commit? [y/N]");
    t.press("y\r");
    assert_eq!(t.exit(), 0, "{}", t.text());
    assert_eq!((git(&["log", "--format=%an %s"]).as_str(), git(&["show", "HEAD:a.py"]).as_str()), ("Ada Add a.py\n", hides));
}

/// A theme holds from the moment it is chosen, and the next time.
#[test]
fn a_theme_is_kept() {
    let mut t = start(json!({"steps": [{"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "exit 3"}}]}, {"text": "hello"}]}), &[]);
    t.wait("What should Stewpot do?");
    t.press("/theme light-high-contrast\r");
    t.wait("cargo test");
    t.press("/vision red-green\r");
    std::thread::sleep(Duration::from_millis(300));
    t.press("/quit\r");
    assert_eq!(t.exit(), 0);
    assert_eq!(std::fs::read_to_string(t.dir.path().join("data/terminal.json")).unwrap(), "{\n  \"theme\": \"light-high-contrast\",\n  \"color_vision\": \"red-green\"\n}\n");
    let mut t = start_in(t.dir, json!({"steps": []}), &["theme"]);
    assert_eq!(t.exit(), 0);
    assert!(t.text().contains("Theme light-high-contrast, color vision red-green"), "{}", t.text());
    // The added line of the sample is on blue: light, high contrast, red-green.
    let s = t.screen.lock().unwrap();
    let row = (0..40).find(|r| s.screen().contents_between(*r, 0, *r, 60).contains("+ let total")).unwrap();
    assert_eq!(s.screen().cell(row, 6).unwrap().bgcolor(), vt100::Color::Idx(189));
}

/// The user's own colours are on the screen, and when they are gone the usual ones are, with a word about it.
#[test]
fn a_theme_of_the_user_is_shown_and_missed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("data/themes/dusk.toml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "name = \"Dusk\"\nbase = \"dark\"\n[colors]\nadded_line = \"#00005f\"\nadded_word = \"#00005f\"\n").unwrap();
    let added = |t: &Term| {
        let s = t.screen.lock().unwrap();
        let row = (0..40).rev().find(|r| s.screen().contents_between(*r, 0, *r, 60).contains("+ let total")).unwrap();
        let color = s.screen().cell(row, 6).unwrap().bgcolor();
        color
    };
    let mut t = start_in(dir, json!({"steps": []}), &[]);
    t.wait("What should Stewpot do?");
    t.press("/theme pink\r");
    t.wait("there is no theme pink. There are auto, light");
    t.press("/theme\r");
    t.wait("Dusk, dark");
    t.press("\x1b");
    std::thread::sleep(Duration::from_millis(300));
    t.press("/theme dusk\r");
    t.wait("cargo test");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(added(&t), vt100::Color::Idx(17), "{}", t.text());
    t.press("/quit\r");
    assert_eq!(t.exit(), 0);
    let mut t = start_in(t.dir, json!({"steps": []}), &["theme"]);
    assert_eq!(t.exit(), 0);
    assert!(t.text().contains("Theme dusk, color vision default") && t.text().contains("dusk: Dusk, dark"), "{}", t.text());
    assert_eq!(added(&t), vt100::Color::Idx(17));
    std::fs::remove_file(t.dir.path().join("data/themes/dusk.toml")).unwrap();
    let mut t = start_in(t.dir, json!({"steps": []}), &[]);
    t.wait("What should Stewpot do?");
    assert_eq!(t.text().matches("Your theme dusk is not there any more").count(), 1, "{}", t.text());
    t.press("/quit\r");
    assert_eq!(t.exit(), 0);
}

/// One pixel.
fn png() -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABc3UBGAAAAABJRU5ErkJggg==").unwrap()
}

/// What a terminal sends for a dropped file becomes a file. A path among other words stays text.
/// Nothing here presses ctrl+v: that would read the clipboard of whoever runs the tests.
#[test]
fn a_dropped_file_is_attached() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    std::fs::write(dir.path().join("data/config.toml"), "[attachments.models]\n\"fake/*\" = [\"image\"]\n").unwrap();
    let shot = dir.path().join("my shot.png");
    std::fs::write(&shot, png()).unwrap();
    let path = shot.display().to_string().replace(' ', "\\ ");
    let mut t = start_in(dir, json!({"steps": [{"text": "a dot"}]}), &[]);
    t.wait("What should Stewpot do?");
    t.press(&format!("\x1b[200~{path}\x1b[201~"));
    t.wait("[Image #1]");
    t.press("\x7f\x7f");
    std::thread::sleep(Duration::from_millis(300));
    assert!(!t.text().contains("[Image"), "it goes as a whole:\n{}", t.text());
    t.press("what is this? ");
    t.press(&format!("\x1b[200~{path}\x1b[201~"));
    t.wait("what is this? [Image #1]");
    t.press("\r");
    let end = t.wait("a dot");
    assert!(end.contains("❯ what is this? [Image #1]"), "{end}");
    t.press("/quit\r");
    assert_eq!(t.exit(), 0);
    let log = std::fs::read_dir(t.dir.path().join("data/sessions")).unwrap().next().unwrap().unwrap().path().join("events.jsonl");
    assert!(std::fs::read_to_string(log).unwrap().contains("\"name\":\"my shot.png\""));
}

/// A folder whose user lets agents edit, with a home of its own.
fn may_edit() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for d in ["ws", "home", "data"] {
        std::fs::create_dir_all(dir.path().join(d)).unwrap();
    }
    std::fs::write(dir.path().join("ws/old.txt"), "old\n").unwrap();
    std::fs::write(dir.path().join("data/config.toml"), "[[allow]]\nid = \"edit\"\nmatch = \"tool\"\ntool = \"core.edit\"\n").unwrap();
    dir
}

/// The commands of the box, on one session: ask on the side, see what was used, comment on a change and send
/// it, go back, and fork.
#[test]
fn what_the_program_can_do_can_be_done_in_the_interface() {
    let script = json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "new.txt", "new_string": "one\ntwo\n"}}]},
        {"text": "Made it."},
        {"text": "For **fun**."},
        {"text": "I read your comment."}
    ]});
    let mut t = start_in(may_edit(), script, &[]);
    let new = t.dir.path().join("ws/new.txt");
    t.wait("What should Stewpot do?");
    t.press("make it\r");
    t.wait("Made it.");
    assert!(new.exists());

    t.press("/btw why?\r");
    let shown = t.wait("The agent sees neither");
    assert!(shown.contains("Asked on the side: why?") && shown.contains("For fun."), "{shown}");
    t.press("/usage\r");
    let shown = t.wait("Context");
    assert!(shown.contains("fake/fake-model, side questions  1 request") && shown.contains("2 requests"), "{shown}");
    t.press("/context\r");
    let shown = t.wait("tokens, estimated");
    assert!(shown.contains("%  descriptions of tools") && shown.contains("results of core.edit"), "{shown}");
    t.press("/inbox\r");
    t.wait("Nothing waits for you.");

    t.press("/review\r");
    t.wait("What the session changed");
    t.press("\r");
    let shown = t.wait("❯ /comment new.txt:");
    assert!(shown.contains("1 + one") && shown.contains("2 + two"), "{shown}");
    t.press("2 a better word\r");
    t.wait("Noted for new.txt:2: two");
    t.press("/review\r");
    t.wait("❯ Send 1 comment");
    t.press("\r");
    t.wait("I read your comment.");
    t.wait("What should Stewpot do?");

    t.press("/rewind\r");
    let shown = t.wait("❯ Before new.txt");
    assert!(shown.contains("make it"), "{shown}");
    t.press("\r");
    t.wait("❯ No ");
    let shown = t.wait("would be removed: new.txt");
    assert!(new.exists() && shown.contains("Go back to there?"), "{shown}");
    // Enter alone is a no.
    t.press("\r");
    t.wait("Nothing was changed.");
    assert!(new.exists());
    t.press("/rewind\r");
    t.wait("❯ Before new.txt");
    t.press("\r");
    t.wait("❯ No ");
    t.press("\x1b[B\r");
    t.wait("The conversation goes on here.");
    assert!(!new.exists());

    t.press("/fork\r");
    t.wait("This is a new session");
    t.press("/model\r");
    t.wait("❯ fake/fake-model");
    t.press("\x1b");
    std::thread::sleep(Duration::from_millis(200));
    t.press("/quit\r");
    assert_eq!(t.exit(), 0);
}

/// A copy is looked at, brought back and deleted from the list, and each step that changes something asks.
#[test]
fn copies_are_brought_back_and_deleted_in_the_interface() {
    let script = json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "new.txt", "new_string": "from the copy\n"}}]},
        {"text": "Made it."}
    ]});
    let mut t = start_in(may_edit(), script, &["run", "--own-copy"]);
    let new = t.dir.path().join("ws/new.txt");
    t.wait("What should Stewpot do?");
    t.press("make it\r");
    t.wait("Made it.");
    let choose = |t: &mut Term, down: usize| {
        t.press("/copies\r");
        t.wait("Copies of this project");
        t.press("\r");
        t.wait("With this copy");
        t.press(&("\x1b[B".repeat(down) + "\r"));
    };
    choose(&mut t, 0);
    t.wait("1 + from the copy");
    assert!(!new.exists());
    choose(&mut t, 1);
    let shown = t.wait("Bring this back into the project?");
    assert!(shown.contains("would be created: new.txt") && shown.contains("Changes 1 file there"), "{shown}");
    assert!(!new.exists());
    t.press("\x1b[B\r");
    t.wait("The copy is still there.");
    assert_eq!(std::fs::read_to_string(&new).unwrap(), "from the copy\n");
    choose(&mut t, 2);
    t.wait("Delete this copy?");
    t.press("\r");
    t.wait("Nothing was changed.");
    t.press("/quit\r");
    assert_eq!(t.exit(), 0);
}

/// A push from the command line (REV-11): it shows where to and what, and asks. The server is a folder
/// behind a stand-in `ssh`, and GitHub a stand-in `gh`.
#[test]
fn a_push_is_shown_and_asks_a_person() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let p = std::fs::canonicalize(dir.path()).unwrap();
    for d in ["ws", "home", "bin", "data"] {
        std::fs::create_dir_all(p.join(d)).unwrap();
    }
    std::fs::write(p.join("home/.gitconfig"), "[user]\n\tname = Ada\n\temail = ada@example.org\n").unwrap();
    let script = |name: &str, text: String| {
        std::fs::write(p.join("bin").join(name), format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(p.join("bin").join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    script("ssh", format!("for a in \"$@\"; do last=$a; done; w=${{last%% *}}; exec git \"${{w#git-}}\" '{}'", p.join("b.git").display()));
    let opened = r#"{"number": 7, "title": "Two", "state": "open", "html_url": "https://github.invalid/a/b/pull/7", "head": {"ref": "work", "sha": "0000000000000000000000000000000000000000", "repo": {"full_name": "a/b"}}, "base": {"ref": "main"}}"#;
    script("gh", format!("case \"$*\" in *POST*) cat > \"$HOME/body\"; echo '{opened}';; *) echo '[]';; esac"));
    let sh = |text: &str| {
        let o = Command::new("sh").args(["-ec", text]).current_dir(p.join("ws")).env("HOME", p.join("home")).env("GIT_CONFIG_NOSYSTEM", "1").output().unwrap();
        assert!(o.status.success(), "{text}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    sh("git init -q -b main; echo 1 > a; git add a; git commit -qm one; git clone -q --bare . ../b.git; git remote add origin git@github.invalid:a/b.git; git checkout -q -b work; echo 2 > a; git commit -qam Two");
    let on = || sh("git -C ../b.git for-each-ref --format='%(refname:short) %(subject)'");
    let mut t = start_in(dir, json!({"steps": [{"text": "hello"}]}), &["run", "--plain", "hello"]);
    assert_eq!(t.exit(), 0, "{}", t.text());

    // Without a person at a terminal it does not even ask the server.
    for args in [&["review", "push"][..], &["review", "pr"], &["review", "checks"]] {
        let o = Command::new(env!("CARGO_BIN_EXE_stewpot")).arg("--data-dir").arg(p.join("data")).args(args).current_dir(p.join("ws")).env("HOME", p.join("home")).env("PATH", p.join("bin")).stdin(std::process::Stdio::null()).output().unwrap();
        assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("at a terminal"), "{o:?}");
    }
    let mut again = |args: &[&str], keys: &[(&str, &str)]| {
        let dir = std::mem::replace(&mut t.dir, tempfile::tempdir().unwrap());
        t = start_in(dir, json!({"steps": []}), args);
        for (want, keys) in keys {
            t.wait(want);
            t.press(keys);
        }
        assert_eq!(t.exit(), 0, "{}", t.text());
        t.text()
    };
    let said = again(&["review", "push"], &[("Push? [y/N]", "\r")]);
    assert!(said.contains("To a/b on github.invalid (git@github.invalid:a/b.git)") && said.contains("Branch work, which is new there") && said.contains("Two  by Ada <ada@example.org>") && said.contains("Nothing was pushed"), "{said}");
    assert_eq!(on(), "main one\n");
    let said = again(&["review", "pr", "--draft"], &[("Title [Two]:", "Mine\r"), ("Push and open it? [y/N]", "y\r")]);
    assert!(said.contains("opened pull request 7: https://github.invalid/a/b/pull/7"), "{said}");
    assert_eq!(on(), "main one\nwork Two\n");
    let body: Value = serde_json::from_str(&std::fs::read_to_string(p.join("home/body")).unwrap()).unwrap();
    assert!(body["title"] == "Mine" && body["draft"] == true, "{body}");
    let said = again(&["review", "checks"], &[]);
    assert!(said.contains("There is no pull request for work on github.invalid/a/b"), "{said}");
}

/// A computer with a recorder and a program for speech that stand in for real ones. No microphone is used.
fn with_dictation(more: &str) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().canonicalize().unwrap();
    for d in ["ws", "data"] {
        std::fs::create_dir_all(at.join(d)).unwrap();
    }
    let samples: Vec<u8> = (0..16_000).map(|i| ((f64::from(i) * 0.2).sin() * 9000.0) as i16).flat_map(i16::to_le_bytes).collect();
    std::fs::write(at.join("tone.wav"), stewpot_core::dictation::sound::wav(16_000, &samples)).unwrap();
    let script = |name: &str, text: String| {
        std::fs::write(at.join(name), format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(at.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    script("recorder", format!("trap 'exit 0' INT\ncat {0}/tone.wav\necho $$ >> {0}/pids\nwhile :; do sleep 0.05; done", at.display()));
    script("whisper", "echo ' /quit the parser is broken, please fix it.'".into());
    let config = more.replace("AT", &at.display().to_string()) + &format!("[dictation.recorder]\ncommand = \"{}/recorder\"\n", at.display());
    std::fs::write(at.join("data/config.toml"), config).unwrap();
    dir
}

/// Turns every recording into the same words.
fn speech_server() -> (String, Arc<Mutex<Vec<usize>>>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (url, seen) = (format!("http://{}", l.local_addr().unwrap()), Arc::new(Mutex::new(vec![])));
    let log = seen.clone();
    std::thread::spawn(move || {
        for sock in l.incoming() {
            let (mut sock, mut buf, mut chunk) = (sock.unwrap(), vec![], [0u8; 8192]);
            while !buf.ends_with(b"--\r\n") {
                match sock.read(&mut chunk) {
                    Ok(n @ 1..) => buf.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            log.lock().unwrap().push(buf.len());
            let _ = write!(sock, "HTTP/1.1 200 OK\r\ncontent-length: 26\r\nconnection: close\r\n\r\n{{\"text\":\"from the server\"}}");
        }
    });
    (url, seen)
}

fn recorders(t: &Term) -> Vec<i32> {
    std::fs::read_to_string(t.dir.path().join("pids")).unwrap_or_default().lines().map(|l| l.parse().unwrap()).collect()
}

fn gone(pid: i32) {
    let until = Instant::now() + Duration::from_secs(10);
    // SAFETY: signal 0 only asks.
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(Instant::now() < until, "the recorder still runs");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// DIC-5, DIC-6: speak, correct, send; throw a recording away; and the recorder ends with Stewpot.
#[test]
fn what_is_said_becomes_text_in_the_box() {
    let mut t = start_in(with_dictation("[dictation]\ncommand = \"AT/whisper\"\nargs = [\"{file}\"]\n"), json!({"steps": [{"text": "Fixed."}]}), &[]);
    t.wait("What should Stewpot do?");
    t.press("Look: \x14");
    assert!(t.wait("● Listening 0:0").contains("to whisper"));
    t.wait("Listening 0:01");
    records(&t, 1);
    t.press("\r");
    let end = t.wait("the parser is broken");
    assert!(end.contains("Look: quit the parser is broken, please fix it.") && !end.contains("Listening") && !end.contains("Simmering"), "it waits in the box: {end}");
    gone(recorders(&t)[0]);
    // At the start of the box it is no command either.
    t.press("\x15/dictate\r");
    t.wait("● Listening 0:01");
    records(&t, 2);
    t.press("\x14");
    t.wait("❯ quit the parser is broken");
    // Thrown away.
    t.press("\x15\x14");
    t.wait("● Listening");
    records(&t, 3);
    t.press("\x1b");
    t.wait("What should Stewpot do?");
    gone(recorders(&t)[2]);
    t.press("\x14");
    t.wait("● Listening");
    records(&t, 4);
    // SAFETY: the process is ours and not waited for yet.
    unsafe { libc::kill(t.child.0.id() as i32, libc::SIGTERM) };
    t.exit();
    gone(recorders(&t)[3]);
    let log = std::fs::read_dir(t.dir.path().join("data/sessions")).unwrap().next().unwrap().unwrap().path().join("events.jsonl");
    assert!(!std::fs::read_to_string(log).unwrap().contains("parser"), "nothing of it is in the log");
}

/// DIC-3: before the first sound goes to a server the user is asked, and told which one.
#[test]
fn a_server_gets_nothing_without_a_yes() {
    let (url, seen) = speech_server();
    // Not a loopback address by its name, so it counts as elsewhere. The connection itself fails.
    let far = url.replace("127.0.0.1", "speech.invalid");
    let mut t = start_in(with_dictation(&format!("[dictation]\nbase_url = \"{far}\"\nmodel = \"m\"\n")), json!({"steps": []}), &[]);
    t.wait("What should Stewpot do?");
    t.press("\x14");
    t.wait("What you say goes to speech.invalid");
    t.press("\r");
    t.wait("Nothing was changed.");
    assert!(recorders(&t).is_empty(), "the microphone stays off");
    t.press("\x14");
    t.wait("Agree, and listen");
    std::thread::sleep(Duration::from_millis(200));
    t.press("\x1b[B\r");
    t.wait("● Listening");
    t.press("\x1b");
    t.wait("What should Stewpot do?");
    std::thread::sleep(Duration::from_millis(300));
    let before = recorders(&t).len();
    t.press("\x14");
    t.wait("● Listening 0:01");
    records(&t, before + 1);
    t.press("\x14");
    t.wait("speech.invalid cannot be reached");
    assert!(seen.lock().unwrap().is_empty());
    // On this computer nobody has to be asked.
    let mut t = start_in(with_dictation(&format!("[dictation]\nbase_url = \"{url}\"\nmodel = \"m\"\n")), json!({"steps": []}), &[]);
    t.wait("What should Stewpot do?");
    t.press("\x14");
    t.wait("● Listening 0:01");
    records(&t, 1);
    t.press("\x14");
    t.wait("❯ from the server");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn it_says_why_nobody_can_listen() {
    let dir = tempfile::tempdir().unwrap();
    let mut t = start_in(dir, json!({"steps": []}), &[]);
    t.wait("What should Stewpot do?");
    t.press("\x14");
    t.wait("dictation is not set up");
    let dir = with_dictation("[dictation]\ncommand = \"AT/whisper\"\nargs = [\"{file}\"]\n");
    std::fs::remove_file(dir.path().join("recorder")).unwrap();
    let mut t = start_in(dir, json!({"steps": []}), &[]);
    t.wait("What should Stewpot do?");
    t.press("\x14");
    t.wait("recorder is not there");
}

/// DIC-5: who still speaks when the recorder ends presses enter for "done". It sends nothing.
#[test]
fn enter_sends_no_words_that_nobody_read() {
    let mut t = start_in(with_dictation("[dictation]\ncommand = \"AT/whisper\"\nargs = [\"{file}\"]\n"), json!({"steps": [{"text": "Fixed."}]}), &[]);
    t.wait("What should Stewpot do?");
    for (n, key) in ["\r", "\x14"].into_iter().enumerate() {
        t.press("\x14");
        t.wait("● Listening");
        records(&t, n + 1);
        // SAFETY: a stand-in that this test started, and that still runs.
        unsafe { libc::kill(recorders(&t)[n], libc::SIGKILL) };
        t.wait("The recording ended by itself");
        t.press(key);
        t.wait("shift+tab changes mode");
        std::thread::sleep(Duration::from_millis(500));
        let shown = t.text();
        assert!(shown.contains("❯ quit the parser is broken") && !shown.contains("Fixed.") && !shown.contains("Listening"), "{shown}");
        if n == 0 {
            t.press("\x15");
        }
    }
    assert_eq!(recorders(&t).len(), 2);
    // Another key says that somebody looks.
    t.press("\x15\x14");
    t.wait("● Listening");
    records(&t, 3);
    // SAFETY: as above.
    unsafe { libc::kill(recorders(&t)[2], libc::SIGKILL) };
    t.wait("The recording ended by itself");
    t.press("!\r");
    t.wait("Fixed.");
}

/// DIC-6: an update puts another file in the place of the program that runs. Linux then calls the old one deleted.
#[test]
fn a_recorder_starts_also_after_an_update() {
    let dir = with_dictation("[dictation]\ncommand = \"AT/whisper\"\nargs = [\"{file}\"]\n");
    let own = dir.path().join("own");
    std::fs::create_dir(&own).unwrap();
    let own = own.join("stewpot");
    let put = || std::fs::hard_link(env!("CARGO_BIN_EXE_stewpot"), &own).or_else(|_| std::fs::copy(env!("CARGO_BIN_EXE_stewpot"), &own).map(drop)).unwrap();
    put();
    let mut t = start_in(dir, json!({"steps": []}), &[]);
    t.wait("What should Stewpot do?");
    std::fs::remove_file(&own).unwrap();
    put();
    t.press("\x14");
    t.wait("● Listening");
    records(&t, 1);
}

/// A recorder that writes into a file and has a part that does not end when it is asked to. By itself it all ends
/// after half a minute, so that a failing test leaves nothing.
fn stubborn(dir: &tempfile::TempDir, config: &str) {
    let at = dir.path().canonicalize().unwrap();
    let a = at.display();
    let wait = "i=0; while [ $i -lt 600 ]; do i=$((i+1)); sleep 0.05; done";
    let script = format!("#!/bin/sh\ntrap 'exit 0' INT\n(trap '' INT TERM HUP; {wait}) &\necho $! >> {a}/pids\ncp {a}/tone.wav \"$1\"\necho \"$1\" >> {a}/where\necho $$ >> {a}/pids\n{wait}\n");
    std::fs::write(at.join("recorder"), script).unwrap();
    let all = format!("{config}[dictation.recorder]\ncommand = \"{a}/recorder\"\nargs = [\"{{file}}\"]\n").replace("AT", &a.to_string());
    std::fs::write(at.join("data/config.toml"), all).unwrap();
}

fn records(t: &Term, n: usize) -> (Vec<i32>, std::path::PathBuf) {
    // A busy Mac takes seconds to look at a new program before it starts.
    let until = Instant::now() + Duration::from_secs(40);
    while recorders(t).len() < n {
        assert!(Instant::now() < until, "nothing records");
        std::thread::sleep(Duration::from_millis(20));
    }
    let all = std::fs::read_to_string(t.dir.path().join("where")).unwrap_or_default();
    (recorders(t), std::path::Path::new(all.lines().last().unwrap_or("/x")).parent().unwrap().to_path_buf())
}

/// DIC-6: killed, or with its window closed, Stewpot can do nothing any more. The microphone goes off all the same.
#[test]
fn a_recorder_ends_however_stewpot_does() {
    const PROGRAM: &str = "[dictation]\ncommand = \"AT/whisper\"\nargs = [\"{file}\"]\n";
    for signal in [libc::SIGKILL, libc::SIGHUP] {
        let dir = with_dictation(PROGRAM);
        stubborn(&dir, PROGRAM);
        let mut t = start_in(dir, json!({"steps": []}), &[]);
        t.wait("What should Stewpot do?");
        t.press("\x14");
        t.wait("● Listening");
        let (pids, folder) = records(&t, 2);
        assert!(folder.exists());
        // SAFETY: the process is ours and not waited for yet.
        unsafe { libc::kill(t.child.0.id() as i32, signal) };
        t.exit();
        pids.into_iter().for_each(gone);
        let until = Instant::now() + Duration::from_secs(5);
        while folder.exists() {
            assert!(Instant::now() < until, "the recording is still there");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// DIC-5: the keys that end a recording work while something else waits for the other computer.
#[test]
fn a_recording_ends_while_the_other_computer_is_silent() {
    let config = "[dictation]\ncommand = \"AT/whisper\"\nargs = [\"{file}\"]\n";
    let dir = with_dictation(config);
    let p = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(p.join("there")).unwrap();
    std::fs::copy(p.join("data/config.toml"), p.join("there/config.toml")).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let there = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(p.join("there")).arg("--scratch-dir").arg(p.join("there-scratch")).stdin(std::process::Stdio::null());
        c
    };
    std::fs::write(p.join("there.json"), json!({"steps": []}).to_string()).unwrap();
    let mut c = there();
    c.arg("--fake-model").arg(p.join("there.json")).args(["service", "--web", &format!("127.0.0.1:{port}")]);
    let service = Program(c.stderr(std::process::Stdio::null()).spawn().unwrap());
    let link = std::iter::repeat_with(|| {
        std::thread::sleep(Duration::from_millis(100));
        there().args(["web", "login"]).output().unwrap()
    }).take(100).find(|o| o.status.success()).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
    c.arg("--data-dir").arg(p.join("data")).args(["connect", "--name", "pot", "--folder"]).arg(p.join("ws"));
    let mut c = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).spawn().unwrap();
    c.stdin.take().unwrap().write_all(&link.stdout).unwrap();
    assert!(c.wait().unwrap().success());

    let mut t = start_in(dir, json!({"steps": []}), &["--remote"]);
    t.wait("What should Stewpot do?");
    t.press("\x14");
    t.wait("Agree, and listen");
    std::thread::sleep(Duration::from_millis(200));
    t.press("\x1b[B\r");
    // SAFETY: the process is ours and not waited for yet.
    let service = |signal| unsafe { libc::kill(service.0.id() as i32, signal) };
    // Without a key, the recorder ends by itself.
    for (n, (key, then)) in [("\x1b", "Waiting for an answer"), ("", "Writing it down"), ("\r", "Writing it down"), ("\x03", "Stopped waiting")].into_iter().enumerate() {
        t.wait("● Listening");
        records(&t, n + 1);
        service(libc::SIGSTOP);
        // Another mode has to be asked for there, and nobody answers.
        t.press("\x1b[Z");
        std::thread::sleep(Duration::from_millis(400));
        assert!(t.text().contains("● Listening"), "{}", t.text());
        if key.is_empty() {
            // SAFETY: a stand-in that this test started, and that still runs.
            unsafe { libc::kill(*recorders(&t).last().unwrap(), libc::SIGKILL) };
        }
        t.press(key);
        let begun = Instant::now();
        let shown = t.wait(then);
        assert!(!shown.contains("● Listening"), "{shown}");
        gone(*recorders(&t).last().unwrap());
        assert!(begun.elapsed() < Duration::from_secs(5), "{key:?}");
        service(libc::SIGCONT);
        // Until the words are there, nothing new begins.
        t.wait(if then == "Writing it down" { "the parser is broken" } else { "What should Stewpot do?" });
        t.wait(if key.is_empty() { "The recording ended by itself" } else { "shift+tab changes mode" });
        t.press("\x15\x14");
    }
    t.wait("● Listening");
    records(&t, 5);
    service(libc::SIGSTOP);
    t.press("\x1b[Z");
    std::thread::sleep(Duration::from_millis(400));
    // SAFETY: as above.
    unsafe { libc::kill(t.child.0.id() as i32, libc::SIGTERM) };
    let pid = recorders(&t)[4];
    let begun = Instant::now();
    gone(pid);
    assert!(begun.elapsed() < Duration::from_secs(5));
    service(libc::SIGCONT);
    assert_eq!(t.exit(), 2);
}

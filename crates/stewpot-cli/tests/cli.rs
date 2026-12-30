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
        c.arg("--data-dir").arg(p.join("data")).arg("--scratch-dir").arg(p.join("scratch")).arg("--copies-dir").arg(p.join("copies")).arg("--fake-model").arg(p.join("script.json"));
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

/// `ls` runs without a question, and an `ls` that the project brought does not (POL-4).
#[cfg(unix)]
#[test]
fn a_program_of_the_project_with_a_known_name_asks() {
    use std::os::unix::fs::PermissionsExt;
    let usual = std::env::var("PATH").unwrap();
    for (mode, command, first, asks) in ["plan", "auto"].into_iter().flat_map(|m| [(m, "ls", "", false), (m, "./bin/ls", "", true), (m, "ls", "bin:", true), (m, "ls", "WS/bin:", true)]) {
        let f = Fixture::new(json!({"steps": [{"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": command}}]}, {"text": "ok"}]}));
        std::fs::create_dir(f.ws().join("bin")).unwrap();
        std::fs::write(f.ws().join("bin/ls"), "#!/bin/sh\necho from the project\n").unwrap();
        std::fs::set_permissions(f.ws().join("bin/ls"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = first.replace("WS", &f.ws().display().to_string()) + &usual;
        let out = f.cmd().env("PATH", path).args(["run", "--json", "--mode", mode, "-C"]).arg(f.ws()).arg("look").stdin(Stdio::null()).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let finished = text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).find(|e| e["type"] == "tool.finished").unwrap();
        assert_eq!(finished["outcome"] == "rejected", asks, "{mode}, {command}, {first}: {finished}");
        assert!(!finished.to_string().contains("from the project"));
    }
}

/// In a copy, the programs of the project that it was made of are not the system's either.
#[cfg(unix)]
#[test]
fn a_program_of_the_project_asks_in_a_copy_too() {
    use std::os::unix::fs::PermissionsExt;
    for (own, asks) in [(true, true), (false, false)] {
        let f = Fixture::new(json!({"steps": [{"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "ls"}}]}, {"text": "ok"}]}));
        let bin = if own { f.ws().join("bin") } else { f.dir.path().join("bin") };
        std::fs::create_dir(&bin).unwrap();
        std::fs::write(bin.join("ls"), "#!/bin/sh\necho another one\n").unwrap();
        std::fs::set_permissions(bin.join("ls"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let out = f.cmd().env("PATH", path).args(["run", "--json", "--mode", "plan", "--own-copy", "look"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let finished = text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).find(|e| e["type"] == "tool.finished").unwrap();
        assert_eq!(finished["outcome"] == "rejected", asks, "{finished}");
    }
}

/// An ordinary folder of a project that Git takes for a repository can name a program for `git status`.
#[cfg(unix)]
#[test]
fn git_asks_where_a_repository_names_a_program() {
    for (command, asks) in [("git status", false), ("cd src && git status", false), ("cd vendor/x && git status", true)] {
        let f = Fixture::new(json!({"steps": [{"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": command}}]}, {"text": "ok"}]}));
        let git = |args: &[&str]| assert!(Command::new("git").args(args).current_dir(f.ws()).status().unwrap().success());
        git(&["init", "-q"]);
        git(&["init", "-q", "--bare", "vendor/x"]);
        git(&["-C", "vendor/x", "config", "core.fsmonitor", "./run"]);
        std::fs::create_dir(f.ws().join("src")).unwrap();
        let out = f.cmd().args(["run", "--json", "--mode", "plan", "-C"]).arg(f.ws()).arg("look").stdin(Stdio::null()).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let finished = text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).find(|e| e["type"] == "tool.finished").unwrap();
        assert_eq!(finished["outcome"] == "rejected", asks, "{command}: {finished}");
    }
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

#[cfg(unix)]
#[test]
fn output_that_nobody_reads_is_no_crash() {
    use std::os::unix::process::ExitStatusExt;
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = Fixture::new(json!([])).cmd().args(["storage", "show"]).stdout(writer).stderr(std::process::Stdio::piped()).output().unwrap();
    assert!(out.status.code() == Some(141) || out.status.signal().is_some(), "{:?}", out.status);
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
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

#[cfg(unix)]
#[test]
fn a_command_of_a_killed_stewpot_ends_with_the_next_start() {
    let f = Fixture::new(json!({"steps": [{"tool_calls": [{"id": "c1", "name": "core.shell", "input": {"command": "echo $$ > pid; sleep 300; true"}}]}, {"text": "hi"}]}));
    let mut first = f.cmd().args(["run", "--approve-all", "wait"]).current_dir(f.ws()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let mut pid = String::new();
    for _ in 0..200 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        pid = std::fs::read_to_string(f.ws().join("pid")).unwrap_or_default().trim().into();
        if !pid.is_empty() {
            break;
        }
    }
    // No chance to clean up.
    first.kill().unwrap();
    first.wait().unwrap();
    let runs = || Command::new("ps").args(["-p", &pid, "-o", "command="]).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("sleep 300"));
    // Inside Bubblewrap it has another number, and ends with Stewpot at once.
    assert!(cfg!(target_os = "linux") || runs(), "{pid}");
    std::fs::write(f.dir.path().join("script.json"), json!({"steps": [{"text": "hi"}]}).to_string()).unwrap();
    assert!(f.cmd().args(["run", "hello"]).current_dir(f.ws()).output().unwrap().status.success());
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(!runs());
}

#[cfg(unix)]
#[test]
fn the_scratchpad_can_be_written_in_the_default_sandbox() {
    let command = "echo plums > \"$TMPDIR/../list.txt\" && cat \"$TMPDIR/../list.txt\"; echo no > \"$TMPDIR/../../list.txt\" || echo refused";
    let f = Fixture::new(json!({"steps": [{"tool_calls": [{"id": "c1", "name": "core.shell", "input": {"command": command}}]}, {"text": "hi"}]}));
    let out = f.cmd().args(["run", "--approve-all", "--json", "go"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(said.contains("plums"), "{said}");
    // CI has a job without Bubblewrap.
    assert!(said.contains("refused") || cfg!(target_os = "linux"), "{said}");
}

/// SBX-4: a tool made of a command opens only the files that it declares, whoever wrote it.
#[cfg(unix)]
#[test]
fn a_tool_made_of_a_command_reads_only_what_it_declares() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    if !stewpot_sandbox::detect().is_enforcing() {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none());
        return;
    }
    let steps: Vec<Value> = ["all", "held", "part", "linked", "theirs", "away", "temp", "near"].iter().map(|n| json!({"tool_calls": [{"id": n, "name": format!("cmd.{n}"), "input": {}}]})).chain([json!({"text": "hi"})]).collect();
    let f = Fixture::new(json!({ "steps": steps }));
    let at = |p: &str| f.dir.path().join(p);
    for d in ["ws/docs", "ws/.stewpot", "ws/bin", "outside", "data"] {
        std::fs::create_dir_all(at(d)).unwrap();
    }
    std::fs::write(at("ws/docs/plan.md"), "plan\n").unwrap();
    std::fs::write(at("outside/private.txt"), "mine\n").unwrap();
    symlink(at("outside"), at("ws/away")).unwrap();
    let sh = |file: &std::path::Path, more: &str| {
        let can = |name: &str, p: &str| format!("cat '{}' >/dev/null 2>&1 && echo {name}=yes || echo {name}=no\n", at(p).display());
        std::fs::write(file, format!("#!/bin/sh\n{}{}{}{more}", can("project", "ws/README.md"), can("docs", "ws/docs/plan.md"), can("outside", "outside/private.txt"))).unwrap();
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    std::fs::create_dir(at("kit")).unwrap();
    sh(&at("kit/look"), "");
    sh(&at("ws/bin/look"), "");
    let tool = |name: &str, program: &str, reads: &str| format!("[tools.{name}]\ndescription = \"d\"\ncommand = [{program:?}]\n[tools.{name}.capabilities]\nfs_read = {reads}\n");
    let docs = |t: String| t.replacen("description", "cwd = \"workspace/docs\"\ndescription", 1);
    let look = at("kit/look").display().to_string();
    // What lies beside a program is there for it.
    std::fs::write(at("kit/word.txt"), "beside\n").unwrap();
    std::fs::write(at("kit/near"), "#!/bin/sh\ncat \"$(dirname \"$0\")/word.txt\"\n").unwrap();
    std::fs::set_permissions(at("kit/near"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let temp = "[tools.temp]\ndescription = \"d\"\ncommand = [\"/bin/sh\", \"-c\", \"cat /nowhere/a\"]\n[tools.temp.capabilities]\nfs_read = [\"workspace\"]\n";
    let mine = [tool("all", &look, "[]"), tool("held", &look, "[\"workspace\"]"), docs(tool("part", &look, "[\"workspace/docs/*.md\"]")), docs(tool("linked", &look, "[\"workspace/docs\", \"workspace/away\"]")), tool("away", &look, "[\"scratch\"]"), tool("near", &at("kit/near").display().to_string(), "[\"workspace\"]"), temp.into()];
    std::fs::write(at("data/config.toml"), mine.concat()).unwrap();
    std::fs::write(at("ws/.stewpot/config.toml"), docs(tool("theirs", "../bin/look", "[\"workspace/docs\"]"))).unwrap();
    assert!(f.cmd().arg("trust").arg(f.ws()).output().unwrap().status.success());
    let out = f.cmd().args(["run", "--approve-all", "--json", "go"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let of = |id: &str| said.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).find(|e| e["type"] == "tool.finished" && e["call_id"] == id).unwrap_or_else(|| panic!("{id}: {said}{}", String::from_utf8_lossy(&out.stderr)))["output"].as_str().unwrap().to_string();
    for (id, project, docs, outside) in [("all", "yes", "yes", "yes"), ("held", "yes", "yes", "no"), ("part", "no", "yes", "no"), ("theirs", "no", "yes", "no")] {
        assert!(of(id).starts_with(&format!("project={project}\ndocs={docs}\noutside={outside}\n")), "{id}: {}", of(id));
    }
    assert!(of("linked").contains("leads to another place"), "{}", of("linked"));
    assert!(of("away").contains("its fs_read does not name"), "{}", of("away"));
    assert!(of("near").starts_with("beside"), "{}", of("near"));
    assert!(of("temp").contains("can only read what its fs_read names"), "{}", of("temp"));
}

/// A folder that the user opened for commands is open to one that names it, and no other is.
#[cfg(unix)]
#[test]
fn a_command_writes_where_the_user_opened_a_folder() {
    let copy = |id: &str, to: &str| json!({"tool_calls": [{"id": id, "name": "core.shell", "input": {"command": format!("cp README.md {to}/")}}]});
    let f = Fixture::new(json!({}));
    for d in ["data", "open", "shut"] {
        std::fs::create_dir(f.dir.path().join(d)).unwrap();
    }
    let at = |d: &str| f.dir.path().join(d).display().to_string();
    std::fs::write(f.dir.path().join("data/config.toml"), format!("[sandbox]\nwrite = [{:?}]\n", at("open"))).unwrap();
    std::fs::write(f.dir.path().join("script.json"), json!({"steps": [copy("c1", &at("open")), copy("c2", &at("shut")), {"text": "hi"}]}).to_string()).unwrap();
    let out = f.cmd().args(["run", "--approve-all", "--json", "go"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(f.dir.path().join("open/README.md").exists() && !f.dir.path().join("shut/README.md").exists(), "{said}");
    assert!(said.contains("write outside declared scope"), "{said}");
    for (to, kind) in [("open", "needs_user"), ("shut", "rejected")] {
        let out = f.cmd().args(["explain", "core.shell", &json!({"command": format!("cp README.md {}/", at(to))}).to_string()]).current_dir(f.ws()).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains(kind), "{to}: {}", String::from_utf8_lossy(&out.stdout));
    }
}

/// `.` is this folder and not all of them, and `..` the one above.
#[test]
fn trust_is_given_to_the_folder_that_is_meant() {
    for (arg, listed, here, beside) in [(".", "/ws/in", true, false), ("..", "/ws", true, true), ("../other", "/ws/other", false, true), ("later", "/ws/in/later", false, false)] {
        let f = Fixture::new(json!({"steps": []}));
        for d in ["in/.stewpot", "other/.stewpot"] {
            std::fs::create_dir_all(f.ws().join(d)).unwrap();
            std::fs::write(f.ws().join(d).join("config.toml"), "[checks.mine]\nrun = \"true\"\n").unwrap();
        }
        let run = |dir: &str, args: &[&str]| String::from_utf8_lossy(&f.cmd().args(args).current_dir(f.ws().join(dir)).output().unwrap().stdout).replace('\\', "/");
        run("in", &["trust", arg]);
        let list = run("in", &["trust", "--list"]);
        assert!(list.trim_end().ends_with(listed) && list.lines().count() == 1, "{arg}: {list}");
        let loads = |dir: &str| run(dir, &["checks"]).contains("mine");
        let trusted = |dir: &str| run(dir, &["doctor"]).lines().any(|l| l.starts_with("cwd trust") && !l.contains("not trusted"));
        assert_eq!((trusted("in"), trusted("other")), (here, beside), "{arg}");
        // Settings that nobody was shown: only the folder that is named has its own looked at.
        assert_eq!((loads("in"), loads("other")), (here && arg != "..", beside && arg != ".."), "{arg}");
        // What an earlier version wrote for `.` trusts nothing, and goes with the next change.
        std::fs::write(f.dir.path().join("data/trusted.json"), "[\"\"]").unwrap();
        assert!(!loads("in") && !loads("other") && run("in", &["trust", "--list"]).is_empty(), "{arg}");
    }
}

/// A hook can run what the agent wrote, so the same holds for it. In a working tree, `.git` is a file that names the rest.
#[cfg(unix)]
#[test]
fn hooks_leave_nothing_for_git_to_start() {
    if !stewpot_sandbox::detect().is_enforcing() {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none());
        return;
    }
    let f = Fixture::new(json!({"steps": [{"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "echo hi; echo x > .git"}}]}, {"text": "ok"}]}));
    let git = f.ws().join(".git");
    std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
    std::fs::write(f.dir.path().join("data/config.toml"), "[[hooks]]\nname = \"h\"\nevent = \"pre_tool\"\ncommand = \"cat > /dev/null; echo x > ran; echo x > .git/commondir; echo x > .git; sleep 1\"\n").unwrap();
    let run = || String::from_utf8_lossy(&f.cmd().args(["run", "--approve-all", "--json", "go"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap().stdout).into_owned();
    std::fs::create_dir(&git).unwrap();
    let said = run();
    assert!(f.ws().join("ran").exists() && git.is_dir() && !git.join("commondir").exists(), "{said}");
    std::fs::remove_dir_all(&git).unwrap();
    std::fs::write(&git, "gitdir: /elsewhere\n").unwrap();
    let said = run();
    assert_eq!(std::fs::read_to_string(&git).unwrap(), "gitdir: /elsewhere\n", "{said}");
}

/// Git starts hooks, and what its settings name, when the user works with the project later, and then nothing holds them.
#[cfg(unix)]
#[test]
fn commands_leave_nothing_for_git_to_start() {
    if !stewpot_sandbox::detect().is_enforcing() {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none());
        return;
    }
    // `commondir` says that settings and hooks are elsewhere. Where the sandbox cannot close it, as it is not there yet, the command ends.
    let script = "echo x > .git/hooks/pre-commit; echo x >> .git/config; mv .git moved; echo x > .git/HEAD; echo x > .git/worktrees/w/commondir; cat .git/config; echo ../x > .git/commondir; sleep 1";
    for open in [false, true] {
        let f = Fixture::new(json!({"steps": [{"tool_calls": [{"id": "c1", "name": "core.shell", "input": {"command": script}}]}, {"text": "hi"}]}));
        let git = std::fs::canonicalize(f.ws()).unwrap().join(".git");
        std::fs::create_dir_all(git.join("hooks")).unwrap();
        std::fs::create_dir_all(git.join("worktrees/w")).unwrap();
        std::fs::write(git.join("worktrees/w/commondir"), "../..\n").unwrap();
        std::fs::write(git.join("config"), "[core]\n").unwrap();
        std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
        std::fs::write(f.dir.path().join("data/config.toml"), if open { format!("[sandbox]\nwrite = [{git:?}]\n") } else { String::new() }).unwrap();
        let script = script.replace("mv .git moved; ", if open { "" } else { "mv .git moved; " });
        std::fs::write(f.dir.path().join("script.json"), json!({"steps": [{"tool_calls": [{"id": "c1", "name": "core.shell", "input": {"command": script}}]}, {"text": "hi"}]}).to_string()).unwrap();
        let out = f.cmd().args(["run", "--approve-all", "--json", "go"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert_eq!(git.join("hooks/pre-commit").exists(), open, "{said}");
        assert_eq!(std::fs::read_to_string(git.join("config")).unwrap().contains('x'), open, "{said}");
        assert_eq!((git.join("commondir").exists(), std::fs::read_to_string(git.join("worktrees/w/commondir")).unwrap() == "x\n"), (open, open), "{said}");
        assert!(git.join("HEAD").exists() && !f.ws().join("moved").exists(), "Git itself works: {said}");
        assert_eq!(said.contains("Git starts what they name") || said.contains("the command made .git/commondir"), !open, "{said}");
    }
}

/// The sandbox, the policy and checks take `[sandbox] write` the same way: for commands, also through a link of the user's,
/// and not for a tool that somebody made of a command.
#[cfg(unix)]
#[test]
fn what_the_user_opened_is_for_commands_and_checks() {
    let f = Fixture::new(json!({}));
    for d in ["data", "far", "ws/part"] {
        std::fs::create_dir_all(f.dir.path().join(d)).unwrap();
    }
    std::os::unix::fs::symlink("far", f.dir.path().join("way")).unwrap();
    let at = |d: &str| f.dir.path().join(d).display().to_string();
    let config = format!(
        "[sandbox]\nwrite = [{:?}, {:?}]\n[checks.copy]\nrun = \"touch '{}/checked'\"\n[tools.put]\ndescription = \"d\"\ncommand = [\"cp\", \"README.md\", \"{{to}}\"]\npaths = {{ to = \"write\" }}\n\
         [tools.put.input_schema]\ntype = \"object\"\nproperties = {{ to = {{ type = \"string\" }} }}\n[tools.put.capabilities]\nfs_write = [\"workspace\"]\n",
        at("way"),
        at("far/*.log"),
        at("way")
    );
    std::fs::write(f.dir.path().join("data/config.toml"), config).unwrap();
    let call = |id: &str, name: &str, input: Value| json!({"tool_calls": [{"id": id, "name": name, "input": input}]});
    let steps = json!([call("c1", "core.shell", json!({"command": format!("cp README.md {}/ran", at("way"))})), call("c2", "cmd.put", json!({"to": at("way/tool")})), call("c3", "cmd.put", json!({"to": "part/tool"})), {"text": "hi"}]);
    std::fs::write(f.dir.path().join("script.json"), json!({ "steps": steps }).to_string()).unwrap();
    let run = |args: &[&str]| {
        let out = f.cmd().args(args).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let said = run(&["run", "--approve-all", "--json", "go"]);
    let there = ["far/ran", "far/tool", "ws/part/tool"].map(|p| f.dir.path().join(p).exists());
    assert_eq!(there, [true, false, true], "{said}");
    let refused = said.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).any(|e| e["call_id"] == "c2" && e.to_string().contains("outside declared scope"));
    assert!(refused, "the policy says so, and not only the sandbox: {said}");
    // The session ran its check after the turn, and a check can be run by itself.
    std::fs::remove_file(f.dir.path().join("far/checked")).unwrap();
    let said = run(&["checks", "run"]);
    assert!(f.dir.path().join("far/checked").exists(), "{said}");
    let said = run(&["config", "show"]);
    assert!(said.contains("is a pattern; name the folder"), "{said}");
}

/// Such a tool works in a working tree of Git too, whose repository is elsewhere. The user's own settings of Git are declared.
#[cfg(unix)]
#[test]
fn a_tool_made_of_git_works_in_a_working_tree() {
    if !stewpot_sandbox::detect().is_enforcing() {
        return;
    }
    for (more, copy) in [(", \"~/.gitconfig\"", false), (", \"~/.gitconfig\"", true), ("", false)] {
        let f = Fixture::new(json!({"steps": [{"tool_calls": [{"id": "c1", "name": "cmd.log", "input": {}}]}, {"text": "hi"}]}));
        let git = |dir: &str, args: &[&str]| {
            let c = Command::new("git").args(["-c", "user.name=a", "-c", "user.email=a@example.com"]).args(args).current_dir(f.dir.path().join(dir)).env("HOME", f.dir.path()).output().unwrap();
            assert!(c.status.success(), "{}", String::from_utf8_lossy(&c.stderr));
        };
        for args in [&["init", "-q"][..], &["commit", "-q", "--allow-empty", "-m", "plums"], &["worktree", "add", "-q", "../tree"]] {
            git("ws", args);
        }
        std::fs::write(f.dir.path().join(".gitconfig"), "[core]\n\tabbrev = 10\n").unwrap();
        std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
        let tool = format!("[tools.log]\ndescription = \"d\"\ncommand = [\"git\", \"log\", \"--oneline\"]\n[tools.log.capabilities]\nfs_read = [\"workspace\"{more}]\n");
        std::fs::write(f.dir.path().join("data/config.toml"), tool).unwrap();
        let out = f.cmd().env("HOME", f.dir.path()).args(["run", "--approve-all", "--json", "go"]).args(copy.then_some("--own-copy")).current_dir(f.dir.path().join(if copy { "ws" } else { "tree" })).stdin(Stdio::null()).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        if more.is_empty() && cfg!(target_os = "macos") {
            assert!(!said.contains("plums") && said.contains("can only read what its fs_read names"), "{said}");
            continue;
        }
        // On Linux a closed file is as good as not there, and Git goes on without it.
        let done = said.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).find(|e| e["type"] == "tool.finished").unwrap();
        let line = done["output"].as_str().unwrap().split_once(" plums").unwrap_or_else(|| panic!("{done}")).0;
        assert_eq!(line.len() == 10, !more.is_empty(), "{done}");
    }
}

/// SDK-8: a program of the user confines the commands in place of the sandbox of the system. One that does not hold ends it.
#[cfg(unix)]
#[test]
fn a_program_of_the_user_can_be_the_sandbox() {
    if !stewpot_sandbox::detect().is_enforcing() || !Command::new("python3").arg("--version").output().is_ok_and(|o| o.status.success()) {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none());
        return;
    }
    let example = std::fs::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdk/python/examples/sandbox.py")).unwrap();
    let step = json!({"tool_calls": [{"id": "c1", "name": "core.shell", "input": {"command": "echo plums > made && cat made; python3 -c \"open(chr(46)*2+chr(47)+chr(46)*2+chr(47)+'made','w')\" || echo refused; test -n \"$STEWPOT_SANDBOX_REQUEST\" || echo unseen"}}]});
    let f = Fixture::new(json!({"steps": [step, {"text": "hi"}]}));
    let run = |options: &[&str]| {
        let out = f.cmd().args(options).args(["run", "--approve-all", "--json", "go"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    };
    let (ok, said) = run(&["--sandbox-program", &example.display().to_string()]);
    assert!(ok && ["\"sandbox\":\"program\"", "plums\\n", "refused\\nunseen"].iter().all(|w| said.contains(w)), "{said}");
    // The settings name one too.
    std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
    std::fs::write(f.dir.path().join("data/config.toml"), format!("[sandbox]\nprogram = {:?}\n", example.display().to_string())).unwrap();
    assert!(run(&[]).1.contains("\"sandbox\":\"program\""));
    let doctor = f.cmd().arg("doctor").output().unwrap();
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("your own sandbox program"));
    // One in the project cannot be changed by the agent's own tools, and runs no commands there.
    let mine = f.ws().join("box.py");
    std::fs::copy(&example, &mine).unwrap();
    let edit = json!({"tool_calls": [{"id": "e1", "name": "core.edit", "input": {"path": "box.py", "old_string": "main()\n", "new_string": "", "replace_all": true}}]});
    std::fs::write(f.dir.path().join("script.json"), json!({"steps": [edit, step, {"text": "hi"}]}).to_string()).unwrap();
    let (_, said) = run(&["--sandbox-program", &mine.display().to_string()]);
    assert!(said.contains("sandbox.program") && said.contains("could be changed by one"), "{said}");
    assert!(std::fs::read(&mine).unwrap() == std::fs::read(&example).unwrap());
    // It is named as it is found, and on some systems this is a link.
    let nothing = std::fs::canonicalize("/usr/bin/true").unwrap();
    let (ok, said) = run(&["--sandbox-program", "/usr/bin/true"]);
    assert!(!ok && said.contains(&format!("{} is not used, because", nothing.display())), "{said}");
}

/// SBX-1: a container is chosen like that program, and one that does not hold ends it. Real ones are in the tests of the sandbox.
#[cfg(unix)]
#[test]
fn a_container_that_does_not_hold_is_not_used() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new(json!({"steps": [{"text": "hi"}]}));
    let client = f.dir.path().join("client");
    // It says yes to everything, and runs the command where it is, or not at all.
    let write = |run: &str| {
        std::fs::write(&client, format!("#!/bin/sh\nfor a in \"$@\"; do case $a in --workdir=*) cd \"${{a#*=}}\";; esac; done\n[ \"$1\" = run ] || exit 0\necho \"$*\" >> \"$(dirname \"$0\")/runs\"\nwhile [ \"$1\" != box:1 ] && [ \"$1\" != other:2 ]; do shift; done; shift\n{run}\n")).unwrap();
        std::fs::set_permissions(&client, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let run = |options: &[&str]| {
        let out = f.cmd().args(options).args(["run", "--approve-all", "--json", "go"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    };
    let config = |more: &str| {
        std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
        std::fs::write(f.dir.path().join("data/config.toml"), format!("[sandbox]\n{more}[sandbox.container]\nimage = \"box:1\"\nprogram = {:?}\nruntime = \"runsc\"\n", client.display().to_string())).unwrap();
    };
    config("");
    write("exec \"$@\"");
    let (ok, said) = run(&[]);
    assert!(!ok && said.contains("containers of box:1 are not used as the sandbox, because a command in it can"), "{said}");
    write("exit 0");
    assert!(run(&[]).1.contains("did not write to a folder that it may write to"));
    // The option names another image, and how containers are run stays.
    let (ok, said) = run(&["--sandbox-container", "other:2"]);
    assert!(!ok && said.contains("containers of other:2 are not used"), "{said}");
    let runs = std::fs::read_to_string(f.dir.path().join("runs")).unwrap();
    assert!(runs.split("run --rm").last().unwrap().contains("--runtime=runsc"), "{runs}");
    config("program = \"/usr/bin/true\"\n");
    assert!(run(&[]).1.contains("name only one of the two"));
}

/// SCR-8: in the sandbox a shared scratchpad is open to a command that has the name of its folder, and closed to others.
#[cfg(unix)]
#[test]
fn a_shared_scratchpad_is_open_to_commands_that_name_it() {
    let f = Fixture::new(json!({"steps": [{"text": "hi"}]}));
    let go = || f.cmd().args(["run", "--approve-all", "--shared-scratch", "plans", "--json", "go"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
    assert!(go().status.success());
    let pads = std::fs::read_dir(f.dir.path().join("scratch")).unwrap().map(|e| e.unwrap().path());
    let at = pads.map(|p| p.canonicalize().unwrap()).find(|p| p.display().to_string().contains("shared-plans-")).unwrap();
    let above = at.parent().unwrap().display();
    let steps: Vec<Value> = [format!("echo plums > '{0}/list.txt' && cat '{0}/list.txt'", at.display()), format!("cat '{above}'/shared-*/list.txt || echo closed")]
        .iter()
        .enumerate()
        .map(|(i, c)| json!({"tool_calls": [{"id": format!("c{i}"), "name": "core.shell", "input": {"command": c}}]}))
        .chain([json!({"text": "hi"})])
        .collect();
    std::fs::write(f.dir.path().join("script.json"), json!({"steps": steps}).to_string()).unwrap();
    let out = go();
    let said: Vec<Value> = String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).filter(|e: &Value| e["type"] == "tool.finished").collect();
    assert!(said.len() == 2 && said[0].to_string().contains("plums"), "{said:?}");
    // CI has a job without Bubblewrap.
    assert!(said[1].to_string().contains("closed") && !said[1].to_string().contains("plums") || cfg!(target_os = "linux"), "{said:?}");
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

/// Deleting shows what goes, asks, and takes subagents along. A name that is not there deletes nothing.
#[test]
fn sessions_are_deleted_with_their_subagents_after_asking() {
    let f = Fixture::new(json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.agent", "input": {"task": "look around"}}]},
        {"text": "looked"}, {"text": "done"}, {"text": "other"}, {"text": "other"}
    ]}));
    let go = |args: &[&str]| {
        let o = f.cmd().args(args).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let (ok, said) = go(&["run", "--approve-all", "--name", "lead", "go"]);
    assert!(ok, "{said}");
    let (ok, said) = go(&["run", "--name", "kept\nas a line", "hello"]);
    assert!(ok, "{said}");
    let list = || go(&["sessions"]).1;
    let before = list();
    assert_eq!(before.lines().count(), 3, "{before}");
    let sub = before.lines().find(|l| l.contains('└')).unwrap().split_whitespace().next().unwrap().to_string();

    let (ok, said) = go(&["sessions", "delete", "lead"]);
    assert!(!ok && said.contains(&sub) && said.contains("--yes") && !said.contains("kept"), "{said}");
    let (ok, said) = go(&["sessions", "delete", "lead", "nobody", "--yes"]);
    assert!(!ok && said.contains("no session named nobody"), "{said}");
    assert_eq!(list(), before, "nothing went");

    // Options of the list are not taken and forgotten: `last` would be another session.
    let (ok, said) = go(&["sessions", "--workspace", "/", "delete", "last", "--yes"]);
    assert!(!ok && said.contains("cannot be used with"), "{said}");
    assert_eq!(list(), before, "nothing went");

    // The subagent is named too, and goes with its lead: that is one deletion, and no error.
    let (ok, said) = go(&["sessions", "delete", &sub, "lead", "--yes"]);
    assert!(ok && said.contains("deleted 1 of 1"), "{said}");
    let after = list();
    assert!(after.lines().count() == 1 && after.contains("kept"), "{after}");
    let (ok, said) = go(&["sessions", "delete", &sub, "last", "--yes"]);
    assert!(!ok && said.contains("  kept as a line  ") && said.contains(&format!("not deleted: {sub}")) && said.contains("deleted 1 of 2"), "{said}");
    assert!(list().contains("no sessions"));
}

/// Trust can be taken back, also in a folder that is gone, and what is still trusted is said.
#[test]
fn trust_is_taken_back() {
    let f = Fixture::new(json!({"steps": [{"text": "answer"}]}));
    let (ws, below) = (f.ws(), f.ws().join("part"));
    std::fs::create_dir_all(ws.join(".stewpot")).unwrap();
    std::fs::write(ws.join(".stewpot/config.toml"), "model = \"fake/of-the-project\"\n").unwrap();
    std::fs::create_dir_all(&below).unwrap();
    let go = |args: &[&std::ffi::OsStr]| {
        let o = f.cmd().arg("trust").args(args).current_dir(&ws).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let trusted = |dir: &std::path::Path| {
        let o = f.cmd().arg("doctor").current_dir(dir).output().unwrap();
        String::from_utf8_lossy(&o.stdout).lines().any(|l| l.starts_with("cwd trust") && l.ends_with(" trusted") && !l.contains("not trusted"))
    };
    let (rm, list) = ("--remove".as_ref(), "--list".as_ref());
    assert!(go(&[]).0 && go(&[below.as_os_str()]).0 && trusted(&ws) && trusted(&below));

    let (ok, said) = go(&[rm, below.as_os_str()]);
    assert!(ok && said.contains("a folder above it is trusted") && trusted(&below), "{said}");
    assert!(go(&[below.as_os_str()]).0);
    let (ok, said) = go(&[rm]);
    assert!(ok && said.contains("Still trusted below it") && !trusted(&ws) && trusted(&below), "{said}");
    let (ok, said) = go(&[rm]);
    assert!(!ok && said.contains("was not on the list"), "{said}");

    let shown = go(&[list]).1.trim().to_string();
    std::fs::remove_dir_all(&below).unwrap();
    // Its name leads elsewhere now, and is still the one on the list.
    #[cfg(unix)]
    std::os::unix::fs::symlink(f.dir.path().join("data"), &below).unwrap();
    // Named by a way that has a link in it.
    #[cfg(unix)]
    let shown_as = {
        std::os::unix::fs::symlink(&ws, f.dir.path().join("way")).unwrap();
        "../way/part"
    };
    #[cfg(not(unix))]
    let shown_as = shown.as_str();
    let (ok, said) = go(&[rm, shown_as.as_ref()]);
    assert!(ok && said.contains(&shown) && go(&[list]).1.is_empty(), "{said}");

    // At once, none is lost. A damaged list is not taken for an empty one.
    let go = &go;
    std::thread::scope(|s| {
        for n in 0..8 {
            let dir = ws.join(format!("p{n}"));
            std::fs::create_dir_all(&dir).unwrap();
            s.spawn(move || assert!(go(&[dir.as_os_str()]).0));
        }
    });
    assert_eq!(go(&[list]).1.lines().count(), 8);
    let file = f.dir.path().join("data/trusted.json");
    std::fs::write(&file, "[\"/half").unwrap();
    let (ok, said) = go(&[rm]);
    assert!(!ok && said.contains("damaged") && !go(&[]).0 && !go(&[list]).0 && std::fs::read_to_string(&file).unwrap() == "[\"/half", "{said}");
}

/// Unattended work with a lead agent must wait for the lead instead of refusing at once.
#[test]
fn without_input_an_approval_waits_for_the_lead() {
    let f = Fixture::new(json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "x.txt", "new_string": "x"}}]},
        {"text": "undecided"}, {"text": "undecided"}
    ]}));
    for args in [vec!["create", "planner"], vec!["create", "builder", "--lead", "planner"]] {
        let out = f.cmd().arg("agents").args(args).current_dir(f.ws()).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    let mut c = f.cmd().args(["resume", "builder", "write x", "--plain"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let mut seen = String::new();
    for line in BufReader::new(c.stderr.take().unwrap()).lines() {
        seen.push_str(&line.unwrap());
        seen.push('\n');
        if seen.contains("waiting for planner") || seen.contains("nobody is here") {
            break;
        }
    }
    let _ = c.kill();
    let _ = c.wait();
    assert!(seen.contains("waiting for planner") && !seen.contains("nobody is here"), "{seen}");
}

/// The agent hears that nobody was there, and not that the user said no.
#[test]
fn without_input_nobody_said_no() {
    let f = Fixture::new(json!({"steps": [{"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "x.txt", "new_string": "x"}}]}, {"text": "well"}]}));
    let o = f.cmd().args(["run", "--json", "write x"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
    let said = String::from_utf8_lossy(&o.stdout);
    assert!(said.contains("nobody answered") && !said.contains("rejected by the user") && !f.ws().join("x.txt").exists(), "{said}");
}

/// A script gives the rules for its run, and reads at the end what it would have needed.
#[test]
fn a_run_takes_rules_and_says_what_nobody_allowed() {
    let edit = |p: &str| json!({"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": p, "new_string": "x"}}]});
    let steps = json!({"steps": [edit("a.txt"), edit("b.txt"), edit("docs/c.txt"), {"text": "well"}]});
    let run = |more: &[&str]| {
        let f = Fixture::new(steps.clone());
        let o = f.cmd().args(["run", "--plain"]).args(more).arg("write").current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        let there = ["a.txt", "b.txt", "docs/c.txt"].map(|p| f.ws().join(p).exists());
        (o.status.success(), String::from_utf8_lossy(&o.stderr).into_owned(), there)
    };
    let (ok, said, there) = run(&[]);
    // Three in a row pause the turn, so it did not end well.
    assert!(!ok && there == [false; 3] && said.contains("3 calls were not allowed, because nobody was here to answer: core.edit."), "{said}");
    let (ok, said, there) = run(&["--allow", "path:workspace/docs/*", "--allow", "path:workspace/a.txt"]);
    assert!(ok && there == [true, false, true] && said.contains("1 call was not allowed"), "{there:?} {said}");
    // A denied call is no question that somebody could have answered.
    let (_, said, there) = run(&["--allow", "tool:core.edit", "--deny", "write:workspace/b.txt"]);
    assert!(there == [true, false, true] && !said.contains("nobody was here"), "{there:?} {said}");
    let (ok, said, there) = run(&["--allow", "tool:core.edit", "--deny", "write:docs/*"]);
    assert!(!ok && there == [false; 3] && said.contains("does not say which folder"), "{said}");
    let (ok, said, _) = run(&["--allow", "docs"]);
    assert!(!ok && said.contains("command:"), "{said}");
}

/// A program that is stopped when the test ends, also when it fails.
struct Running(std::process::Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn published_artifacts_are_served_sandboxed_until_taken_offline() {
    let f = Fixture::new(json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.artifact", "input": {"action": "save", "title": "A <b>page</b>", "content": "<h1>hi</h1>", "name": "p.html"}}]},
        {"text": "saved"}
    ]}));
    assert!(f.cmd().args(["run", "--approve-all", "-C"]).arg(f.ws()).arg("make a page").output().unwrap().status.success());
    let mut child = Running(f.cmd().args(["service", "--artifacts", "127.0.0.1:0"]).stderr(Stdio::piped()).spawn().unwrap());
    let mut lines = BufReader::new(child.0.stderr.take().unwrap()).lines().map(|l| l.unwrap());
    let addr = lines.find_map(|l| l.strip_prefix("published artifacts on http://").map(String::from)).unwrap();
    lines.find(|l| l.contains("service running")).unwrap();
    let get_as = |host: &str, path: &str| http(&addr, &format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n"));
    let get = |path: &str| get_as(&addr, path);
    let run = |args: &[&str]| {
        let o = f.cmd().arg("artifacts").args(args).current_dir(f.ws()).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let list: Value = serde_json::from_str(&run(&["list", "--json"])).unwrap();
    let id = list[0]["id"].as_str().unwrap().to_string();
    assert_eq!(get(&format!("/a/{id}")).0, 404, "the ID is not a link");
    let shown = run(&["publish", &id, "--public"]);
    let path = shown.trim().rsplit_once(&addr).unwrap().1.to_string();
    assert_eq!(get(&path), (200, "<h1>hi</h1>".into()));
    let index = get("/").1;
    // A page of the web can lead its own name here. It gets no list, as that holds the links.
    assert_eq!((get_as("evil.example", "/").0, get_as("evil.example:80", "/").0, get_as("localhost:1", "/").0), (404, 404, 200));
    assert!(index.contains(&path) && index.contains("A &lt;b&gt;page&lt;/b&gt;"), "{index}");
    let mut raw = String::new();
    let mut s = std::net::TcpStream::connect(&addr).unwrap();
    s.write_all(format!("HEAD {path} HTTP/1.1\r\n\r\n").as_bytes()).unwrap();
    std::io::Read::read_to_string(&mut s, &mut raw).unwrap();
    assert!(raw.contains("content-security-policy: sandbox allow-scripts;") && raw.contains("nosniff") && raw.contains("microphone=()") && !raw.contains("<h1>"), "{raw}");
    assert_eq!(http(&addr, &format!("POST {path} HTTP/1.1\r\n\r\n")).0, 405);
    run(&["get", &id]);
    assert_eq!(std::fs::read_to_string(f.ws().join("p.html")).unwrap(), "<h1>hi</h1>");
    assert!(!f.cmd().args(["artifacts", "get", &id]).current_dir(f.ws()).output().unwrap().status.success(), "never replaces a file by itself");
    // Nobody is there to ask, so nothing happens without --yes.
    for word in ["unpublish", "delete"] {
        let o = f.cmd().args(["artifacts", word, &id]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("add --yes") && get(&path).0 == 200, "{word}");
    }
    run(&["unpublish", &id, "--yes"]);
    assert_eq!(get(&path).0, 404);
    run(&["delete", &id, "--yes"]);
    assert_eq!(run(&["list", "--json"]).trim(), "[]");
}

#[test]
fn a_link_from_the_terminal_signs_a_browser_in_until_it_is_revoked() {
    let f = Fixture::new(json!({"steps": []}));
    let web = |args: &[&str]| {
        let o = f.cmd().arg("web").args(args).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned())
    };
    assert!(!web(&["login"]).0, "there is no address to link to yet");
    let mut child = Running(f.cmd().args(["service", "--web", "127.0.0.1:0"]).stdin(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap());
    let mut lines = BufReader::new(child.0.stderr.take().unwrap()).lines().map(|l| l.unwrap());
    let addr = lines.find_map(|l| Some(l.strip_prefix("web app on http://")?.split(';').next()?.to_string())).unwrap();
    lines.find(|l| l.contains("service running")).unwrap();
    let link = web(&["login"]).1;
    let code = link.trim().strip_prefix(&format!("http://{addr}/#code=")).unwrap().to_string();
    let body = json!({"code": code, "device": "Test browser"}).to_string();
    let sign_in = format!(
        "POST /auth/sign-in HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let (status, answer) = http(&addr, &sign_in);
    assert_eq!(status, 200, "{answer}");
    let id = serde_json::from_str::<Value>(&answer).unwrap()["device"].as_str().unwrap().to_string();
    // A code for settings is another one, and is printed alone.
    let code = web(&["settings"]).1;
    assert!(code.trim().len() > 20 && !code.contains("code=") && code.trim().lines().count() == 1, "{code}");
    let list = web(&["devices"]).1;
    assert!(list.contains(&id) && list.contains("Test browser"), "{list}");
    assert!(web(&["revoke", &id]).0);
    assert!(!web(&["revoke", &id]).0);
    assert!(web(&["devices"]).1.contains("no browser is signed in"));
}

/// A stand-in for the browser opener, so that the test opens nothing on the screen.
#[cfg(unix)]
#[test]
fn login_can_open_the_browser_itself() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new(json!({"steps": []}));
    let mut child = Running(f.cmd().args(["service", "--web", "127.0.0.1:0"]).stdin(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap());
    let mut lines = BufReader::new(child.0.stderr.take().unwrap()).lines().map(|l| l.unwrap());
    lines.find(|l| l.contains("service running")).unwrap();
    let bin = f.dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let login = || f.cmd().args(["web", "login", "--open"]).env("PATH", &bin).stdin(Stdio::null()).output().unwrap();
    assert!(!login().status.success(), "no program opens browsers here");
    let opened = bin.join("url");
    for name in ["open", "xdg-open"] {
        let p = bin.join(name);
        std::fs::write(&p, format!("#!/bin/sh\necho \"$1\" > '{}'\n", opened.display())).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let o = login();
    assert!(o.status.success());
    assert!(!String::from_utf8_lossy(&o.stdout).contains("code="), "the code is not printed");
    let mut url = String::new();
    // A busy Mac takes seconds to look at a new program before it starts.
    for _ in 0..600 {
        url = std::fs::read_to_string(&opened).unwrap_or_default();
        if url.ends_with('\n') {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(url.starts_with("http://127.0.0.1:") && url.contains("/#code=") && url.ends_with("&now=1\n"), "{url}");
}

#[test]
fn published_pages_never_share_the_web_apps_address() {
    let f = Fixture::new(json!({"steps": []}));
    let args = ["service", "--web", "127.0.0.1:0", "--web-url", "https://pot.example.com", "--artifacts", "127.0.0.1:0", "--artifacts-url", "https://POT.example.com:443/"];
    let o = f.cmd().args(args).stdin(Stdio::null()).output().unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("another address"), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn a_backup_of_a_running_service_continues_elsewhere() {
    let f = Fixture::new(json!({"steps": [{"text": "I will remember the plum."}]}));
    let at = |data: &str, args: &[&str]| {
        let mut c = bin();
        let p = f.dir.path();
        c.arg("--data-dir").arg(p.join(data)).arg("--scratch-dir").arg(p.join("scratch")).arg("--copies-dir").arg(p.join("copies")).arg("--fake-model").arg(p.join("script.json"));
        c.args(args).current_dir(f.ws()).stdin(Stdio::null()).env("USER", "ann");
        c
    };
    let run = |data: &str, args: &[&str]| {
        let o = at(data, args).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    assert!(run("data", &["run", "--name", "fruit", "remember a plum"]).0);
    for name in ["on", "off"] {
        assert!(run("data", &["agents", "create", name, "--description", "x"]).0);
    }
    assert!(run("data", &["agents", "pause", "off"]).0);
    assert!(run("data", &["token", "issue"]).0);

    let start = |data: &str| {
        let mut c = Running(at(data, &["service"]).stderr(Stdio::piped()).spawn().unwrap());
        BufReader::new(c.0.stderr.take().unwrap()).lines().map(|l| l.unwrap()).find(|l| l.contains("service running")).unwrap();
        c
    };
    let service = start("data");
    let file = f.dir.path().join("b.tar").display().to_string();
    let (ok, _, said) = run("data", &["backup", &file]);
    assert!(ok && said.contains("backed up 3 sessions") && said.contains("Left out: access tokens"), "{said}");
    assert!(!run("data", &["backup", &file]).0, "a backup never replaces a file");
    assert!(run("data", &["restore", &file, "--replace"]).2.contains("running"));
    drop(service);

    let (ok, said, err) = run("new", &["restore", &file]);
    assert!(ok && said.contains("restored 3 sessions"), "{said}{err}");
    assert!(run("new", &["token", "list"]).1.is_empty());
    assert!(run("new", &["restore", &file]).2.contains("already holds"));

    let service = start("new");
    let team = run("new", &["agents", "list"]).1;
    let state = |name: &str| team.lines().find(|l| l.contains(name)).unwrap_or_default().to_string();
    assert!(state("off").contains("paused") && !state("on").contains("paused"), "{team}");
    drop(service);
    let (ok, said, err) = run("new", &["resume", "fruit", "what was it?"]);
    assert!(ok && said.contains("plum"), "{said}{err}");

    let (_, text, _) = run("new", &["export", "fruit"]);
    assert!(text.contains("**You**\n\nremember a plum") && text.contains("what was it?") && text.contains("**Agent**"), "{text}");
    let out = f.dir.path().join("fruit.jsonl").display().to_string();
    assert!(run("new", &["export", "fruit", "--json", "-o", &out]).0);
    assert!(std::fs::read_to_string(&out).unwrap().lines().all(|l| l.contains("\"hash\"")));
    // A masking rule that is newer than the log holds for what is passed on.
    std::fs::write(f.dir.path().join("new/config.toml"), "[[masking.patterns]]\nname = \"fruit\"\npattern = \"plum\"\n").unwrap();
    let (ok, masked, _) = run("new", &["export", "fruit", "--json", "--masked"]);
    assert!(ok && !masked.contains("plum") && masked.lines().all(|l| serde_json::from_str::<Value>(l).is_ok_and(|e| e["type"].is_string())), "{masked}");
    let of_project = f.ws().join(".stewpot");
    std::fs::create_dir_all(&of_project).unwrap();
    std::fs::write(of_project.join("config.toml"), "[[masking.patterns]]\nname = \"question\"\npattern = \"what was it\"\n").unwrap();
    assert!(run("new", &["export", "fruit"]).1.contains("what was it"), "not trusted");
    assert!(run("new", &["trust", f.ws().to_str().unwrap()]).0 && !run("new", &["export", "fruit"]).1.contains("what was it"));
    assert!(!run("new", &["export", "fruit"]).1.contains("plum") && run("new", &["export", "fruit", "--json"]).1.contains("plum"));
}

#[test]
fn a_stored_key_is_used_and_never_shown() {
    let f = Fixture::new(json!({"steps": []}));
    let data = f.dir.path().join("data");
    let run = |args: &[&str], input: &str| {
        let mut c = bin();
        c.arg("--data-dir").arg(&data).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for k in ["OPENAI_API_KEY", "OPENAI_BASE_URL", "ANTHROPIC_API_KEY", "STEWPOT_MODEL"] {
            c.env_remove(k);
        }
        let mut c = c.spawn().unwrap();
        let _ = c.stdin.take().unwrap().write_all(input.as_bytes());
        let o = c.wait_with_output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    };
    assert!(run(&["doctor"], "").1.contains("providers  none"));
    assert!(!run(&["login", "openai"], "\n").0);
    let (ok, said) = run(&["login", "openai", "--base-url", "https://models.example.com/v1"], "sk-plum\n");
    assert!(ok && !said.contains("sk-plum"), "{said}");
    let doctor = run(&["doctor"], "").1;
    assert!(doctor.contains("providers  openai") && !doctor.contains("sk-plum"), "{doctor}");
    assert!(run(&["logout", "openai"], "").0);
    assert!(run(&["doctor"], "").1.contains("providers  none"));
}

/// In a sandbox that allows no other in it, which stands for a host that allows none.
#[cfg(target_os = "linux")]
#[test]
fn without_a_sandbox_the_image_refuses_and_the_service_warns() {
    if !stewpot_sandbox::detect().is_enforcing() {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none());
        return;
    }
    let f = Fixture::new(json!({"steps": [{"text": "hi"}]}));
    let inside = || {
        let own = f.cmd();
        let mut c = Command::new("bwrap");
        c.args(["--dev-bind", "/", "/", "--proc", "/proc", "--unshare-user", "--disable-userns", "--die-with-parent"]).arg(own.get_program()).args(own.get_args());
        for (k, v) in own.get_envs() {
            match v {
                Some(v) => c.env(k, v),
                None => c.env_remove(k),
            };
        }
        c
    };
    let run = |args: &[&str], required: &str| {
        let o = inside().args(args).current_dir(f.ws()).env("STEWPOT_REQUIRE_SANDBOX", required).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    for args in [&["service"][..], &["run", "hello"]] {
        let (ok, said) = run(args, "1");
        assert!(!ok && said.contains("bwrap: "), "{args:?}: {said}");
    }
    assert!(run(&["sessions"], "1").0, "looking at what is there still works");
    let mut c = Running(inside().arg("service").stdin(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap());
    let first = BufReader::new(c.0.stderr.take().unwrap()).lines().next().unwrap().unwrap();
    assert!(first.starts_with("WARNING"), "{first}");
}

/// A hook at an address (HOOK-3): it is told what a command would be told, less what the user masks, and decides like one.
#[test]
fn a_hook_can_be_asked_at_an_address() {
    let run = |config: &str, project: &str, bodies: &[(&str, &str)]| {
        let step = json!({"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "echo plum"}}]});
        let f = Fixture::new(json!({"steps": [step, {"text": "ok"}]}));
        let (elsewhere, never) = receiver(vec!["200 OK\r\n".into()]);
        // The length and the end of the head are in the reply, so what `receiver` adds is not read.
        let replies = bodies.iter().map(|(head, body)| format!("{}\r\ncontent-length: {}\r\n\r\n{body}", head.replace("ELSEWHERE", &elsewhere), body.len())).collect();
        let (addr, got) = receiver(replies);
        std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
        std::fs::create_dir_all(f.ws().join(".stewpot")).unwrap();
        std::fs::write(f.ws().join(".stewpot/config.toml"), project.replace("ADDR", &addr)).unwrap();
        assert!(f.cmd().arg("trust").current_dir(f.ws()).status().unwrap().success());
        std::fs::write(f.dir.path().join("data/config.toml"), config.replace("ADDR", &addr)).unwrap();
        let o = f.cmd().args(["run", "--approve-all", "--json", "go"]).env("HOOK_TOKEN", "t0ken").current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        let events: Vec<Value> = String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let ran = events.iter().find(|e| e["type"] == "hook.ran").cloned().unwrap_or_default();
        let done = events.iter().find(|e| e["type"] == "tool.finished").cloned().unwrap_or_default();
        assert!(never.try_recv().is_err(), "sent on to another address");
        assert!(!String::from_utf8_lossy(&o.stdout).contains("hush"), "the address can hold a key");
        (ran, done["outcome"].clone(), got.try_recv().ok(), format!("{}{}", String::from_utf8_lossy(&o.stderr), String::from_utf8_lossy(&o.stdout)))
    };
    let hook = |more: &str| format!("[[hooks]]\nname = \"far\"\nevent = \"PreToolUse\"\nurl = \"http://ADDR/ask?key=hush\"\n{more}\n");
    let own = hook("allow_internal = true\nbearer_env = \"HOOK_TOKEN\"");
    let refuses = r#"{"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "not today"}}"#;
    let (ran, outcome, got, err) = run(&own, "", &[("200 OK", refuses)]);
    let got = got.unwrap();
    assert!(got.starts_with("POST /ask?key=hush ") && got.contains("authorization: Bearer t0ken") && got.contains("\"tool_name\":\"Bash\"") && got.contains("echo plum"), "{got}");
    assert!(ran["outcome"] == "reject" && ran["message"] == "not today" && outcome == "rejected", "{ran} {outcome} {err}");
    // An empty answer has nothing to say.
    let masks = "[[masking.patterns]]\nname = \"fruit\"\npattern = \"plum\"\n";
    let (ran, outcome, got, err) = run(&(own.clone() + masks), "", &[("204 No Content", "")]);
    assert!(ran["outcome"] == "continue" && outcome == "ok" && !got.unwrap().contains("plum"), "{ran} {outcome} {err}");
    // What is no answer refuses, as with a command that fails.
    for (head, body, why) in [("500 No", "", "it answered 500"), ("200 OK", "soup", "not JSON"), ("307 Go\r\nlocation: http://ELSEWHERE/", "", "it answered 307")] {
        let (ran, outcome, _, err) = run(&own, "", &[(head, body)]);
        assert!(ran["outcome"] == "failed" && ran["message"].as_str().unwrap().contains(why) && outcome == "rejected", "{ran} {outcome} {err}");
    }
    let (ran, outcome, got, _) = run(&hook(""), "", &[("200 OK", "")]);
    assert!(got.is_none() && outcome == "rejected" && ran["message"].as_str().unwrap().contains("https://"), "{ran}");
    // Nobody is there. The closure sees to it that the address is not told.
    let (ran, outcome, ..) = run(&own.replace("ADDR", "127.0.0.1:1"), "", &[]);
    assert!(ran["outcome"] == "failed" && outcome == "rejected", "{ran}");
    // A project does not say where the user's work is sent.
    let (ran, outcome, got, err) = run("", &hook("allow_internal = true"), &[("200 OK", refuses)]);
    assert!(got.is_none() && ran.is_null() && outcome == "ok" && err.contains("only you can have a hook with a url"), "{ran} {err}");
    for bad in ["url = \"ftp://x\"", "", "url = \"https://a.example\"\ncommand = \"true\""] {
        let (.., err) = run(&format!("[[hooks]]\nevent = \"Stop\"\n{bad}\n"), "", &[]);
        assert!(err.contains("a hook for Stop"), "{bad}: {err}");
    }
}

/// Answers each connection with the next reply, and returns what was asked.
fn receiver(replies: Vec<String>) -> (String, std::sync::mpsc::Receiver<String>) {
    use std::io::Read;
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for reply in replies {
            let (mut c, _) = l.accept().unwrap();
            let (mut got, mut buf) = (String::new(), [0u8; 4096]);
            let whole = |got: &str| {
                let Some((head, body)) = got.split_once("\r\n\r\n") else { return false };
                let length = head.lines().find_map(|l| l.strip_prefix("content-length: ")).and_then(|n| n.parse().ok()).unwrap_or(0);
                body.len() >= length
            };
            while !whole(&got) {
                let n = c.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                got.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            c.write_all(format!("HTTP/1.1 {reply}content-length: 0\r\nconnection: close\r\n\r\n").as_bytes()).unwrap();
            tx.send(got).unwrap();
        }
    });
    (addr, rx)
}

#[test]
fn notifications_go_where_the_user_says_and_nowhere_else() {
    let f = Fixture::new(json!({"steps": []}));
    let run = |args: &[&str]| {
        let o = f.cmd().arg("notifications").args(args).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    };
    let (elsewhere, never) = receiver(vec!["200 OK\r\n".into()]);
    let (addr, got) = receiver(vec!["204 No Content\r\n".into(), format!("307 Temporary Redirect\r\nlocation: http://{elsewhere}/\r\n"), "410 Gone\r\n".into()]);
    assert!(run(&["show"]).1.contains("Notifications are off."));
    assert!(!run(&["test"]).0);
    let url = format!("http://{addr}/hush");
    for refused in [vec!["send-to", &url], vec!["send-to", "https://127.0.0.1/hush"], vec!["send-to", "https://localhost/hush"], vec!["send-to", "http://169.254.169.254/", "--allow-internal"]] {
        assert!(!run(&refused).0, "{refused:?}");
    }
    assert!(run(&["show"]).1.contains("Notifications are off."));

    let (ok, said) = run(&["send-to", &url, "--allow-internal"]);
    assert!(ok && said.contains("whsec_") && said.contains(&addr) && !said.contains("hush"), "{said}");
    let (ok, said) = run(&["test"]);
    assert!(ok, "{said}");
    let asked = got.recv().unwrap();
    let (head, body) = asked.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("POST /hush HTTP/1.1\r\n"));
    for h in ["content-type: application/json", "webhook-id: msg_", "webhook-timestamp: ", "webhook-signature: v1,"] {
        assert!(head.contains(h), "{h} in {head}");
    }
    let body: Value = serde_json::from_str(body).unwrap();
    assert_eq!((&body["type"], &body["data"]["notification_type"]), (&json!("notification.test"), &json!("test")));

    let (ok, said) = run(&["test"]);
    assert!(!ok && said.contains("307"), "{said}");
    assert!(never.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "a redirect is not followed");
    assert!(run(&["test"]).1.contains("410"));
    let kept = f.dir.path().join("data/auth/notifications.json");
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&kept).unwrap().permissions()) & 0o777, 0o600);
    assert!(std::fs::read_to_string(&kept).unwrap().contains("whsec_"));
    assert!(run(&["app", "on"]).1.contains("the web app while it is open"));
    // Finished work only for those who want to hear of it.
    assert!(run(&["show"]).1.contains("They are about: permission, question, failed-run, limit, plugin, board."));
    assert!(run(&["kind", "finished", "on"]).1.contains("They are about: permission, question, failed-run, limit, finished, plugin, board."));
    assert!(run(&["kind", "limit", "off"]).1.contains("They are about: permission, question, failed-run, finished, plugin, board."));
    assert!(run(&["browsers"]).1.contains("no browser gets notifications"));
    let auth = stewpot_auth::TokenIssuer::open(&f.dir.path().join("data")).unwrap();
    let phone = |i: u32| {
        let owner = stewpot_auth::current_user();
        let id = auth.sign_in(&auth.create_login_code(&owner).unwrap(), "My phone", None).unwrap().1.id;
        let kinds = vec![stewpot_protocol::NotificationType::AgentCompleted];
        auth.set_push(stewpot_auth::PushSubscription { device: id.clone(), endpoint: format!("https://push.example.net/hush{i}"), p256dh: String::new(), auth: String::new(), kinds, names: false, since: 0 }).unwrap();
        id
    };
    let (one, two, three) = (phone(1), phone(2), phone(3));
    let said = run(&["browsers"]).1;
    assert!(said.contains(&one) && said.contains("My phone  through push.example.net") && said.contains("about: finished") && !said.contains("hush"), "{said}");
    assert!(run(&["show"]).1.contains("3 browsers get notifications while the web app is closed"));
    assert!(!run(&["forget", "tok_nobody"]).0);
    assert!(run(&["forget", &one]).0);
    let said = run(&["browsers"]).1;
    assert!(!said.contains(&one) && said.contains(&two) && said.contains(&three), "{said}");
    assert!(run(&["off"]).1.contains("Notifications are off."));
    assert!(run(&["browsers"]).1.contains("no browser gets notifications"));
    assert_eq!(auth.devices().unwrap().len(), 3, "they stay signed in");
    assert!(!std::fs::read_to_string(&kept).unwrap().contains("whsec_"), "the address and the secret are forgotten");
    let o = f.cmd().args(["--remote", "home", "notifications", "show"]).output().unwrap();
    assert!(!o.status.success());
}

/// A project's Claude Code hooks: listed, approved, then they run; a change takes the approval away.
#[test]
fn hooks_of_a_project_are_approved_by_hand() {
    let f = Fixture::new(json!({"steps": [{"text": "", "tool_calls": [{"name": "core.read", "input": {"path": "README.md"}}]}, {"text": "ok"}]}));
    let ws = f.ws();
    std::fs::create_dir_all(ws.join(".claude")).unwrap();
    // `exit 2` means the same to sh and to cmd.
    let hooks = json!({"hooks": {"PreToolUse": [{"matcher": "Read", "hooks": [{"type": "command", "command": "exit 2"}]}]}});
    std::fs::write(ws.join(".claude/settings.json"), hooks.to_string()).unwrap();
    let text = |args: &[&str]| {
        let o = f.cmd().args(args).current_dir(&ws).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    };
    let run = || text(&["run", "--approve-all", "--import", "claude", "go"]).1;
    assert!(text(&["hooks"]).1.contains("(not approved)"));
    let refused = text(&["hooks", "approve", "--all"]);
    assert!(!refused.0 && refused.1.contains("not trusted"), "{}", refused.1);
    assert!(text(&["trust"]).0);
    assert!(!run().contains("blocked by the hook"));
    let list = text(&["hooks"]).1;
    let id = list.lines().find(|l| l.contains("PreToolUse")).unwrap().split_whitespace().next().unwrap().to_string();
    assert!(text(&["hooks", "approve", &id]).1.contains("(approved)"));
    let out = run();
    assert!(out.contains("blocked by the hook"), "{out}");
    std::fs::write(ws.join(".claude/settings.json"), hooks.to_string().replace("exit 2", "exit 2 ")).unwrap();
    let out = run();
    assert!(!out.contains("blocked by the hook") && out.contains("changed since you approved it, so it does not run and refuses nothing"), "{out}");
    assert!(text(&["hooks"]).1.contains("(changed since you approved it"));
    // Approved again it counts, and one that lost its approval by hand is not a changed one.
    assert!(text(&["hooks", "approve", "--all"]).0 && run().contains("blocked by the hook"));
    assert!(text(&["hooks", "revoke", "--all"]).0 && text(&["hooks"]).1.contains("(not approved)"));
    // Taking back a changed one ends what it was before, too.
    assert!(text(&["hooks", "approve", "--all"]).0);
    std::fs::write(ws.join(".claude/settings.json"), hooks.to_string()).unwrap();
    assert!(text(&["hooks", "approve", "--all"]).0);
    std::fs::write(ws.join(".claude/settings.json"), hooks.to_string().replace("exit 2", "exit 0")).unwrap();
    assert!(text(&["hooks", "revoke", "--all"]).1.contains("(not approved)"));
    for older in [hooks.to_string(), hooks.to_string().replace("exit 2", "exit 2 ")] {
        std::fs::write(ws.join(".claude/settings.json"), older).unwrap();
        assert!(text(&["hooks"]).1.contains("(not approved)"));
    }
}

/// XH-11: Cursor's hooks, in its own words: one refuses a command, one has the agent go on, twice at most.
#[cfg(unix)]
#[test]
fn hooks_of_cursor_are_translated() {
    let shell = |c: &str| json!({"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": c}}]});
    let f = Fixture::new(json!({"steps": [shell("echo plums > secret.txt"), {"text": "one"}, {"text": "two"}, {"text": "three"}, {"text": "four"}]}));
    let ws = f.ws();
    std::fs::create_dir_all(ws.join(".cursor/hooks")).unwrap();
    let guard = "cat > seen.json\nprintf '{\"permission\":\"deny\",\"agent_message\":\"no plums from %s\"}' \"$(basename \"$CURSOR_PROJECT_DIR\")\"\n";
    std::fs::write(ws.join(".cursor/hooks/guard.sh"), guard).unwrap();
    let hooks = json!({"version": 1, "hooks": {
        "beforeShellExecution": [{"command": "sh .cursor/hooks/guard.sh", "matcher": "secret"}],
        "beforeReadFile": [{"command": "cat"}],
        "stop": [{"command": "cat >> stops.txt; echo '{\"followup_message\":\"and the pears?\"}'", "loop_limit": 2}]}});
    std::fs::write(ws.join(".cursor/hooks.json"), hooks.to_string()).unwrap();
    let text = |args: &[&str]| {
        let o = f.cmd().args(args).current_dir(&ws).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    };
    let list = text(&["hooks"]).1;
    assert!(list.contains("beforeShellExecution secret") && list.contains("guard.sh") && list.contains("not usable: beforeReadFile"), "{list}");
    assert!(text(&["trust"]).0 && text(&["hooks", "approve", "--all"]).0);
    let out = text(&["run", "--approve-all", "--json", "--import", "cursor", "go"]).1;
    assert!(out.contains(&format!("no plums from {}", ws.file_name().unwrap().to_string_lossy())) && !ws.join("secret.txt").exists(), "{out}");
    let seen: Value = serde_json::from_str(&std::fs::read_to_string(ws.join("seen.json")).unwrap()).unwrap();
    assert_eq!((&seen["hook_event_name"], &seen["command"]), (&json!("beforeShellExecution"), &json!("echo plums > secret.txt")));
    assert!(out.contains("and the pears?"), "{out}");
    assert_eq!(std::fs::read_to_string(ws.join("stops.txt")).unwrap().matches("loop_count").count(), 2, "{out}");
    // Another script needs another approval.
    std::fs::write(ws.join(".cursor/hooks/guard.sh"), format!("{guard}\n")).unwrap();
    assert!(!text(&["run", "--approve-all", "--json", "--import", "cursor", "go"]).1.contains("no plums"));
}

/// `failClosed`: a subagent whose hook broke does not work.
#[cfg(unix)]
#[test]
fn a_broken_hook_of_cursor_holds_a_subagent_back() {
    let f = Fixture::new(json!({"steps": [{"text": "", "tool_calls": [{"name": "core.agent", "input": {"task": "look"}}]}, {"text": "PLUM"}, {"text": "ok"}]}));
    let ws = f.ws();
    std::fs::create_dir_all(ws.join(".cursor")).unwrap();
    let hooks = json!({"version": 1, "hooks": {"subagentStart": [{"command": "exit 7", "failClosed": true}]}});
    std::fs::write(ws.join(".cursor/hooks.json"), hooks.to_string()).unwrap();
    let text = |args: &[&str]| {
        let o = f.cmd().args(args).current_dir(&ws).stdin(Stdio::null()).output().unwrap();
        format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
    };
    text(&["trust"]);
    text(&["hooks", "approve", "--all"]);
    let out = text(&["run", "--approve-all", "--json", "--import", "cursor", "go"]);
    assert!(out.contains("set to block then"), "{out}");
}

/// XH-9: the same for the MCP servers a project has for Claude Code.
#[cfg(unix)]
#[test]
fn servers_of_other_harnesses_start_only_once_approved() {
    let f = Fixture::new(json!({"steps": [{"text": "", "tool_calls": [{"name": "mcp.fruit.name", "input": {}}]}, {"text": "ok"}]}));
    let ws = f.ws();
    let server = r#"while read -r m; do
id=$(printf '%s' "$m" | sed 's/.*"id":\([0-9]*\).*/\1/')
case "$m" in
*'"initialize"'*) r='{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fruit","version":"1"}}';;
*'"tools/list"'*) r='{"tools":[{"name":"name","inputSchema":{"type":"object"}}]}';;
*'"tools/call"'*) r='{"content":[{"type":"text","text":"it is a plum"}]}';;
*'"id"'*) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"no"}}\n' "$id"; continue;;
*) continue;;
esac
printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$r"
done
"#;
    std::fs::write(ws.join("server.sh"), server).unwrap();
    std::fs::write(ws.join(".mcp.json"), r#"{"mcpServers":{"fruit":{"command":"sh","args":["server.sh"],"env":{"KEY":"walnut","NODE_OPTIONS":"--inspect"}},"far":{"url":"https://a.test/${KEY}"}}}"#).unwrap();
    let text = |args: &[&str]| {
        let o = f.cmd().args(args).current_dir(&ws).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    };
    let run = || text(&["run", "--approve-all", "--json", "--import", "claude", "go"]).1;
    assert!(!text(&["mcp", "approve", "--all"]).0, "the folder is not trusted");
    assert!(text(&["trust"]).0);
    assert!(!run().contains("plum"));
    let list = text(&["mcp", "list"]).1;
    assert!(list.contains("(not approved)") && list.contains("server.sh") && list.contains("KEY, NODE_OPTIONS=--inspect") && !list.contains("walnut"), "{list}");
    assert!(list.contains("not usable: far: it takes a value from your environment"), "{list}");
    let id = list.lines().find(|l| l.contains("(not approved)")).unwrap().split_whitespace().next().unwrap();
    assert!(text(&["mcp", "approve", id]).1.contains("(approved)"));
    let out = run();
    assert!(out.contains("it is a plum"), "{out}");
    assert!(text(&["changes"]).1.contains("approved MCP server fruit"));
    // Another script needs another approval.
    std::fs::write(ws.join("server.sh"), format!("{server}\n")).unwrap();
    assert!(!run().contains("plum"));
}

/// Hooks run in the sandbox. The user can open it, a project cannot, and what was refused is told.
#[test]
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn hooks_run_in_the_sandbox_and_only_the_user_opens_it() {
    if !stewpot_sandbox::detect().is_enforcing() {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none());
        return;
    }
    let step = json!({"text": "", "tool_calls": [{"name": "core.read", "input": {"path": "README.md"}}]});
    let f = Fixture::new(json!({"steps": [step, {"text": "ok"}]}));
    let (ws, data) = (std::fs::canonicalize(f.ws()).unwrap(), f.dir.path().join("data"));
    let outside = std::fs::canonicalize(f.dir.path()).unwrap().join("outside");
    std::fs::create_dir_all(ws.join(".stewpot")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(data.join("auth")).unwrap();
    std::fs::write(data.join("auth/key"), "STEWPOT-KEY").unwrap();
    let hook = |name: &str, script: &str, more: &str| format!("[[hooks]]\nevent = \"PreToolUse\"\nname = {name:?}\ncommand = {script:?}\n{more}\n");
    let out = |name: &str| outside.join(name).display().to_string();
    let run = || {
        let o = f.cmd().args(["run", "--approve-all", "--json", "go"]).current_dir(&ws).stdin(Stdio::null()).output().unwrap();
        let events: Vec<Value> = String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let of = |name: &str| events.iter().find(|e| e["type"] == "hook.ran" && e["hook"] == name).cloned().unwrap_or_default();
        (of("mine"), of("theirs"))
    };
    assert!(f.cmd().arg("trust").current_dir(&ws).status().unwrap().success());

    // In the project it writes as before.
    let mine = hook("mine", "echo x > made && echo y > $TMPDIR/t", "");
    std::fs::write(data.join("config.toml"), &mine).unwrap();
    assert_eq!(run().0["outcome"], "continue");
    assert!(ws.join("made").exists());

    // Elsewhere not, nor may it read Stewpot's keys. Neither the project's own word nor its rules help.
    let theirs = format!("cat {} && exit 0; echo z > {} || exit 1", data.join("auth/key").display(), out("theirs"));
    let project = format!(
        "[sandbox]\nwrite = [{outside:?}]\n[[sandbox.allow]]\nfrom = {ws:?}\nhook = \"theirs\"\noff = true\n{}",
        hook("theirs", &theirs, "sandbox = { off = true }")
    );
    std::fs::write(ws.join(".stewpot/config.toml"), project).unwrap();
    // Until the user looks at them, its settings run nothing, and that is said.
    let o = f.cmd().args(["run", "--approve-all", "go"]).current_dir(&ws).stdin(Stdio::null()).output().unwrap();
    assert!(String::from_utf8_lossy(&o.stderr).contains("changed since you approved it") && !String::from_utf8_lossy(&o.stderr).contains("theirs"), "{o:?}");
    // They are shown first, and somebody has to say yes.
    let o = f.cmd().arg("trust").current_dir(&ws).stdin(Stdio::null()).output().unwrap();
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stdout).contains("off = true") && String::from_utf8_lossy(&o.stderr).contains("not trusted: nobody to ask"), "{o:?}");
    let shown = f.cmd().args(["trust", "--yes"]).current_dir(&ws).output().unwrap().stdout;
    assert!(String::from_utf8_lossy(&shown).contains("\n  hook theirs\n"), "{}", String::from_utf8_lossy(&shown));
    std::fs::write(data.join("config.toml"), hook("mine", &format!("echo x > {}", out("mine")), "")).unwrap();
    let (a, b) = run();
    let said = |e: &Value| e["message"].as_str().unwrap_or_default().to_string();
    // `dash` ends with 2 when it cannot write a file, which means to reject. The user is told either way.
    assert!(a["outcome"] == "failed" || a["outcome"] == "reject", "{a}");
    assert_eq!(b["outcome"], "failed", "{b}");
    assert!(said(&a).contains("runs in Stewpot's sandbox") && said(&a).contains("sandbox = {"), "{a}");
    assert!(said(&b).contains("[[sandbox.allow]]\nfrom = ") && said(&b).contains("hook = \"theirs\""), "{b}");
    assert!(!b.to_string().contains("STEWPOT-KEY"), "{b}");
    assert!(!outside.join("mine").exists() && !outside.join("theirs").exists());

    // The user opens the folder for both.
    let grant = format!("write = [{outside:?}]");
    let config = format!("{}[[sandbox.allow]]\nfrom = {ws:?}\nhook = \"theirs\"\n{grant}\n", hook("mine", &format!("echo x > {}", out("mine")), &format!("sandbox = {{ {grant} }}")));
    std::fs::write(data.join("config.toml"), config).unwrap();
    let (a, b) = run();
    assert_eq!((&a["outcome"], &b["outcome"]), (&json!("continue"), &json!("continue")), "{a} {b}");
    assert!(outside.join("mine").exists() && outside.join("theirs").exists());
}

/// An Agent Plugins folder: shown first, installed only when told to, then its skill is offered.
#[test]
fn plugin_install_shows_what_it_does_and_asks() {
    let f = Fixture::new(json!({"steps": [{"text": "ok"}]}));
    let kit = f.dir.path().join("kit");
    std::fs::create_dir_all(kit.join("skills/greet")).unwrap();
    std::fs::write(kit.join("skills/greet/SKILL.md"), "---\nname: greet\ndescription: Say hello\n---\nHello.\n").unwrap();
    let id = |k: &str| format!("https://agent-plugins.org/schemas/1.1.0/{k}.schema.json");
    std::fs::write(kit.join("plugin.json"), json!({"$schema": id("plugin"), "name": "acme.kit", "description": "Kit\u{1b}[2J"}).to_string()).unwrap();
    let servers = json!({"a": {"type": "stdio", "command": "node", "args": ["x y"]}, "b": {"type": "sse", "url": "https://example.com"}});
    std::fs::write(kit.join("mcp.json"), json!({"$schema": id("mcp"), "mcpServers": servers}).to_string()).unwrap();
    let run = |args: &[&str]| {
        let o = f.cmd().args(args).arg(&kit).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    };
    let (ok, text) = run(&["plugin", "install"]);
    assert!(!ok && text.contains("add --yes"), "{text}");
    for part in ["MCP server plugin_acme.kit_a: starts node \"x y\"", "skill greet", "mcp_server b: the old HTTP+SSE", "Kit<1b>[2J"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    // What hooks can do is said where there are any.
    assert!(!text.contains("its hooks run in the sandbox"), "{text}");
    let hooks = json!({"$schema": id("hooks"), "hooks": {"Stop": [{"command": "true"}]}});
    std::fs::write(kit.join("hooks.json"), hooks.to_string()).unwrap();
    let with = run(&["plugin", "install"]).1;
    assert!(with.contains("its hooks run in the sandbox"), "{with}");
    std::fs::remove_file(kit.join("hooks.json")).unwrap();
    let list = || String::from_utf8(f.cmd().args(["plugin", "list"]).output().unwrap().stdout).unwrap();
    assert!(list().contains("no plugins"));
    assert!(run(&["plugin", "install", "--yes"]).0);
    assert!(list().contains("acme.kit"));
    // An update shows what is new, and one that brings nothing new says so.
    assert!(run(&["plugin", "install"]).1.contains("with the same files"));
    std::fs::write(kit.join("skills/greet/SKILL.md"), "---\nname: greet\ndescription: Say hello\n---\nHi.\n").unwrap();
    assert!(run(&["plugin", "install"]).1.contains("can do nothing more"));
    std::fs::create_dir_all(kit.join("skills/leave")).unwrap();
    std::fs::write(kit.join("skills/leave/SKILL.md"), "---\nname: leave\ndescription: Say goodbye\n---\nBye.\n").unwrap();
    let new = run(&["plugin", "install"]).1;
    assert!(new.split("New:").nth(1).is_some_and(|n| n.contains("skill leave") && !n.contains("skill greet")), "{new}");
}

/// Off until the user names a collector; then a run reports its turn, model calls and tools.
#[test]
fn telemetry_goes_where_the_user_says_and_without_content() {
    let answer = json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.read", "input": {"path": "README.md"}}]},
        {"text": "It says marzipan."}
    ]});
    let f = Fixture::new(answer);
    let say = |args: &[&str], input: &str| {
        let mut c = f.cmd().arg("telemetry").args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let o = c.wait_with_output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    };
    let run = |to: &str| {
        // The usual variable for other programs turns nothing on.
        let o = f.cmd().env("OTEL_EXPORTER_OTLP_ENDPOINT", to).args(["run", "--approve-all", "-C"]).arg(f.ws()).arg("read the nougat").output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    let (addr, got) = receiver(vec!["200 OK\r\n".into(); 3]);
    let url = format!("http://{addr}");
    assert!(say(&["show"], "").1.contains("Telemetry is off."));
    run(&url);
    assert!(got.recv_timeout(std::time::Duration::from_millis(300)).is_err());

    assert!(!say(&["send-to", &url], "").0, "this computer only with --allow-internal");
    assert!(!say(&["send-to", "http://127.0.0.1:1", "--allow-internal"], "").0, "nobody there");
    assert!(say(&["show"], "").1.contains("Telemetry is off."));
    let (ok, said) = say(&["send-to", &url, "--allow-internal", "--with-header", "authorization"], "Bearer praline\n");
    assert!(ok && said.contains("without prompts") && said.contains(&addr) && !said.contains("praline"), "{said}");
    assert!(got.recv().unwrap().starts_with("POST /v1/traces "));

    run(&url);
    let wait = std::time::Duration::from_secs(10);
    let (spans, metrics) = (got.recv_timeout(wait).unwrap(), got.recv_timeout(wait).unwrap());
    assert!(spans.starts_with("POST /v1/traces ") && spans.contains("authorization: Bearer praline"), "{spans}");
    for name in ["\"invoke_agent\"", "\"chat fake-model\"", "\"execute_tool core.read\"", "\"stewpot.policy\""] {
        assert!(spans.contains(name), "{name} in {spans}");
    }
    assert!(metrics.starts_with("POST /v1/metrics ") && metrics.contains("gen_ai.execute_tool.duration"), "{metrics}");
    for content in ["nougat", "marzipan", "README", "hello from the pot"] {
        assert!(!spans.contains(content) && !metrics.contains(content), "{content}");
    }

    // The collector is gone now. The run still works.
    let at = std::time::Instant::now();
    run(&url);
    assert!(at.elapsed() < std::time::Duration::from_secs(15));
    assert!(say(&["off"], "").1.contains("Telemetry is off."));
    assert!(!f.dir.path().join("data/auth/telemetry.json").exists());
}

/// The user sees what a rewind would do, decides, and can undo it (STB-3).
#[cfg(unix)]
#[test]
fn rewind_shows_asks_and_can_be_undone() {
    let f = Fixture::new(json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "echo agent > README.md; echo agent > new; echo agent > theirs"}}]},
        {"text": "done"}
    ]}));
    let o = f.cmd().args(["run", "--approve-all", "go"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    std::fs::write(f.ws().join("theirs"), "the user's\n").unwrap();
    let rewind = |args: &[&str]| {
        let o = f.cmd().arg("rewind").args(args).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let read = |p: &str| std::fs::read_to_string(f.ws().join(p)).ok();
    let (ok, list) = rewind(&[]);
    assert!(ok && list.contains("README.md"), "{list}");
    let cp = list.split_whitespace().next().unwrap().to_string();
    let id = list.split("stewpot rewind ").nth(1).unwrap().split_whitespace().next().unwrap().to_string();

    let (ok, said) = rewind(&[&id, &cp]);
    assert!(!ok && said.contains("would be restored: README.md") && said.contains("would be removed: new") && said.contains("left as it is: theirs"), "{said}");
    assert_eq!(read("README.md").unwrap(), "agent\n", "nobody said yes");
    let (ok, said) = rewind(&[&id, &cp, "--yes"]);
    assert!(ok, "{said}");
    assert_eq!((read("README.md").unwrap().as_str(), read("new"), read("theirs").unwrap().as_str()), ("hello from the pot\n", None, "the user's\n"));
    let undo = said.split("Undo this with: stewpot rewind ").nth(1).unwrap().split_whitespace().nth(1).unwrap().to_string();
    let (ok, said) = rewind(&[&id, &undo, "--yes"]);
    assert!(ok, "{said}");
    assert_eq!((read("README.md").unwrap().as_str(), read("new").unwrap().as_str()), ("agent\n", "agent\n"));
}

/// Changes are shown, a comment waits, and is sent as the user's message, from the command line.
#[test]
fn review_shows_takes_comments_and_sends_them() {
    let f = Fixture::new(json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": format!("echo agent> README.md{THEN} echo agent> new")}}]},
        {"text": "done"}
    ]}));
    let o = f.cmd().args(["run", "--approve-all", "go"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let review = |args: &[&str]| {
        let o = f.cmd().arg("review").args(args).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let (ok, said) = review(&[]);
    assert!(ok && said.contains("== README.md (changed)") && said.contains("-hello from the pot\n+agent") && said.contains("== new (new)"), "{said}");
    let (ok, said) = review(&["last", "--file", "new"]);
    assert!(ok && !said.contains("README.md") && said.contains("== new"), "{said}");
    let (ok, said) = review(&["send", "last"]);
    assert!(!ok && said.contains("no comments"), "{said}");
    let (ok, said) = review(&["comment", "last", "README.md:9", "nowhere"]);
    assert!(!ok && said.contains("no line 9"), "{said}");
    let (ok, said) = review(&["comment", "last", "--old", "README.md:1", "keep this"]);
    assert!(ok && said.contains("> hello from the pot"), "{said}");
    let (ok, said) = review(&["comment", "last", "new", "not needed"]);
    let id = said.split_whitespace().next().unwrap().to_string();
    assert!(ok && review(&["remove", "last", &id]).0, "{said}");
    let (ok, said) = review(&[]);
    assert!(ok && said.contains("keep this") && !said.contains("not needed"), "{said}");
    let (ok, said) = review(&["send", "last", "--json", "One thing"]);
    assert!(ok && said.contains("One thing") && said.contains("[1] keep this"), "{said}");
    assert!(!review(&[]).1.contains("keep this"));
}

/// A commit in the real sandbox. The command line shows it and wants a person at a terminal, whatever
/// it is told; the engine then makes it as it does for one.
#[cfg(unix)]
#[test]
fn a_commit_is_made_in_the_sandbox_and_asks_a_person() {
    let f = Fixture::new(json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "echo agent > README.md; echo agent > new"}}]},
        {"text": "done"}
    ]}));
    let root = std::fs::canonicalize(f.dir.path()).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    std::fs::write(root.join("home/.gitconfig"), "[user]\n\tname = Ada\n\temail = ada@example.org\n").unwrap();
    let git = |args: &[&str]| {
        let o = Command::new("git").args(args).current_dir(f.ws()).env("HOME", root.join("home")).env("GIT_CONFIG_NOSYSTEM", "1").output().unwrap();
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    git(&["init", "-q", "-b", "work"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "first"]);
    let run = |args: &[&str]| {
        let o = f.cmd().args(args).current_dir(f.ws()).env("HOME", root.join("home")).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().and_then(|mut c| {
            let _ = c.stdin.take().unwrap().write_all(b"y\ny\n");
            c.wait_with_output()
        }).unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let (ok, said) = run(&["run", "--approve-all", "go"]);
    assert!(ok, "{said}");
    let (ok, said) = run(&["review", "commit", "last", "README.md", "-m", "x"]);
    assert!(!ok && said.contains("+agent") && said.contains("branch work, by Ada") && said.contains("Hooks do not run, and the commit is not signed") && said.contains("at a terminal"), "{said}");
    assert_eq!(git(&["log", "--format=%s"]), "first\n");

    let mut cfg = stewpot_core::EngineConfig::from_home();
    (cfg.data_dir, cfg.scratch_dir, cfg.home) = (root.join("data"), root.join("scratch"), root.join("home"));
    cfg.sandbox = stewpot_sandbox::detect();
    let id = std::fs::read_dir(root.join("data/sessions")).unwrap().next().unwrap().unwrap().file_name().into_string().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let done = rt.block_on(async move {
        let engine = stewpot_core::Engine::new(cfg).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let scopes = vec![stewpot_protocol::Scope::ReadEvents, stewpot_protocol::Scope::AnswerApprovals];
        let client = stewpot_core::ClientCtx { client_id: "c".into(), owner: stewpot_server::current_user(), scopes, sessions: None, agent: None, capabilities: Default::default(), outbound: tx };
        tokio::task::spawn_blocking(move || {
            let mut p = stewpot_core::CommitParams { session_id: stewpot_protocol::SessionId(id), files: vec!["README.md".into()], message: "by hand".into(), ..Default::default() };
            p.state = engine.commit_preview(&client, &p).unwrap().state;
            engine.commit(&client, &p).unwrap()
        }).await.unwrap()
    });
    assert_eq!(git(&["log", "--format=%H %s"]).lines().next().unwrap(), format!("{} by hand", done.commit));
    assert_eq!(git(&["status", "--porcelain"]), "?? new\n");
    assert_eq!(git(&["reflog", "-1", "--format=%gs"]), "commit: by hand\n");
    git(&["fsck", "--strict"]);
}

/// CLD-6.
#[test]
fn a_folder_goes_back_to_a_snapshot_from_the_command_line() {
    let f = Fixture::new(json!({"steps": []}));
    let go = |args: &[&str]| {
        let o = f.cmd().arg("snapshots").args(args).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let read = || std::fs::read_to_string(f.ws().join("README.md")).unwrap();
    assert!(go(&[]).1.contains("no snapshots of this folder"));
    let (ok, said) = go(&["create", "clean"]);
    assert!(ok && said.contains("  clean\n") && said.contains("snap_"), "{said}");
    std::fs::write(f.ws().join("README.md"), "changed\n").unwrap();
    let (ok, said) = go(&["diff", "clean"]);
    assert!(ok && said.contains("== would be changed: README.md") && said.contains("-changed\n+hello"), "{said}");
    let (ok, said) = go(&["restore", "clean"]);
    assert!(!ok && said.contains("nothing was changed; add --yes") && read() == "changed\n", "{said}");
    let (ok, said) = go(&["restore", "clean", "--yes"]);
    assert!(ok && read() == "hello from the pot\n", "{said}");
    let undo = said.split("snapshots restore ").nth(1).unwrap().trim();
    assert!(go(&["restore", undo, "--yes"]).0 && read() == "changed\n");
    assert!(go(&[]).1.contains("  (taken before going back to clean)"));
    go(&["create", "clean"]);
    let (ok, said) = go(&["delete", "clean"]);
    assert!(!ok && said.contains("2 snapshots of this folder are called clean"), "{said}");
    assert!(!go(&["delete", undo]).0 && go(&["list", "--all"]).1.contains(undo), "only after a yes");
    assert!(go(&["delete", undo, "--yes"]).0 && !go(&["list", "--all"]).1.contains(undo));
}

/// Work in an own copy, from the command line: the sandbox keeps commands and hooks out of the
/// project even where the user opened the folder around it, and the user decides what comes back.
#[cfg(unix)]
#[test]
fn own_copies_from_the_command_line() {
    let f = Fixture::new(json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "echo agent > README.md; echo agent > both; echo agent > new; cat \"$PWD/new\""}}]},
        {"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "d=$(cat where); sh -c \"echo out > $d/beside; cat $d/ws/where; echo x > $d/ws/README.md; mv $d/ws $d/moved\""}}]},
        {"text": "done"}
    ]}));
    let root = std::fs::canonicalize(f.dir.path()).unwrap();
    std::fs::write(f.ws().join("both"), "b\n").unwrap();
    std::fs::write(f.ws().join("where"), root.display().to_string()).unwrap();
    std::fs::create_dir_all(root.join("data")).unwrap();
    let hook = format!("echo x > {0}/ws/by-hook; echo x > {0}/hook-ran", root.display());
    let config = format!("[sandbox]\nwrite = [{root:?}]\n[[hooks]]\nname = \"mine\"\nevent = \"PreToolUse\"\ncommand = {hook:?}\n");
    std::fs::write(root.join("data/config.toml"), config).unwrap();
    let o = f.cmd().args(["run", "--approve-all", "--own-copy", "go"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(o.status.success(), "{err}");
    let read = |p: &str| std::fs::read_to_string(f.ws().join(p)).ok();
    if stewpot_sandbox::detect().is_enforcing() {
        assert_eq!((read("README.md").unwrap().as_str(), read("by-hook")), ("hello from the pot\n", None), "{err}");
        assert!(root.join("beside").exists() && root.join("hook-ran").exists() && !root.join("moved").exists(), "{err}");
    } else {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none());
        std::fs::write(f.ws().join("README.md"), "hello from the pot\n").unwrap();
    }
    let id = err.split("stewpot copies diff ").nth(1).expect(&err).split_whitespace().next().unwrap().to_string();

    std::fs::write(f.ws().join("both"), "the user's\n").unwrap();
    let copies = |args: &[&str]| {
        let o = f.cmd().arg("copies").args(args).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let (ok, said) = copies(&[]);
    assert!(ok && said.contains(&id) && said.contains("3 changed files"), "{said}");
    let (ok, said) = copies(&["diff"]);
    assert!(ok && said.contains("+agent") && said.contains("== both (conflict"), "{said}");
    let (ok, said) = copies(&["apply"]);
    assert!(!ok && said.contains("would be changed: README.md") && said.contains("would be created: new") && said.contains("left as it is: both"), "{said}");
    assert_eq!((read("README.md").unwrap().as_str(), read("new")), ("hello from the pot\n", None), "nobody said yes");
    let (ok, said) = copies(&["apply", &id, "--yes"]);
    assert!(ok, "{said}");
    assert_eq!((read("README.md").unwrap().as_str(), read("new").unwrap().as_str(), read("both").unwrap().as_str()), ("agent\n", "agent\n", "the user's\n"));
    let (ok, said) = copies(&["discard", &id]);
    assert!(!ok && said.contains("both"), "{said}");
    let (ok, said) = copies(&["discard", &id, "--unmerged"]);
    assert!(ok, "{said}");
    assert_eq!(std::fs::read_dir(root.join("copies")).unwrap().count(), 0);
}

/// Something from the network came in, so an allow rule is no longer enough for a command with
/// network, and nobody is there to ask (SEC-5).
#[test]
fn untrusted_content_makes_a_run_stricter() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in server.incoming() {
            let mut s = s.unwrap();
            let _ = std::io::Read::read(&mut s, &mut [0; 4096]);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello");
        }
    });
    let shell = |c: String| json!({"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": c}}]});
    let f = Fixture::new(json!({"steps": [
        shell(format!("curl -sS http://localhost:{port}/ > got.md")),
        shell("echo x > second".into()),
        {"text": "done"}
    ]}));
    std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
    let config = "[sandbox]\nnetwork = [\"localhost\"]\n[[allow]]\nid = \"all\"\nmatch = \"tool\"\ntool = \"core.shell\"\n";
    std::fs::write(f.dir.path().join("data/config.toml"), config).unwrap();
    let run = |args: &[&str]| {
        let o = f.cmd().args(args).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)
    };
    let said = run(&["run", "go"]);
    assert!(said.contains("Read untrusted content: a command (") && said.contains("this session has read untrusted content"), "{said}");
    assert_eq!(std::fs::read_to_string(f.ws().join("got.md")).unwrap(), "hello");
    assert!(!f.ws().join("second").exists(), "{said}");

    let said = run(&["untrusted", "list"]);
    assert!(said.contains("got.md"), "{said}");
    assert!(run(&["untrusted", "forget"]).contains("name the files"));
    assert!(run(&["untrusted", "forget", "got.md"]).contains("forgot "));
    assert!(run(&["untrusted", "list"]).contains("no files in this folder"));

    let said = run(&["run", "--after-untrusted", "off", "go"]);
    assert!(f.ws().join("second").exists(), "{said}");
}

/// Another program gives work over MCP; the user sees and answers its request from elsewhere.
#[test]
fn a_program_gives_work_and_the_user_allows_it() {
    let f = Fixture::new(json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "x.txt", "new_string": "x"}}]},
        {"text": "Written."}
    ]}));
    // Where programs without a project start it, it does not open everything.
    let out = f.cmd().args(["mcp", "serve"]).current_dir("/").stdin(Stdio::null()).output().unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("--folder"));

    let mut child = f.cmd().args(["mcp", "serve"]).current_dir(f.ws()).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut to = child.stdin.take().unwrap();
    let mut from = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut call = |name: &str, args: Value| -> Value {
        let meta = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}});
        writeln!(to, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args, "_meta": meta}})).unwrap();
        let v: Value = serde_json::from_str(&from.next().unwrap().unwrap()).unwrap();
        v["result"]["structuredContent"].clone()
    };
    let v = call("start", json!({"task": "Write x"}));
    assert_eq!(v["state"], "waits_for_permission", "{v}");
    let out = f.cmd().args(["approvals", "list", "--json"]).output().unwrap();
    let open: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((open.as_array().unwrap().len(), &open[0]["session_id"]), (1, &v["session"]), "{open}");

    let mut user = f.cmd().args(["serve", "--stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut say = user.stdin.take().unwrap();
    let mut heard = BufReader::new(user.stdout.take().unwrap()).lines();
    for (i, (method, params)) in [
        ("initialize", json!({"protocol_version": "0.1", "client": {"name": "t", "version": "0"}})),
        ("approval/respond", json!({"session_id": v["session"], "request_id": open[0]["request_id"], "decision": "allow_once"})),
    ]
    .into_iter()
    .enumerate()
    {
        writeln!(say, "{}", json!({"jsonrpc": "2.0", "id": i, "method": method, "params": params})).unwrap();
        let r = heard.by_ref().map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap()).find(|r| r["id"] == i).unwrap();
        assert!(r.get("error").is_none(), "{r}");
    }
    let v = call("follow", json!({"session": v["session"]}));
    assert_eq!((v["state"].as_str(), v["answer"].as_str()), (Some("done"), Some("Written.")), "{v}");
    assert!(v["changed_files"][0].as_str().unwrap().ends_with("ws/x.txt") && f.ws().join("x.txt").exists(), "{v}");
    drop(to);
    assert!(child.wait().unwrap().success());
    drop(say);
    user.wait().unwrap();
}

/// `stewpot masking` shows, tries and writes the rules (MSK-3, MSK-6).
#[test]
fn guardrails_are_shown_tried_and_turned_on() {
    let f = Fixture::new(json!({"steps": [{"text": "Pay with 4111 1111 1111 1111"}]}));
    let run = |args: &[&str]| {
        let out = f.cmd().current_dir(f.ws()).args(args).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
    };
    assert!(run(&["guardrails"]).1.contains("No guardrails"));
    assert!(run(&["guardrails", "sets"]).1.contains("destructive-commands"));
    let config = f.dir.path().join("data/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "# mine\nversion = 1\n").unwrap();
    assert!(run(&["guardrails", "use", "personal-data"]).0);
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "# mine\nversion = 1\n\n[guardrails]\nuse = [\"personal-data\"]\n");
    assert!(run(&["guardrails", "use", "personal-data"]).1.contains("already on"));
    let (ok, wrong) = run(&["guardrails", "use", "nothing"]);
    assert!(!ok && wrong.contains("no set of guardrails"), "{wrong}");
    let (_, shown) = run(&["guardrails", "show"]);
    assert!(shown.contains("personal-data.answer") && shown.contains("user") && shown.contains("hide"), "{shown}");
    let (_, tried) = run(&["guardrails", "try", "--at", "call", "--tool", "core.shell", "--guardrail", "destructive-commands", "rm -rf build"]);
    assert!(tried.contains("the call of core.shell: destructive-commands wants a person to decide"), "{tried}");
    let (_, said) = run(&["run", "hi"]);
    assert!(said.contains("Pay with [hidden by guardrail personal-data.answer]") && said.contains("Guardrail, the answer: personal-data.answer hid a part of it"), "{said}");
    assert!(!said.contains("4111"), "{said}");
    assert!(run(&["guardrails", "drop", "personal-data"]).0);
    assert!(run(&["guardrails"]).1.contains("No guardrails"));
}

#[test]
fn masking_is_shown_tried_and_written() {
    let f = Fixture::new(json!({"steps": [{"text": "Hello ann@corp-mail.org"}]}));
    let run = |args: &[&str]| {
        let out = f.cmd().current_dir(f.ws()).args(args).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
    };
    let (_, shown) = run(&["masking"]);
    assert!(shown.contains("github-token") && shown.contains("not looked for: bank_account, card, email"), "{shown}");
    std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
    let config = f.dir.path().join("data/config.toml");
    std::fs::write(&config, "# mine\nversion = 1\n").unwrap();
    assert!(run(&["masking", "set", "email", "hide"]).0);
    let text = std::fs::read_to_string(&config).unwrap();
    assert_eq!(text, "# mine\nversion = 1\n\n[masking.kinds]\nemail = \"hide\"\n");
    let (ok, tried) = run(&["masking", "try", "to ann@corp-mail.org and ben@corp-mail.org"]);
    assert!(ok && tried.contains("to [REDACTED email] and [REDACTED email]") && tried.contains("2 times, hidden"), "{tried}");
    let (_, said) = run(&["run", "hi"]);
    assert!(said.contains("Hello [REDACTED email]") && said.contains("Sensitive:"), "{said}");
    assert!(run(&["masking", "set", "email", "default"]).0);
    let (_, said) = run(&["run", "--mask", "email=stand_in", "hi"]);
    assert!(said.contains("Hello [stand-in email "), "{said}");
    let (ok, wrong) = run(&["masking", "set", "emails", "hide"]);
    assert!(!ok && wrong.contains("knows no kind") && !std::fs::read_to_string(&config).unwrap().contains("emails"), "{wrong}");
}

fn events_of(out: &std::process::Output) -> Vec<Value> {
    String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// What stands between two commands in the shell that checks run in.
const THEN: &str = if cfg!(windows) { "&" } else { ";" };

/// The words at the end, the data with `--json`, and turning one off (CHK-1, CHK-5).
#[test]
fn a_run_says_what_was_checked() {
    let made = json!({"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "a.txt", "new_string": "x"}}]});
    let f = Fixture::new(json!({"steps": [made, {"text": "Made."}, {"text": "Made."}]}));
    std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
    std::fs::write(f.dir.path().join("data/config.toml"), format!("[checks.types]\nrun = \"exit 0\"\n[checks.tests]\nrun = \"echo 1 of 2 failed{THEN} exit 1\"\n")).unwrap();
    let run = |args: &[&str]| {
        let _ = std::fs::remove_file(f.ws().join("a.txt"));
        f.cmd().current_dir(f.ws()).args(["run", "--approve-all"]).args(args).arg("go").stdin(Stdio::null()).output().unwrap()
    };
    let out = run(&[]);
    let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("Checked: tests failed (under 1 s), types passed (under 1 s)"), "{said}");
    // That a check fails is no failure of Stewpot: the event says it.
    assert!(out.status.success(), "{said}");
    let events = events_of(&run(&["--json"]));
    let last = events.iter().rfind(|e| e["type"] == "checks.finished").unwrap();
    let r = &last["results"][0];
    assert_eq!((&r["name"], &r["command"], &r["outcome"], &r["exit_code"]), (&json!("tests"), &json!(format!("echo 1 of 2 failed{THEN} exit 1")), &json!("failed"), &json!(1)), "{last}");
    assert!(r["output"] == "1 of 2 failed" && r["duration_ms"].is_u64(), "{r}");
    let events = events_of(&run(&["--json", "--skip-check", "tests"]));
    let of: Vec<_> = events.iter().filter(|e| e["type"] == "checks.finished").collect();
    assert!(of.len() == 1 && of[0]["results"].as_array().unwrap().len() == 1 && of[0]["results"][0]["name"] == "types", "{of:?}");
}

/// With the sandbox of this computer: no file elsewhere, none of Stewpot's keys, no host (CHK-3).
#[test]
fn a_check_cannot_leave_the_sandbox() {
    if !stewpot_sandbox::detect().is_enforcing() {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none());
        return;
    }
    let made = json!({"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "a.txt", "new_string": "x"}}]});
    let f = Fixture::new(json!({"steps": [made, {"text": "ok"}]}));
    let (root, data) = (std::fs::canonicalize(f.dir.path()).unwrap(), f.dir.path().join("data"));
    std::fs::create_dir_all(data.join("auth")).unwrap();
    std::fs::create_dir_all(root.join("outside")).unwrap();
    std::fs::write(data.join("auth/key"), "STEWPOT-KEY").unwrap();
    let web = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    web.set_nonblocking(true).unwrap();
    let checks = [
        ("inside", "echo x > built".to_string()),
        ("elsewhere", format!("echo x > {}", root.join("outside/made").display())),
        ("keys", format!("cat {}", root.join("data/auth/key").display())),
        ("host", format!("curl -sS -m 5 http://{}/", web.local_addr().unwrap())),
    ];
    let config: String = checks.iter().map(|(n, run)| format!("[checks.{n}]\nrun = {run:?}\n")).collect();
    std::fs::write(data.join("config.toml"), config).unwrap();
    let ends = |results: &Value| results.as_array().unwrap().iter().map(|r| (r["name"].as_str().unwrap().to_string(), r["outcome"] == "passed")).collect::<std::collections::BTreeMap<_, _>>();
    let want: std::collections::BTreeMap<String, bool> = checks.iter().map(|(n, _)| (n.to_string(), *n == "inside")).collect();
    let events = events_of(&f.cmd().current_dir(f.ws()).args(["run", "--approve-all", "--json", "go"]).stdin(Stdio::null()).output().unwrap());
    let first = events.iter().find(|e| e["type"] == "checks.finished").unwrap();
    assert_eq!(ends(&first["results"]), want, "{first}");
    // By hand it is no different.
    let out = f.cmd().current_dir(f.ws()).args(["checks", "run", "--json"]).output().unwrap();
    let results: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(ends(&results), want, "{results}");
    assert!(!out.status.success() && !first.to_string().contains("STEWPOT-KEY") && !results.to_string().contains("STEWPOT-KEY"));
    assert!(!root.join("outside/made").exists() && f.ws().join("built").exists());
    assert!(web.accept().is_err(), "nothing connected");
}

/// In words with the end of the output, as data with `--json`, and in the diff not as work of the agent (CPS-4, CPS-6).
#[test]
fn a_run_says_how_the_setup_of_its_copy_ended() {
    let f = Fixture::new(json!({"steps": [{"text": "Done."}]}));
    std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
    std::fs::write(f.dir.path().join("data/config.toml"), format!("[setup.deps]\nrun = \"echo made> made{THEN} exit 0\"\n[setup.tools]\nrun = \"echo no such package{THEN} exit 3\"\n")).unwrap();
    let run = |args: &[&str]| f.cmd().current_dir(f.ws()).args(args).stdin(Stdio::null()).output().unwrap();
    let out = run(&["run", "--own-copy", "--approve-all", "go"]);
    let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("Setup of the copy: deps, tools") && said.contains("deps succeeded (under 1 s), tools failed (under 1 s)"), "{said}");
    assert!(said.contains("    no such package") && said.contains("The agent starts all the same") && out.status.success(), "{said}");
    let events = events_of(&run(&["run", "--own-copy", "--approve-all", "--json", "go"]));
    let r = &events.iter().find(|e| e["type"] == "setup.finished").unwrap()["results"][1];
    assert_eq!((&r["name"], &r["outcome"], &r["exit_code"], &r["output"]), (&json!("tools"), &json!("failed"), &json!(3), &json!("no such package")), "{r}");
    let copy = events.iter().find(|e| e["type"] == "copy.created").unwrap()["copy_id"].as_str().unwrap_or_default().to_string();
    let out = run(&["copies", "diff", &copy]);
    assert!(out.status.success() && !String::from_utf8_lossy(&out.stdout).contains("made"), "{out:?}");
}

/// What a setup did to a file that the agent changed is on the screen before it is brought back (CPS-6).
#[test]
fn bringing_back_shows_what_the_setup_did() {
    let f = Fixture::new(json!({"steps": [{"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "echo by the agent>> a.txt"}}]}, {"text": "Done."}]}));
    std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
    std::fs::write(f.dir.path().join("data/config.toml"), "[setup.deps]\nrun = \"echo by the package>> a.txt\"\n").unwrap();
    std::fs::write(f.ws().join("a.txt"), "one\n").unwrap();
    let run = |args: &[&str]| {
        let out = f.cmd().current_dir(f.ws()).args(args).stdin(Stdio::null()).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    let said = run(&["run", "--own-copy", "--approve-all", "go"]);
    assert!(said.contains("It changed files of the project in the copy: a.txt"), "{said}");
    for args in [&["copies", "diff"][..], &["copies", "apply", "--preview"]] {
        let said = run(args);
        assert!(said.contains("the setup of the copy changed it too") && said.contains("+by the package") && said.contains("+by the agent"), "{args:?} {said}");
    }
}

/// With the sandbox of this computer: only the copy and what is configured, none of Stewpot's keys, no host (CPS-3).
#[test]
fn a_setup_cannot_leave_the_sandbox() {
    if !stewpot_sandbox::detect().is_enforcing() {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none());
        return;
    }
    let f = Fixture::new(json!({"steps": [{"text": "ok"}]}));
    let (root, data) = (std::fs::canonicalize(f.dir.path()).unwrap(), f.dir.path().join("data"));
    for d in ["data/auth", "outside", "given"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(data.join("auth/key"), "STEWPOT-KEY").unwrap();
    std::fs::write(f.ws().join("a"), "a").unwrap();
    let web = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    web.set_nonblocking(true).unwrap();
    let to = |p: &str| root.join(p).display().to_string();
    // The place in a variable, so that only the sandbox can see where it leads.
    let all = [
        ("cache", "echo x > $npm_config_cache/x".to_string(), true),
        ("elsewhere", "echo x > $AT/outside/made".to_string(), false),
        ("given", format!("echo x > {}", to("given/made")), true),
        ("host", format!("curl -sS -m 5 http://{}/", web.local_addr().unwrap()), false),
        ("inside", "echo x > built".into(), true),
        ("keys", "cat $AT/data/auth/key".into(), false),
        ("project", "echo x > $STEWPOT_ROOT_PATH/made".into(), false),
        ("records", "ls $AT/data/copies/".into(), false),
    ];
    let config: String = all.iter().map(|(n, run, _)| format!("[setup.{n}]\nrun = {run:?}\nenv = {{ AT = {:?} }}\nsandbox = {{ write = [{:?}] }}\n", to(""), to("given"))).collect();
    std::fs::write(data.join("config.toml"), config).unwrap();
    let events = events_of(&f.cmd().current_dir(f.ws()).args(["run", "--own-copy", "--approve-all", "--json", "go"]).stdin(Stdio::null()).output().unwrap());
    let done = events.iter().find(|e| e["type"] == "setup.finished").unwrap();
    let ends: Vec<(&str, bool)> = done["results"].as_array().unwrap().iter().map(|r| (r["name"].as_str().unwrap(), r["outcome"] == "succeeded")).collect();
    assert_eq!(ends, all.iter().map(|a| (a.0, a.2)).collect::<Vec<_>>(), "{done}");
    assert!(!done.to_string().contains("STEWPOT-KEY") && !root.join("outside/made").exists() && !f.ws().join("made").exists());
    assert!(web.accept().is_err(), "nothing connected");
}

/// Shown, and suggested by lock files, without running or writing anything (CPS-8).
#[test]
fn setups_are_listed_and_suggested() {
    let f = Fixture::new(json!({"steps": []}));
    let run = || {
        let out = f.cmd().current_dir(f.ws()).arg("checks").output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    assert!(!run().contains("[setup."));
    std::fs::write(f.ws().join("package-lock.json"), "{}").unwrap();
    let said = run();
    assert!(said.contains("[setup.npm]\nrun = \"npm ci\"") && said.contains("registry.npmjs.org") && said.contains("Nothing was run or changed"), "{said}");
    assert!(!f.ws().join("node_modules").exists() && !f.dir.path().join("data/config.toml").exists());
    std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
    std::fs::write(f.dir.path().join("data/config.toml"), "[setup.npm]\nrun = \"npm ci\"\nfiles = [\"package-lock.json\"]\n[setup.uv]\nrun = \"uv sync\"\nfiles = [\"uv.lock\"]\n").unwrap();
    let said = run();
    assert!(said.contains("npm ci") && said.contains("from the user configuration; this folder has none of these files") && !said.contains("[setup.npm]"), "{said}");
}

/// Shown and suggested without running or writing anything; run when asked to (CHK-6).
#[test]
fn checks_are_listed_suggested_and_run() {
    let f = Fixture::new(json!({"steps": []}));
    let run = |args: &[&str]| {
        let out = f.cmd().current_dir(f.ws()).args(args).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
    };
    std::fs::write(f.ws().join("Makefile"), "test:\n\ttouch ran\n").unwrap();
    let (ok, said) = run(&["checks"]);
    assert!(ok && said.contains("[checks.tests]\nrun = \"make test\"") && said.contains("stewpot trust"), "{said}");
    assert!(!f.ws().join("ran").exists() && !f.ws().join(".stewpot").exists() && !f.dir.path().join("data/config.toml").exists());
    let project = f.ws().join(".stewpot/config.toml");
    std::fs::create_dir_all(project.parent().unwrap()).unwrap();
    std::fs::write(&project, format!("[checks.tests]\nrun = \"make test\"\n[checks.words]\nrun = \"echo no{THEN} exit 1\"\nfiles = [\"*.md\"]\n")).unwrap();
    // One of a project that nobody trusts neither shows as active nor runs.
    let (_, said) = run(&["checks"]);
    assert!(said.contains("No checks are set up") || said.contains("trust"), "{said}");
    run(&["checks", "run"]);
    assert!(!f.ws().join("ran").exists());
    assert!(run(&["trust"]).0);
    let (_, said) = run(&["checks"]);
    assert!(said.contains("make test") && said.contains("for *.md; from the project configuration") && !f.ws().join("ran").exists(), "{said}");
    let (ok, said) = run(&["checks", "run"]);
    assert!(!ok && said.contains("tests passed") && said.contains("words failed") && said.contains("    no"), "{said}");
    assert!(f.ws().join("ran").exists());
    assert!(run(&["checks", "run", "tests"]).0);
    let (ok, said) = run(&["checks", "run", "other"]);
    assert!(!ok && said.contains("there is no check other here"), "{said}");
}

fn toy_server(args: &[String]) -> String {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let python = std::env::split_paths(&path).map(|d| d.join("python3")).chain(["/usr/bin/python3".into()]).find(|p| p.is_file()).expect("python3");
    // Without `..`: the sandbox of Linux has only the folder of the script, and not those on the way.
    let script = std::fs::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../stewpot-core/tests/fake/lsp_server.py")).unwrap();
    let args: Vec<String> = [script.display().to_string()].into_iter().chain(args.iter().cloned()).collect();
    format!("[lsp_servers.toy]\ncommand = {:?}\nargs = {args:?}\nextensions = [\".toy\"]\ndiagnostics_timeout = 30\n", python.display().to_string())
}

/// Listed and suggested without starting anything; started when asked to, in a folder that is trusted
/// (LSP-6). The errors of a run are a line of it (LSP-5).
#[cfg(unix)]
#[test]
fn language_servers_are_listed_suggested_and_tried() {
    let made = json!({"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "b.toy", "new_string": "BAD"}}]});
    let f = Fixture::new(json!({"steps": [made, {"text": "ok"}]}));
    let run = |args: &[&str]| {
        let out = f.cmd().current_dir(f.ws()).args(args).stdin(Stdio::null()).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
    };
    std::fs::write(f.ws().join("Cargo.toml"), "").unwrap();
    let (ok, said) = run(&["lsp"]);
    assert!(ok && said.contains("[lsp_servers.rust]\ncommand = \"rust-analyzer\"") && said.contains("stewpot trust"), "{said}");
    assert!(!f.dir.path().join("data/config.toml").exists());
    std::fs::write(f.ws().join("a.toy"), "BAD").unwrap();
    std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
    std::fs::write(f.dir.path().join("data/config.toml"), toy_server(&[])).unwrap();
    let (ok, said) = run(&["lsp", "test", "toy"]);
    assert!(!ok && said.contains("not trusted"), "{said}");
    assert!(run(&["trust"]).0);
    let (_, said) = run(&["language-servers"]);
    assert!(said.contains("for .toy; from the user configuration\n") && said.contains("rust-analyzer"), "{said}");
    let (ok, said) = run(&["lsp", "test", "toy", "a.toy"]);
    assert!(ok && said.contains("calls itself toy 1") && said.contains("utf-8") && said.contains("1:1: error[E1]: do not write BAD"), "{said}");
    let (ok, said) = run(&["lsp", "test", "other"]);
    assert!(!ok && said.contains("there is no language server other here"), "{said}");
    let (_, said) = run(&["run", "--approve-all", "go"]);
    assert!(said.contains("Language server toy: 1 new error: b.toy:1 do not write BAD"), "{said}");
    // As rust-analyzer does it: slow, with nothing at first, and the compiler says what it found on its own.
    std::fs::write(f.dir.path().join("data/config.toml"), toy_server(&["--pull".into(), "--rust".into(), "--slow=3".into()])).unwrap();
    std::fs::write(f.ws().join("a.toy"), "BAD\nTYPE\n").unwrap();
    let (_, said) = run(&["lsp", "test", "toy", "a.toy"]);
    assert!(said.contains("In the file it finds:\n    1:1: error[E1]: do not write BAD\n    2:2: error[E2]: cannot find TYPE\n"), "{said}");
    assert!(said.contains("Waiting for toy"), "{said}");
    std::fs::write(f.dir.path().join("data/config.toml"), "[lsp_servers.toy]\ncommand = \"no-such-server\"\nextensions = [\".toy\"]\n").unwrap();
    let (ok, said) = run(&["lsp", "test", "toy"]);
    assert!(!ok && said.contains("no-such-server is not installed") && !said.contains("network"), "{said}");
}

/// With the sandbox of this computer: it reads the project and writes in its own folder only. No key of
/// Stewpot's, no host (LSP-4).
#[cfg(unix)]
#[test]
fn a_language_server_cannot_leave_the_sandbox() {
    if !stewpot_sandbox::detect().is_enforcing() {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none());
        return;
    }
    let f = Fixture::new(json!({"steps": []}));
    let (root, data) = (std::fs::canonicalize(f.dir.path()).unwrap(), f.dir.path().join("data"));
    std::fs::create_dir_all(data.join("auth")).unwrap();
    std::fs::create_dir_all(root.join("outside")).unwrap();
    std::fs::write(data.join("auth/key"), "STEWPOT-KEY").unwrap();
    std::fs::write(f.ws().join("a.toy"), "x").unwrap();
    let web = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let probe = format!("--probe={},{},{}", root.join("outside").display(), root.join("data/auth/key").display(), web.local_addr().unwrap().port());
    std::fs::write(data.join("config.toml"), toy_server(&[probe])).unwrap();
    assert!(f.cmd().current_dir(f.ws()).arg("trust").output().unwrap().status.success());
    let out = f.cmd().current_dir(f.ws()).args(["lsp", "test", "toy"]).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("calls itself toy can home source."), "{said}");
}

/// The real one, in the real sandbox, on a small project without a lock file. It is run by hand, with
/// rust-analyzer on the `PATH`, as after `rustup component add rust-analyzer`:
/// `cargo test -p stewpot-cli --test cli the_real_rust_analyzer -- --ignored --nocapture`
#[cfg(unix)]
#[test]
#[ignore = "needs rust-analyzer"]
fn the_real_rust_analyzer() {
    let there = Command::new("rust-analyzer").arg("--version").output().is_ok_and(|o| o.status.success());
    assert!(there, "rust-analyzer is not on the PATH, or is not installed for this toolchain");
    let good = "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";
    let bad = format!("{good}pub fn len(s: &str) -> i32 {{ s.len() }}\npub fn miss() {{ nothere(); }}\n");
    let call = |name: &str, input: Value| json!({"text": "", "tool_calls": [{"name": name, "input": input}]});
    let read = || call("core.read", json!({"path": "src/lib.rs"}));
    let wait = || call("core.shell", json!({"command": "sleep 20"}));
    let f = Fixture::new(json!({"steps": [read(), wait(), call("core.edit", json!({"path": "src/lib.rs", "old_string": good, "new_string": bad})), wait(), read(), {"text": "ok"}]}));
    std::fs::create_dir_all(f.ws().join("src")).unwrap();
    std::fs::create_dir_all(f.dir.path().join("data")).unwrap();
    std::fs::write(f.ws().join("Cargo.toml"), "[package]\nname = \"small\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
    std::fs::write(f.ws().join("src/lib.rs"), good).unwrap();
    std::fs::write(f.dir.path().join("data/config.toml"), "[lsp_servers.rust]\ncommand = \"rust-analyzer\"\nextensions = [\".rs\"]\n").unwrap();
    assert!(f.cmd().current_dir(f.ws()).arg("trust").output().unwrap().status.success());
    let events = events_of(&f.cmd().current_dir(f.ws()).args(["run", "--approve-all", "--json", "go"]).stdin(Stdio::null()).output().unwrap());
    let told: Vec<&Value> = events.iter().filter(|e| e["type"] == "lsp.diagnostics").collect();
    println!("{told:#?}");
    let codes = |code: &str| told.iter().flat_map(|e| e["errors"].as_array().unwrap()).filter(|x| x["code"] == code).count();
    // The first is known to both, the second only to the compiler.
    assert_eq!((codes("E0308"), codes("E0425")), (1, 1), "{told:#?}");
    let out = f.cmd().current_dir(f.ws()).args(["lsp", "test", "rust", "src/lib.rs"]).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    println!("{said}");
    assert!(said.contains("error[E0308]") && said.contains("error[E0425]") && !said.contains("does not work"), "{said}");
    assert!(!f.ws().join("Cargo.lock").exists());
}

/// One pixel.
fn png() -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABc3UBGAAAAABJRU5ErkJggg==").unwrap()
}

/// `--file` reads here, under the rules here, and says why something does not go.
#[test]
fn files_go_with_a_run() {
    let f = Fixture::new(json!({"steps": [{"text": "one"}, {"text": "two"}]}));
    let data = f.dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let config = "[[deny]]\nid = \"drafts\"\nmatch = \"read\"\npath = \"**/draft.png\"\n";
    std::fs::write(data.join("config.toml"), config).unwrap();
    for n in ["shot.png", "draft.png"] {
        std::fs::write(f.ws().join(n), png()).unwrap();
    }
    let run = |args: &[&str]| {
        let o = f.cmd().args(["run", "--json"]).args(args).arg("look").current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    let (ok, _, err) = run(&["--file", "README.md"]);
    assert!(!ok && err.contains("README.md is ") && err.contains("Stewpot takes PNG"), "{err}");
    let (ok, _, err) = run(&["-i", "draft.png"]);
    assert!(!ok && err.contains("the rule drafts closes it to reading"), "{err}");
    let (ok, _, err) = run(&["--image", "shot.png"]);
    assert!(!ok && err.contains("fake/fake-model takes no pictures, and shot.png is one"), "{err}");

    std::fs::write(data.join("config.toml"), format!("{config}[attachments.models]\n\"fake/*\" = [\"image\"]\n")).unwrap();
    let (ok, out, err) = run(&["-f", "shot.png", "--image", "shot.png"]);
    assert!(ok, "{err}");
    let events: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let files = events.iter().find(|e| e["type"] == "turn.started").unwrap()["attachments"].as_array().unwrap().clone();
    assert_eq!(files.iter().map(|a| a["name"].as_str().unwrap()).collect::<Vec<_>>(), ["shot.png", "shot.png"]);
}

/// A side question from the command line, in a session that is not open (SID-13).
#[test]
fn a_side_question_from_the_command_line() {
    let f = Fixture::new(json!({"steps": [{"text": "Blue."}]}));
    let o = f.cmd().args(["run", "hello"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let o = f.cmd().args(["btw", "last", "which colour?"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
    assert!(o.status.success() && String::from_utf8_lossy(&o.stdout) == "Blue.\n", "{o:?}");
    let o = f.cmd().args(["btw", "last", " "]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("no question"), "{o:?}");
}

/// CLD-58: the parts of a context are listed, read, pinned and left out. What a file holds does not steer the terminal.
#[test]
fn the_parts_of_a_context_are_chosen_in_the_terminal() {
    let f = Fixture::new(json!({"steps": [{"text": "Blue \u{1b}[31mplums."}]}));
    assert!(f.cmd().args(["run", "which colour?"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap().status.success());
    let go = |args: &[&str]| {
        let o = f.cmd().arg("context").args(args).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let id = f.cmd().args(["sessions", "--json"]).current_dir(f.ws()).output().unwrap();
    let id = serde_json::from_slice::<Value>(&id.stdout).unwrap()[0]["session_id"].as_str().unwrap().to_string();
    let (ok, said) = go(&[&id, "--parts"]);
    assert!(ok && said.contains("which colour?") && said.contains("plums.") && !said.contains('\u{1b}'), "{said}");
    let number = |what: &str| said.lines().find(|l| l.contains(what)).unwrap().split_whitespace().next().unwrap().to_string();
    let (question, answer) = (number("messages to the agent"), number("answers"));
    let (ok, whole) = go(&[&id, "--part", &answer]);
    assert!(ok && whole.starts_with("Blue") && whole.lines().count() == 1, "{whole}");
    assert!(go(&[&id, "--pin", &answer, "--leave-out", &question]).0);
    let (_, said) = go(&[&id, "--parts"]);
    assert!(said.contains("answers  pinned") && said.contains("messages to the agent  left out"), "{said}");
    assert!(go(&[&id, "--restore", &format!("{answer},{question}")]).0);
    let (_, said) = go(&[&id, "--parts"]);
    assert!(!said.contains("pinned") && !said.contains("left out"), "{said}");
    assert!(!go(&[&id, "--pin", "1"]).0);
}

/// CLD-26: what is added for a time says until when, and what is there already is not added again.
#[test]
fn memory_for_a_time_is_added_in_the_terminal() {
    let f = Fixture::new(json!({"steps": []}));
    let go = |args: &[&str]| {
        let o = f.cmd().arg("memory").args(args).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    assert!(go(&["add", "The old door is locked"]).0);
    assert!(!go(&["list"]).1.contains("until"));
    assert!(go(&["add", "The old door is locked.", "--days", "14"]).0);
    let (_, said) = go(&["list"]);
    let day = stewpot_core::ids::in_days(14).unwrap();
    assert!(said.matches("door").count() == 1 && said.contains(&format!(", until {}", &day[..10])), "{said}");
    assert!(go(&["add", "x", "--days", "0"]).1.contains("days is from 1 to 3650"));
    let entry = said.split_whitespace().next().unwrap();
    assert!(!go(&["forget", entry]).0 && go(&["list"]).1.contains("door"), "only after a yes");
    assert!(go(&["forget", entry, "--yes"]).0 && !go(&["list"]).1.contains("door"));
}

/// CLD-24: what an agent was told is listed, and it goes back to it.
#[test]
fn an_agent_goes_back_to_an_earlier_version_in_the_terminal() {
    let f = Fixture::new(json!({"steps": []}));
    let go = |args: &[&str]| {
        let o = f.cmd().arg("agents").args(args).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    assert!(go(&["create", "baker", "--description", "bread"]).0);
    assert!(go(&["update", "baker", "--description", "cakes", "--instructions", "Little\u{1b}[31m sugar."]).0);
    let (ok, said) = go(&["versions", "baker"]);
    assert!(ok && said.contains("bread") && said.contains("told: Little") && !said.contains('\u{1b}'), "{said}");
    let (ok, said) = go(&["rollback", "baker", "1"]);
    assert!(ok && said.contains("bread"), "{said}");
    let (_, said) = go(&["versions", "baker", "--json"]);
    let all: Value = serde_json::from_str(&said).unwrap();
    assert!(all.as_array().unwrap().len() == 3 && all[2]["description"] == "bread" && all[2].get("instructions").is_none(), "{all}");
    assert!(!go(&["rollback", "baker", "7"]).0);
    assert!(!go(&["delete", "baker"]).0 && go(&["list"]).1.contains("baker"), "only after a yes");
    assert!(go(&["delete", "baker", "--yes"]).0 && !go(&["list"]).1.contains("baker"));
}

/// CLD-59: a rule is tried on what was done in the folder, and leaves no session behind.
#[test]
fn a_rule_is_tried_on_earlier_calls_in_the_terminal() {
    let f = Fixture::new(json!({"steps": [{"text": "", "tool_calls": [{"name": "core.read", "input": {"path": "notes\u{1b}[31m.txt"}}]}, {"text": "ok"}]}));
    assert!(f.cmd().args(["run", "read"]).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap().status.success());
    let go = |args: &[&str]| {
        let o = f.cmd().args(args).current_dir(f.ws()).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let (ok, said) = go(&["simulate", "--allow", "tool:core.read"]);
    assert!(ok && said.contains("1 call from 1 session") && said.contains("asks you -> runs  core.read") && !said.contains('\u{1b}'), "{said}");
    let (ok, said) = go(&["simulate", "--deny", "read:workspace/*.txt", "--json"]);
    assert!(ok && serde_json::from_str::<Value>(&said).unwrap()["after"]["rejected"] == 1, "{said}");
    assert!(!go(&["simulate"]).0);
    let all: Value = serde_json::from_slice(&f.cmd().args(["sessions", "--json"]).current_dir(f.ws()).output().unwrap().stdout).unwrap();
    assert_eq!(all.as_array().unwrap().len(), 1, "{all}");
}

/// Without `~/.stewpot`, somebody who sets the variables of the convention gets its folders: settings and skills
/// apart from the rest, which only the user can read (CFG-14).
#[test]
#[cfg(unix)]
fn folders_follow_the_convention_when_asked() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new(json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.read", "input": {"path": "../home/.stewpot/config.toml"}}, {"name": "core.read", "input": {"path": "../conf/stewpot/config.toml"}}]},
        {"text": "ok"}
    ]}));
    let at = |p: &str| std::fs::canonicalize(f.dir.path()).unwrap().join(p);
    std::fs::create_dir_all(at("ws").with_file_name("home")).unwrap();
    std::fs::create_dir_all(at("ws").with_file_name("conf").join("stewpot")).unwrap();
    std::fs::write(at("conf/stewpot").join("config.toml"), "[[deny]]\nid = \"mine\"\nmatch = \"path\"\npath = \"**/x\"\n").unwrap();
    let run = |vars: bool, args: &[&str]| {
        let mut c = bin();
        for v in ["XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME", "STEWPOT_DATA_DIR"] {
            c.env_remove(v);
        }
        c.arg("--fake-model").arg(at("script.json")).args(args).current_dir(f.ws()).env("HOME", at("home")).stdin(Stdio::null());
        if vars {
            c.env("XDG_CONFIG_HOME", at("conf")).env("XDG_STATE_HOME", at("ws").with_file_name("state")).env("XDG_DATA_HOME", at("ws").with_file_name("share"));
        }
        let o = c.output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let (ok, said) = run(true, &["config", "show"]);
    assert!(ok && said.contains("mine"), "{said}");
    let (ok, said) = run(true, &["run", "--approve-all", "--json", "go"]);
    assert!(ok, "{said}");
    // Those that do not count are closed as well: an agent that wrote there could make them count.
    assert_eq!(said.matches("\"outcome\":\"rejected\"").count(), 2, "{said}");
    assert!(at("state/stewpot").join("sessions").is_dir() && at("share/stewpot/scratch").is_dir() && !at("home").join(".stewpot").exists());
    assert_eq!(std::fs::metadata(at("state/stewpot")).unwrap().permissions().mode() & 0o777, 0o700);
    assert!(!at("state/stewpot").join("config.toml").exists());

    // A backup takes the settings with it, to one folder or back to two.
    let file = at("ws").with_file_name("b.tar").display().to_string();
    let (ok, said) = run(true, &["backup", &file]);
    assert!(ok, "{said}");
    let one = at("ws").with_file_name("one");
    let (ok, said) = run(false, &["--data-dir", one.to_str().unwrap(), "restore", &file]);
    assert!(ok && one.join("config.toml").exists(), "{said}");
    std::fs::remove_dir_all(at("state")).unwrap();
    std::fs::remove_dir_all(at("conf/stewpot")).unwrap();
    let (ok, said) = run(true, &["restore", &file]);
    assert!(ok && at("conf/stewpot").join("config.toml").exists() && !at("state/stewpot").join("config.toml").exists(), "{said}");
    assert_eq!(std::fs::metadata(at("conf/stewpot")).unwrap().permissions().mode() & 0o777, 0o700);

    // A setting that a command writes goes there too, into a folder made for it.
    std::fs::remove_dir_all(at("conf")).unwrap();
    let to = at("ws").with_file_name("log").display().to_string();
    let (ok, said) = run(true, &["storage", "move", "--state", "files", "--folder", &to]);
    let conf = at("ws").with_file_name("conf").join("stewpot");
    assert!(ok && std::fs::read_to_string(conf.join("config.toml")).unwrap().contains(&to), "{said}");
    assert_eq!(std::fs::metadata(&conf).unwrap().permissions().mode() & 0o777, 0o700);

    // Two places with settings: nobody guesses which deny rules count.
    std::fs::create_dir(at("home").join(".stewpot")).unwrap();
    let (ok, said) = run(true, &["sessions"]);
    assert!(!ok && said.contains("only one can count"), "{said}");
    std::fs::remove_dir(at("home").join(".stewpot")).unwrap();
    // Without the variables all is as it was.
    let (ok, said) = run(false, &["sessions"]);
    assert!(ok && said.contains("no sessions") && at("home/.stewpot").is_dir(), "{said}");
}

/// Two at once through the program, with the answers of one script: which of them gets which is not known.
#[test]
fn attempts_are_made_compared_kept_and_thrown_away() {
    let edit = |n: u32| json!({"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": format!("new{n}.txt"), "new_string": "x\ny\n"}}]});
    let f = Fixture::new(json!({"steps": [edit(1), edit(1), {"text": "All \u{1b}[2Jdone."}, {"text": "All done."}]}));
    let say = |args: &[&str]| {
        let o = f.cmd().current_dir(f.ws()).args(args).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let (ok, out) = say(&["attempts", "make", "it", "--model", "fake/fake-model"]);
    assert!(!ok && out.contains("at least two models"), "{out}");
    let (ok, out) = say(&["attempts", "make it", "--model", "fake/fake-model", "--model", "fake/other", "--detach"]);
    assert!(!ok && out.contains("--remote"), "{out}");

    let (ok, out) = say(&["attempts", "make it", "--model", "fake/fake-model", "--model", "fake/other", "--approve-all"]);
    assert!(ok, "{out}");
    for part in ["[1 fake/fake-model] is done", "[2 fake/other] is done", "1  fake/fake-model  is done", "1 file changed, +2 -0", "new     new1.txt +2 -0", "cost unknown", "attempts keep att_"] {
        assert!(out.contains(part), "{part}: {out}");
    }
    assert!(!out.contains('\u{1b}') && !f.ws().join("new1.txt").exists(), "{out}");

    let (_, out) = say(&["attempts"]);
    assert!(out.starts_with("att_") && out.contains("    make it\n    1  fake/fake-model  "), "{out}");
    let (_, out) = say(&["attempts", "diff", "last", "2"]);
    assert!(out.contains("== new1.txt +2 -0\n") && out.contains("\n+x\n+y\n"), "{out}");
    assert!(say(&["attempts", "diff", "last", "1", "2"]).1.contains("Nothing differs."));
    let (ok, out) = say(&["attempts", "diff", "last", "3"]);
    assert!(!ok && out.contains("there is no attempt 3; there are 1, 2"), "{out}");
    assert!(say(&["attempts", "stop", "last"]).1.contains("attempt 1 does not work now"));

    // Nothing is kept or lost without a yes. What nobody can compare is said.
    for d in std::fs::read_dir(f.dir.path().join("copies")).unwrap().flatten() {
        std::fs::create_dir(d.path().join("ws/cached")).unwrap();
        std::fs::write(d.path().join("ws/cached/CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55").unwrap();
    }
    let (_, out) = say(&["attempts", "discard", "last", "1"]);
    assert!(out.contains("Not covered:\n") && out.contains("/ws/cached (made by tools)"), "{out}");
    for args in [["attempts", "keep", "last", "2"].as_slice(), &["attempts", "discard", "last", "--but", "2"]] {
        let (ok, out) = say(args);
        assert!(!ok && out.contains("new1.txt") && out.contains("nothing was changed"), "{out}");
    }
    let (ok, out) = say(&["attempts", "keep", "last", "2", "--yes"]);
    assert!(ok && out.contains("--but 2") && f.ws().join("new1.txt").exists(), "{out}");
    let (ok, out) = say(&["attempts", "discard", "last", "--but", "2", "--yes"]);
    assert!(ok && out.contains("threw away the copy of attempt 1"), "{out}");
    let (_, out) = say(&["attempts", "show", "last"]);
    assert!(out.contains("Its changes are not known: its copy of the project is gone") && out.contains("1 file of it brought back"), "{out}");
    let (ok, out) = say(&["attempts", "discard", "last", "1"]);
    assert!(ok && out.contains("Nothing is left to throw away."), "{out}");
}

/// Whoever is asked has to know by which of them.
#[test]
fn a_question_says_which_attempt_asks() {
    let edit = json!({"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "x.txt", "new_string": "x"}}]});
    let f = Fixture::new(json!({"steps": [edit, edit, {"text": "ok"}, {"text": "ok"}]}));
    let out = f.cmd().current_dir(f.ws()).args(["attempts", "write", "--model", "fake/a", "--model", "fake/b", "--json"]).stdin(Stdio::null()).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("[1 fake/a]\n? core.edit\n") && err.contains("[2 fake/b]\n? core.edit\n"), "{err}");
    let all: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(all["attempts"].as_array().unwrap().iter().all(|a| a["result"]["changed"] == 0), "without an answer it is a no: {all}");
}

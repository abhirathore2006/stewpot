//! The administrator's file and the user's settings, through the real program (CFG).
//!
//! A program built for tests takes the place of the administrator's file from a variable. One built
//! for use has no such thing: `stewpot_core::admin` does not compile with it in a release.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use serde_json::{json, Value};

struct Computer {
    dir: tempfile::TempDir,
}

fn mode(p: &std::path::Path, m: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
}

impl Computer {
    fn new(admin: &str) -> Self {
        let c = Computer { dir: tempfile::tempdir().unwrap() };
        for d in ["ws", "data", "etc", "etc/stewpot"] {
            std::fs::create_dir_all(c.at(d)).unwrap();
            mode(&c.at(d), 0o755);
        }
        std::fs::write(c.at("script.json"), json!({"steps": [{"text": "pong"}]}).to_string()).unwrap();
        c.admin(admin);
        c
    }
    fn at(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }
    fn admin(&self, text: &str) {
        std::fs::write(self.at("etc/stewpot/config.toml"), text).unwrap();
        mode(&self.at("etc/stewpot/config.toml"), 0o644);
    }
    fn user(&self, text: &str) {
        std::fs::write(self.at("data/config.toml"), text).unwrap();
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.env("STEWPOT_TEST_ADMIN_FILE", self.at("etc/stewpot/config.toml")).current_dir(self.at("ws")).stdin(Stdio::null());
        c.arg("--data-dir").arg(self.at("data")).arg("--copies-dir").arg(self.at("copies")).arg("--fake-model").arg(self.at("script.json"));
        c
    }
    fn say(&self, args: &[&str]) -> (bool, String) {
        let o = self.cmd().args(args).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    }
}

struct Client {
    child: Child,
    lines: std::io::Lines<BufReader<std::process::ChildStdout>>,
    id: u64,
}

impl Client {
    fn new(c: &Computer) -> Self {
        let mut child = c.cmd().args(["serve", "--stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut c = Client { child, lines, id: 0 };
        c.call("initialize", json!({"protocol_version": "0.1", "client": {"name": "test", "version": "0"}})).unwrap();
        c
    }
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.id += 1;
        writeln!(self.child.stdin.as_mut().unwrap(), "{}", json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})).unwrap();
        loop {
            let v: Value = serde_json::from_str(&self.lines.next().unwrap().unwrap()).unwrap();
            if v["id"] == self.id {
                return if v["error"].is_null() { Ok(v["result"].clone()) } else { Err(v["error"]["message"].to_string()) };
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

#[test]
fn nothing_starts_without_the_limits_of_the_administrator() {
    let c = Computer::new("mode = \"plan\"\n");
    assert!(c.say(&["run", "ping"]).0);
    let sessions = || c.say(&["sessions"]).1.lines().count();
    let had = sessions();
    let file = c.at("etc/stewpot/config.toml");
    type Break<'a> = Box<dyn Fn() + 'a>;
    let ways: [(&str, Break, Break); 4] = [
        ("can be written by others", Box::new(|| mode(&file, 0o666)), Box::new(|| mode(&file, 0o644))),
        ("can be written by others", Box::new(|| mode(&c.at("etc/stewpot"), 0o777)), Box::new(|| mode(&c.at("etc/stewpot"), 0o755))),
        ("line 1", Box::new(|| c.admin("mode = plan")), Box::new(|| c.admin("mode = \"plan\"\n"))),
        ("not a setting", Box::new(|| c.admin("[admin]\nlocked = [\"moddel\"]")), Box::new(|| c.admin("mode = \"plan\"\n"))),
    ];
    let mut running = Client::new(&c);
    let ws = c.at("ws");
    for (why, spoil, mend) in &ways {
        spoil();
        for args in [&["run", "ping"][..], &["serve", "--stdio"], &["telemetry", "show"], &["config", "show"]] {
            let (ok, said) = c.say(args);
            assert!(!ok && said.contains(why) && said.contains("does not start any session"), "{args:?}: {said}");
        }
        let (ok, said) = c.say(&["config", "check"]);
        assert!(!ok && said.contains(why), "{said}");
        // A service that already runs notices it too.
        let e = running.call("session/create", json!({"workspace": ws})).unwrap_err();
        assert!(e.contains(why), "{e}");
        mend();
        assert_eq!(sessions(), had);
        assert!(c.say(&["config", "check"]).0);
    }
    running.call("session/create", json!({"workspace": ws})).unwrap();
}

#[test]
fn what_is_locked_or_limited_holds_for_every_way_to_start_a_session() {
    let c = Computer::new("model = \"fake/fake-model\"\nmode = \"manual\"\n[budgets]\nmax_turns = 3\n[admin]\nlocked = [\"model\", \"allow\", \"mcp_servers\", \"storage.scratch\"]\nlimited = [\"mode\", \"budgets\"]\n");
    c.user("model = \"fake/other\"\nmode = \"auto\"\n[[allow]]\nid = \"all\"\nmatch = \"tool\"\ntool = \"*\"\n");
    let ws = c.at("ws");
    let mut a = Client::new(&c);
    for (params, why) in [
        (json!({"mode": "auto", "acknowledge_no_sandbox": true}), "no mode looser than manual"),
        (json!({"mode": "dangerous", "acknowledge_no_sandbox": true}), "no mode looser than manual"),
        (json!({"model": "fake/other"}), "locked the model"),
        (json!({"allow": [{"id": "x", "match": "tool", "tool": "*"}]}), "locked the allow rules"),
        (json!({"mcp_servers": [{"name": "x", "command": "true"}]}), "locked the MCP servers"),
    ] {
        let mut p = params;
        p["workspace"] = json!(ws);
        let e = a.call("session/create", p.clone()).unwrap_err();
        assert!(e.contains(why), "{p}: {e}");
    }
    for sources in [json!([]), json!([{"kind": "user"}, {"kind": "project"}])] {
        let s = a.call("session/create", json!({"workspace": ws, "config_sources": sources, "budgets": {"max_turns": 50}})).unwrap();
        let id = s["session_id"].clone();
        assert_eq!((&s["mode"], &s["model"]), (&json!("manual"), &json!("fake/fake-model")), "{sources}");
        let got = a.call("config/get", json!({"session_id": id})).unwrap();
        assert_eq!(got["budgets"]["max_turns"], 3, "{got}");
        assert!(a.call("policy/get", json!({"session_id": id})).unwrap()["allow"].as_array().unwrap().is_empty());
        assert!(a.call("mode/set", json!({"session_id": id, "mode": "auto"})).unwrap_err().contains("no mode looser"));
        a.call("mode/set", json!({"session_id": id, "mode": "plan"})).unwrap();
        assert!(a.call("session/set_model", json!({"session_id": id, "model": "fake/other"})).unwrap_err().contains("locked the model"));
    }
    let (ok, said) = c.say(&["--scratch-dir", "/nowhere", "run", "ping"]);
    assert!(!ok && said.contains("locked storage.scratch"), "{said}");
}

/// A session from before is held to what the administrator says now.
#[test]
fn a_session_that_goes_on_is_brought_in_line() {
    let c = Computer::new("");
    let ws = c.at("ws");
    let id = {
        let mut a = Client::new(&c);
        let s = a.call("session/create", json!({"workspace": ws, "mode": "auto", "model": "fake/other", "acknowledge_no_sandbox": true})).unwrap();
        assert_eq!(s["mode"], "auto");
        s["session_id"].clone()
    };
    c.admin("model = \"fake/fake-model\"\nmode = \"manual\"\n[admin]\nlocked = [\"model\"]\nlimited = [\"mode\"]\n");
    let s = Client::new(&c).call("session/resume", json!({"session_id": id})).unwrap();
    assert_eq!((&s["mode"], &s["model"]), (&json!("manual"), &json!("fake/fake-model")));
}

#[test]
fn every_setting_is_shown_with_where_it_comes_from() {
    let c = Computer::new("model = \"fake/fake-model\"\nmode = \"manual\"\n[limits]\nmemory = \"3 GB\"\n[storage]\nscratch_max = \"off\"\n[[deny]]\nid = \"no-prod\"\nmatch = \"host\"\nhost = \"prod.example\"\n[admin]\nlocked = [\"model\", \"hooks\"]\nlimited = [\"mode\"]\n");
    c.user("model = \"fake/other\"\nmode = \"plan\"\nreviewer_model = \"fake/r\"\n[[deny]]\nid = \"mine\"\nmatch = \"tool\"\ntool = \"x.y\"\n[[hooks]]\nname = \"h\"\nevent = \"post_tool\"\ncommand = \"echo hush\"\n[flags]\n\"tools.search\" = false\n");
    let (ok, said) = c.say(&["config", "show"]);
    assert!(ok, "{said}");
    let line = |key: &str, parts: &[&str]| assert!(said.lines().any(|l| l.split_whitespace().next() == Some(key) && parts.iter().all(|p| l.contains(p))), "{key} {parts:?} in\n{said}");
    line("model", &["fake/fake-model", "administrator, locked"]);
    line("mode", &["plan", "user, limited"]);
    line("reviewer_model", &["fake/r", "user"]);
    line("limits.memory", &["3.0 GB", "administrator, limited"]);
    line("storage.scratch_max", &["off", "administrator"]);
    line("deny", &["no-prod", "administrator"]);
    line("deny", &["mine", "user"]);
    line("hooks", &["not set", "locked"]);
    line("flags.tools.search", &["false", "user"]);
    assert!(said.contains("model: locked by the administrator") && !said.contains("hush"), "{said}");

    // Trying one out changes nothing.
    let new = c.at("new.toml");
    std::fs::write(&new, "mode = \"manual\"\n[admin]\nlocked = [\"mode\"]\n").unwrap();
    let new = new.to_str().unwrap();
    assert!(c.say(&["config", "check", new]).0);
    let (_, said) = c.say(&["config", "show", "--with", new, "--json"]);
    let v: Value = serde_json::from_str(&said).unwrap();
    assert!(v["settings"].as_array().unwrap().iter().any(|s| s["key"] == "mode" && s["value"] == "manual" && s["held"] == "locked"), "{v}");
    assert!(c.say(&["config", "show"]).1.contains("administrator, locked"));
    std::fs::write(new, "[admin]\nlocked = [\"mod\"]\n").unwrap();
    let (ok, said) = c.say(&["config", "check", new]);
    assert!(!ok && said.contains("\"mod\""), "{said}");
}

/// Settings of earlier versions move to `config.toml` once, and nothing in there is lost.
#[test]
fn older_settings_are_taken_over_and_comments_stay() {
    let c = Computer::new("");
    let mine = "# mine\nmodel = \"fake/fake-model\" # the good one\n\n[flags]\n\"tools.search\" = true\n";
    c.user(mine);
    std::fs::create_dir_all(c.at("data/auth")).unwrap();
    let old = c.at("data/auth/telemetry.json");
    let write = |v: Value| std::fs::write(&old, v.to_string()).unwrap();
    write(json!({"endpoint": "https://me:p%40ss@collector.example/otlp", "allow_internal": true, "include_content": true, "headers": {"x-team": "praline"}}));
    std::fs::write(c.at("data/auth/notices.json"), json!({"owner": "somebody", "web": true, "kinds": ["budget_exceeded"], "webhook": {"url": "https://hooks.example/hush", "secret": "whsec_x"}}).to_string()).unwrap();

    let (ok, said) = c.say(&["telemetry", "show"]);
    assert!(ok && said.contains("collector.example") && said.contains("authorization, x-team") && said.contains("WITH prompts"), "{said}");
    assert!(c.say(&["run", "ping"]).0);
    let now = std::fs::read_to_string(c.at("data/config.toml")).unwrap();
    assert!(now.starts_with(mine), "{now}");
    for part in ["endpoint = \"https://collector.example/otlp\"", "allow_internal = true", "include_content = true", "web = true", "kinds = [\"budget_exceeded\"]"] {
        assert!(now.contains(part), "{part} in {now}");
    }
    for secret in ["praline", "p%40ss", "p@ss", "hush", "whsec"] {
        assert!(!now.contains(secret), "{secret} in {now}");
    }
    assert!(!old.exists());
    let values = std::fs::read_to_string(c.at("data/auth/telemetry-headers.json")).unwrap();
    // me:p@ss
    assert!(values.contains("praline") && values.contains("Basic bWU6cEBzcw=="), "{values}");
    let notices = std::fs::read_to_string(c.at("data/auth/notices.json")).unwrap();
    assert!(notices.contains("hush") && notices.contains("whsec_x") && !notices.contains("budget_exceeded"), "{notices}");

    // What cannot be moved stays where it is and in use.
    assert!(c.say(&["telemetry", "off"]).0);
    assert!(!std::fs::read_to_string(c.at("data/config.toml")).unwrap().contains("collector.example"));
    write(json!({"endpoint": "https://collector.example/?key=hush"}));
    assert!(c.say(&["telemetry", "show"]).1.contains("collector.example"));
    assert!(old.exists() && !std::fs::read_to_string(c.at("data/config.toml")).unwrap().contains("hush"));
}

#[test]
fn a_mistake_in_the_users_file_is_no_missing_file() {
    let c = Computer::new("");
    c.user("[[deny]]\nid = \"mine\"\nmatch = \"tool\"\ntool = \"core.shell\"\n");
    let mut a = Client::new(&c);
    let ws = c.at("ws");
    let create = json!({"workspace": ws, "config_sources": [{"kind": "user"}]});
    a.call("session/create", create.clone()).unwrap();
    c.user("[[deny]]\nid = \"mine\n");
    let e = a.call("session/create", create).unwrap_err();
    assert!(e.contains("cannot be used"), "{e}");
}

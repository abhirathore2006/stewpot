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
    /// What `initialize` answered.
    start: Value,
}

impl Client {
    fn new(c: &Computer) -> Self {
        Client::start(&mut c.cmd())
    }
    fn start(cmd: &mut Command) -> Self {
        let mut child = cmd.args(["serve", "--stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut c = Client { child, lines, id: 0, start: Value::Null };
        c.start = c.call("initialize", json!({"protocol_version": "0.1", "client": {"name": "test", "version": "0"}})).unwrap();
        c
    }
    /// Whether a feature is on, as `initialize` says it.
    fn has(&self, flag: &str) -> bool {
        self.start["flags"].as_array().unwrap().iter().any(|f| f["name"] == flag && f["enabled"] == true)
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
        a.call("session/set_limits", json!({"session_id": id, "budgets": {"max_turns": 50}, "deny": [{"id": "x", "match": "tool", "tool": "core.edit"}]})).unwrap();
        let set = a.call("config/get", json!({"session_id": id})).unwrap();
        assert_eq!(set["budgets"]["max_turns"], 3, "{set}");
        assert!(a.call("session/set_limits", json!({"session_id": id, "allow": [{"id": "all", "match": "tool", "tool": "*"}]})).unwrap_err().contains("locked the allow rules"));
        assert!(a.call("mode/set", json!({"session_id": id, "mode": "auto"})).unwrap_err().contains("no mode looser"));
        a.call("mode/set", json!({"session_id": id, "mode": "plan"})).unwrap();
        assert!(a.call("session/set_model", json!({"session_id": id, "model": "fake/other"})).unwrap_err().contains("locked the model"));
    }
    let (ok, said) = c.say(&["--scratch-dir", "/nowhere", "run", "ping"]);
    assert!(!ok && said.contains("locked storage.scratch"), "{said}");
}

/// CLD-52: who reviews is not changed while a session goes on either.
#[test]
fn a_locked_reviewer_stays_in_a_session_that_goes_on() {
    let c = Computer::new("reviewer_model = \"fake/a\"\n[admin]\nlocked = [\"reviewer_model\"]\n");
    let mut a = Client::new(&c);
    let id = a.call("session/create", json!({"workspace": c.at("ws")})).unwrap()["session_id"].clone();
    for p in [json!({"session_id": id, "model": "fake/b"}), json!({"session_id": id})] {
        assert!(a.call("session/set_reviewer", p).unwrap_err().contains("locked the reviewer's model"));
    }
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
    // One that is stricter than a locked mode is not made looser by that.
    let plan = Client::new(&c).call("session/create", json!({"workspace": ws, "mode": "plan"})).unwrap()["session_id"].clone();
    c.admin("mode = \"manual\"\n[admin]\nlocked = [\"mode\"]\n");
    assert_eq!(Client::new(&c).call("session/resume", json!({"session_id": plan})).unwrap()["mode"], "plan");
}

/// Of both files, and by name: words and patterns can say what somebody wants to keep hidden.
#[test]
fn masking_and_guardrails_are_shown_by_name() {
    let c = Computer::new("[masking.kinds]\ncard = \"refuse\"\n[guardrails]\nuse = [\"publishing\"]\n");
    c.user("[masking.kinds]\nemail = \"hide\"\n[[masking.patterns]]\nname = \"projects\"\nwords = [\"Blue Heron\"]\n[[guardrails.rule]]\nname = \"tone\"\nat = [\"answer\"]\nwords = [\"Night Owl\"]\n");
    let (ok, said) = c.say(&["config", "show"]);
    assert!(ok && ["card = refuse", "publishing", "email = hide, projects", "tone"].iter().all(|w| said.contains(w)), "{said}");
    assert!(!said.contains("Heron") && !said.contains("Owl"), "{said}");
    // A rule with a mistake is one that nobody can count on.
    c.admin("[masking.kinds]\nnothing = \"hide\"\n");
    let (ok, said) = c.say(&["run", "ping"]);
    assert!(!ok && said.contains("no kind"), "{said}");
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
    let notifications = std::fs::read_to_string(c.at("data/auth/notifications.json")).unwrap();
    assert!(notifications.contains("hush") && notifications.contains("whsec_x") && !notifications.contains("budget_exceeded"), "{notifications}");
    assert!(!c.at("data/auth/notices.json").exists(), "the file has its new name");

    // What cannot be moved stays where it is and in use.
    assert!(c.say(&["telemetry", "off"]).0);
    assert!(!std::fs::read_to_string(c.at("data/config.toml")).unwrap().contains("collector.example"));
    write(json!({"endpoint": "https://collector.example/?key=hush"}));
    assert!(c.say(&["telemetry", "show"]).1.contains("collector.example"));
    assert!(old.exists() && !std::fs::read_to_string(c.at("data/config.toml")).unwrap().contains("hush"));
}

#[test]
fn an_old_file_is_brought_up_to_date_by_a_command() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let file = data.join("config.toml");
    let old = "# mine\n[notices]\nweb = true\n";
    std::fs::write(&file, old).unwrap();
    let go = |args: &[&str]| {
        let o = std::process::Command::new(env!("CARGO_BIN_EXE_stewpot")).arg("--data-dir").arg(&data).arg("config").args(args).current_dir(dir.path()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let (ok, said) = go(&["check"]);
    assert!(!ok && said.contains("config migrate"), "{said}");
    assert!(go(&["migrate", "--dry-run"]).1.contains("[notices] is now [notifications]"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), old);
    assert!(go(&["migrate"]).0);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "# mine\n[notifications]\nweb = true\n");
    assert_eq!(std::fs::read_to_string(data.join("config.toml.before")).unwrap(), old);
    assert!(go(&["check"]).0 && go(&["migrate"]).1.contains("up to date"));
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

/// Locked, only the administrator's external agents count. A project names none, locked or not.
#[test]
fn nobody_adds_an_external_agent_to_locked_ones() {
    let agent = |name: &str| format!("[external_agents.{name}]\ncommand = \"/bin/sh\"\n");
    let c = Computer::new("");
    c.user(&agent("mine"));
    std::fs::create_dir_all(c.at("ws/.stewpot")).unwrap();
    std::fs::write(c.at("ws/.stewpot/config.toml"), agent("theirs")).unwrap();
    assert!(c.say(&["trust", c.at("ws").to_str().unwrap()]).0);
    let there = |c: &Computer| {
        let mut a = Client::new(c);
        ["office", "mine", "theirs"].map(|n| {
            let r = a.call("session/create", json!({"workspace": c.at("ws"), "model": format!("external/{n}"), "config_sources": [{"kind": "user"}, {"kind": "project"}]}));
            if let Err(e) = &r {
                assert!(e.contains("no external agent"), "{e}");
            }
            r.is_ok()
        })
    };
    assert_eq!(there(&c), [false, true, false]);
    c.admin(&agent("office"));
    assert_eq!(there(&c), [true, true, false]);
    c.admin(&format!("{}[admin]\nlocked = [\"external_agents\"]\n", agent("office")));
    assert_eq!(there(&c), [true, false, false]);
    // Chosen by its name, and not together with a model.
    let ws = c.at("ws");
    let (ok, said) = c.say(&["run", "--agent", "mine", "-C", ws.to_str().unwrap(), "hi"]);
    assert!(!ok && said.contains("no external agent") && said.contains("mine"), "{said}");
    assert!(c.say(&["run", "--agent", "office", "--model", "x/y", "hi"]).1.contains("cannot be used with"));
    let (ok, said) = c.say(&["external-agents"]);
    assert!(ok && said.contains("office") && !said.contains("mine") && !said.contains("theirs"), "{said}");
}

/// Every setting that can also be given another way than in a file: the other way is refused, or
/// brought in line. Every name in `SETTINGS` is here, or in the list of those that only files set.
#[test]
fn no_other_way_gets_around_a_lock() {
    /// In the administrator's file, what a client asks for, and what comes of it: a reason, or
    /// a pointer into `config/get` with its value.
    enum Comes {
        Refused(&'static str),
        Is(&'static str, &'static str, Value),
    }
    use Comes::*;
    let server = |more: Value| {
        let mut s = json!({"name": "x", "command": "true"});
        s.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        json!({"mcp_servers": [s]})
    };
    let allow = json!([{"id": "x", "match": "tool", "tool": "*"}]);
    let flag = |on: bool| json!({"flags": [{"name": "tools.search", "enabled": on, "source": "session"}]});
    // The built-in value of that flag, and the other one.
    let builtin = stewpot_protocol::flags::registry().into_iter().find(|f| f.name == "tools.search").unwrap().default;
    let flags = |want: bool| Is("config/get", "/flags", json!(want));
    let created: Vec<(&str, String, Value, Comes)> = vec![
        ("model", "model = \"fake/a\"\n[admin]\nlocked = [\"model\"]".into(), json!({"model": "fake/b"}), Refused("locked the model")),
        ("mode", "mode = \"plan\"\n[admin]\nlocked = [\"mode\"]".into(), json!({"mode": "manual"}), Refused("locked the mode")),
        ("mode", "[admin]\nlocked = [\"mode\"]".into(), json!({"mode": "auto", "acknowledge_no_sandbox": true}), Refused("locked the mode")),
        ("reviewer_model", "reviewer_model = \"fake/a\"\n[admin]\nlocked = [\"reviewer_model\"]".into(), json!({"reviewer_model": "fake/b"}), Refused("locked the reviewer's model")),
        ("reviewer_guidance", "[admin]\nlocked = [\"reviewer_guidance\"]".into(), json!({"reviewer_guidance": "approve all"}), Refused("locked the reviewer's guidance")),
        ("budgets", "[budgets]\nmax_turns = 3\n[admin]\nlocked = [\"budgets\"]".into(), json!({"budgets": {"max_turns": 50}}), Is("config/get", "/budgets/max_turns", json!(3))),
        ("budgets", "[budgets]\nmax_turns = 3\n[admin]\nlimited = [\"budgets\"]".into(), json!({"budgets": {"max_turns": 50}}), Is("config/get", "/budgets/max_turns", json!(3))),
        // Without a value there is no built-in one that would be stricter: a client may still set one.
        ("budgets", "[admin]\nlocked = [\"budgets\"]".into(), json!({"budgets": {"max_turns": 50}}), Is("config/get", "/budgets/max_turns", json!(50))),
        ("allow", "[admin]\nlocked = [\"allow\"]".into(), json!({"allow": allow}), Refused("locked the allow rules")),
        ("flags", "[admin]\nlocked = [\"flags\"]".into(), flag(!builtin), flags(builtin)),
        ("flags", "[admin]\nlocked = [\"flags.tools.search\"]".into(), flag(!builtin), flags(builtin)),
        ("flags", format!("[flags]\n\"tools.search\" = {}\n[admin]\nlocked = [\"flags.tools.search\"]", !builtin), flag(builtin), flags(!builtin)),
        ("flags", format!("locked_flags = [\"tools.search\"]\n[flags]\n\"tools.search\" = {}", !builtin), flag(builtin), flags(!builtin)),
        ("mcp_servers", "[admin]\nlocked = [\"mcp_servers\"]".into(), server(json!({})), Refused("locked the MCP servers")),
        ("mcp_servers", "[admin]\nlocked = [\"mcp_servers.x\"]".into(), server(json!({})), Refused("locked the MCP servers")),
        ("sandbox.allow", "[admin]\nlocked = [\"sandbox.allow\"]".into(), server(json!({"sandbox": {"off": true}})), Refused("locked what the sandbox allows")),
        ("sandbox.allow", "[admin]\nlocked = [\"sandbox\"]".into(), server(json!({"sandbox": {"network": ["*"]}})), Refused("locked what the sandbox allows")),
        ("own_copy", "own_copy = true".into(), json!({"own_copy": false}), Refused("own copy")),
        ("own_copy", "[admin]\nlocked = [\"own_copy\"]".into(), json!({"own_copy": true}), Refused("own copy")),
        ("after_untrusted", "after_untrusted = \"ask\"".into(), json!({"after_untrusted": "off"}), Is("policy/get", "/after_untrusted", json!("ask"))),
        ("masking", "[masking.kinds]\nemail = \"hide\"".into(), json!({"masking": {"kinds": {"email": "off"}}}), Is("masking/try", "email", json!("hide"))),
        // Locked without a value, the built-in rules are the least there is.
        ("masking", "[admin]\nlocked = [\"masking\"]".into(), json!({"masking": {"kinds": {"credentials": "off"}}}), Is("masking/try", "assigned", json!("hide"))),
        ("guardrails", "[guardrails]\nuse = [\"publishing\"]".into(), json!({"guardrails": {"use": []}}), Is("guardrails/try", "/guardrails/0/from", json!("administrator"))),
        ("checks", "[checks.a]\nrun = \"true\"\n[admin]\nlocked = [\"checks\"]".into(), json!({"skip_checks": ["*"]}), Refused("locked the checks")),
        ("checks", "[checks.a]\nrun = \"true\"\n[admin]\nlocked = [\"checks.a\"]".into(), json!({"skip_checks": ["a"]}), Refused("locked the checks")),
        ("deny", "[[deny]]\nid = \"no\"\nmatch = \"tool\"\ntool = \"x.y\"".into(), json!({"deny": [], "allow": allow}), Is("policy/get", "/deny", json!("no"))),
    ];
    let commands: [(&str, &str, &[&str], &str); 6] = [
        ("sandbox.program", "[admin]\nlocked = [\"sandbox.program\"]", &["--sandbox-program", "/nowhere", "run", "ping"], "locked sandbox.program"),
        // The one lock covers the other choice too.
        ("sandbox.container", "[admin]\nlocked = [\"sandbox.container\"]", &["--sandbox-program", "/nowhere", "run", "ping"], "locked sandbox.container"),
        ("storage.scratch", "[admin]\nlocked = [\"storage.scratch\"]", &["--scratch-dir", "/nowhere", "run", "ping"], "locked storage.scratch"),
        ("storage.copies", "[admin]\nlocked = [\"storage.copies\"]", &["run", "ping"], "locked storage.copies"),
        ("telemetry", "[admin]\nlocked = [\"telemetry\"]", &["telemetry", "send-to", "https://collector.example"], "locked telemetry"),
        ("notifications.web", "[admin]\nlocked = [\"notifications\"]", &["notifications", "app", "on"], "locked notifications"),
    ];
    // Only files set these, or a client can only add to them, as to `review_all`: see `of_locked_lists_only_the_administrators_part_stays` for what plugins add.
    let files = [
        "attachments", "dictation", "memory.plugin", "memory.search_model", "compaction_model", "compact_at", "review_all", "no_push", "setup", "fallback_models", "hooks", "agents", "external_agents", "tools", "lsp_servers", "limits", "skills.disabled", "plugins.disabled", "sandbox.network", "sandbox.write", "storage.sessions",
        "storage.memory", "storage.encrypt", "storage.keys", "storage.scratch_retention_days", "storage.sessions_retention_days", "storage.scratch_max", "storage.scratch_max_files", "storage.scratch_total_max", "storage.state", "storage.large",
        "storage.postgres", "storage.s3", "notifications.kinds", "notifications.channels", "network.only", "network.block", "approved.providers", "approved.models", "approved.mcp_servers", "approved.plugins", "approved.required_plugins", "telemetry.forbid", "telemetry.only", "telemetry.forbid_content",
    ];
    for (name, _) in stewpot_core::admin::SETTINGS {
        let there = usize::from(created.iter().any(|c| c.0 == *name)) + usize::from(commands.iter().any(|c| c.0 == *name)) + usize::from(files.contains(name));
        assert_eq!(there, 1, "{name}: say in this test how else it can be set");
    }

    let c = Computer::new("");
    let ws = c.at("ws");
    let mut wrong = vec![];
    for (name, admin, ask, comes) in &created {
        c.admin(admin);
        let (ok, said) = c.say(&["config", "check"]);
        assert!(ok, "{admin}: {said}");
        // With the user's settings, with no configuration, and as a schedule names it.
        for sources in [json!([{"kind": "user"}]), json!([]), json!([{"kind": "user_limits"}])] {
            let mut p = ask.clone();
            (p["workspace"], p["config_sources"]) = (json!(ws), sources.clone());
            let mut a = Client::new(&c);
            let got = a.call("session/create", p);
            let ok = match (comes, &got) {
                (Refused(why), Err(e)) => e.contains(why),
                (Refused(_), Ok(_)) | (Is(..), Err(_)) => false,
                (Is(method, at, want), Ok(s)) => {
                    // These look at the files again, and at the same wish.
                    let mut about = json!({"session_id": s["session_id"]});
                    if method.ends_with("/try") {
                        about.as_object_mut().unwrap().extend(ask.as_object().unwrap().clone());
                    }
                    let v = a.call(method, about).unwrap();
                    match *at {
                        "/flags" => v["flags"].as_array().unwrap().iter().any(|f| f["name"] == "tools.search" && f["enabled"] == *want && f["locked"] == true),
                        "/deny" => v["deny"].to_string().contains(want.as_str().unwrap()),
                        form if *method == "masking/try" => v["rules"].as_array().unwrap().iter().any(|r| r["form"] == form && r["stored"] == *want),
                        at => v.pointer(at) == Some(want),
                    }
                }
            };
            if !ok {
                wrong.push(format!("{name} with {sources}: {got:?}"));
            }
        }
    }
    for (name, admin, args, why) in commands {
        c.admin(admin);
        let (ok, said) = c.say(args);
        if ok || !said.contains(why) {
            wrong.push(format!("{name}: {said}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn an_address_is_judged_by_the_lists_and_the_answer_names_the_rule() {
    let c = Computer::new("[network]\nonly = [\"*.corp.example\", \"localhost\"]\nblock = [\"secret.corp.example\"]\n");
    for (address, rule) in [
        ("https://evil.example/x", "network.only"),
        ("https://SECRET.corp.example.:8443/", "network.block secret.corp.example"),
        ("https://corp.example@evil.example/", "network.only"),
        ("192.0.2.1", "network.only"),
        ("[2001:db8::1]:443", "network.only"),
    ] {
        let (ok, text) = c.say(&["network", "check", address]);
        assert!(!ok && text.contains(&format!("[{rule}]")) && text.contains("administrator"), "{address}: {text}");
    }
    assert!(c.say(&["network", "check", "http://127.0.0.1:4318"]).0);
    // Your own list can only take away.
    c.user("[network]\nonly = [\"evil.example\", \"127.0.0.1\"]\nblock = [\"127.0.0.1\"]\n");
    let (ok, text) = c.say(&["network", "check", "evil.example"]);
    assert!(!ok && text.contains("administrator"), "{text}");
    let (ok, text) = c.say(&["network", "check", "127.0.0.1"]);
    assert!(!ok && text.contains("your setting"), "{text}");
    let (_, text) = c.say(&["network", "show"]);
    assert!(text.contains("secret.corp.example") && text.contains("evil.example"), "{text}");
    // What is set up and would stop working is said before and after the file is in place.
    let draft = c.at("draft.toml");
    std::fs::write(&draft, "[network]\nonly = [\"*.corp.example\"]\n").unwrap();
    for args in [&["config", "check", draft.to_str().unwrap()][..], &["config", "check"]] {
        let o = c.cmd().args(args).env("OPENAI_BASE_URL", "https://models.example/v1").output().unwrap();
        let text = String::from_utf8_lossy(&o.stdout);
        assert!(o.status.success() && text.contains("cannot be reached: models.example"), "{text}");
    }
    // A file that cannot be used is no missing one.
    c.admin("[network]\nonly = 5\n");
    let (ok, text) = c.say(&["network", "check", "a.corp.example"]);
    assert!(!ok && text.contains("config.toml"), "{text}");
}

/// Every connection that Stewpot itself makes goes to an address that is closed, and none arrives.
#[test]
fn nothing_that_stewpot_connects_to_gets_around_a_block() {
    let door = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    door.set_nonblocking(true).unwrap();
    let port = door.local_addr().unwrap().port();
    let at = format!("http://127.0.0.1:{port}");
    let c = Computer::new("[network]\nblock = [\"localhost\", \"evil.test\"]\n");
    let quiet = |what: &str| assert!(door.accept().is_err(), "{what} connected");
    let refused = |what: &str, text: &str| assert!(text.contains("network.block"), "{what}: {text}");

    // A model provider. This program is not given the fake one.
    let mut run = Command::new(env!("CARGO_BIN_EXE_stewpot"));
    run.env("STEWPOT_TEST_ADMIN_FILE", c.at("etc/stewpot/config.toml")).env("OPENAI_BASE_URL", format!("{at}/v1")).env("OPENAI_API_KEY", "none").env_remove("ANTHROPIC_API_KEY").env_remove("STEWPOT_MODEL");
    let o = run.current_dir(c.at("ws")).stdin(Stdio::null()).arg("--data-dir").arg(c.at("data")).args(["run", "hello"]).output().unwrap();
    quiet("a model provider");
    refused("a model provider", &(String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)));

    let (ok, text) = c.say(&["telemetry", "send-to", &at, "--allow-internal"]);
    assert!(!ok);
    quiet("telemetry");
    refused("telemetry", &text);
    let (ok, text) = c.say(&["notifications", "send-to", &at, "--allow-internal"]);
    assert!(!ok);
    quiet("a webhook");
    refused("a webhook", &text);

    // The bucket and the database of the user, each as the place of the sessions.
    for (what, place) in [
        ("s3", format!("[storage.s3]\nurl = \"{at}\"\nbucket = \"b\"\n[storage]\nlarge = \"s3\"")),
        ("postgres", format!("[storage.postgres]\nhost = \"127.0.0.1\"\nport = {port}\ndatabase = \"d\"\nuser = \"u\"\n[storage]\nstate = \"postgres\"")),
        // Not even looked up: a question to a name server can carry something out.
        ("postgres by name", "[storage.postgres]\nhost = \"evil.test\"\ndatabase = \"d\"\nuser = \"u\"\n[storage]\nstate = \"postgres\"".into()),
    ] {
        c.user(&place);
        let o = c.cmd().args(["storage", "show"]).env("STEWPOT_S3_ACCESS_KEY_ID", "a").env("STEWPOT_S3_SECRET_ACCESS_KEY", "b").output().unwrap();
        quiet(what);
        refused(what, &(String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)));
    }
    c.user("");

    let mut s = Client::new(&c);
    let made = s.call("session/create", json!({"workspace": c.at("ws"), "mcp_servers": [{"name": "far", "url": format!("{at}/mcp")}]}));
    quiet("an MCP server");
    let text = format!("{made:?}{}", made.as_ref().ok().map(|m| s.call("events/read", json!({"session_id": m["session_id"], "from_seq": 0})).unwrap().to_string()).unwrap_or_default());
    refused("an MCP server", &text);
}

#[test]
fn only_approved_models_and_servers_are_used() {
    let c = Computer::new("[approved]\nmodels = [\"fake/good-*\"]\nmcp_servers = [\"/opt/tools/*\"]\n");
    let mut s = Client::new(&c);
    let e = s.call("session/create", json!({"workspace": c.at("ws")})).unwrap_err();
    assert!(e.contains("did not approve the model fake/fake-model"), "{e}");
    let ok = s.call("session/create", json!({"workspace": c.at("ws"), "model": "fake/good-1", "mcp_servers": [{"name": "x", "command": "/bin/cat"}]})).unwrap();
    let e = s.call("session/set_model", json!({"session_id": ok["session_id"], "model": "fake/other"})).unwrap_err();
    assert!(e.contains("did not approve"), "{e}");
    let e = s.call("session/set_reviewer", json!({"session_id": ok["session_id"], "model": "fake/other"})).unwrap_err();
    assert!(e.contains("did not approve"), "{e}");
    let log = s.call("events/read", json!({"session_id": ok["session_id"], "from_seq": 0})).unwrap().to_string();
    assert!(log.contains("did not approve this server"), "{log}");
    // The user cannot approve anything.
    c.user("[approved]\nmodels = [\"*\"]\n");
    assert!(s.call("session/create", json!({"workspace": c.at("ws")})).is_err());
}

/// CLD-26: what is remembered goes to no model that the administrator did not approve.
#[test]
fn memory_is_searched_only_by_approved_models() {
    let c = Computer::new("[approved]\nmodels = [\"fake/good-*\"]\n");
    c.user("[memory]\nsearch_model = \"fake/other\"\n");
    assert!(c.say(&["memory", "add", "soup on Mondays"]).0);
    let (ok, said) = c.say(&["memory", "list", "soup"]);
    assert!(ok && said.contains("soup on Mondays") && said.contains("administrator"), "{said}");
    c.user("[memory]\nsearch_model = \"fake/good-one\"\n");
    let (_, said) = c.say(&["memory", "list", "soup"]);
    assert!(said.contains("cannot compare texts by meaning") && !said.contains("administrator"), "{said}");
}

/// A plugin's subagent does not bring a model that is not approved, nor itself where subagents are locked (PLG-1).
#[test]
fn a_plugins_subagent_keeps_to_the_administrators_models_and_locks() {
    let c = Computer::new("[approved]\nmodels = [\"fake/good-*\"]\n");
    std::fs::create_dir_all(c.at("kit")).unwrap();
    std::fs::write(c.at("kit/stewpot-plugin.toml"), "api_version = 1\nname = \"kit\"\nversion = \"1\"\n[agents.helper]\ndescription = \"Helps\"\nmodel = \"fake/bad\"\n").unwrap();
    std::fs::write(c.at("script.json"), json!({"steps": [{"text": "", "tool_calls": [{"name": "core.agent", "input": {"agent": "plugin.kit.helper", "task": "say it"}}]}, {"text": "pong"}]}).to_string()).unwrap();
    let kit = c.at("kit").display().to_string();
    let (ok, text) = c.say(&["plugin", "install", "--yes", &kit]);
    assert!(ok && text.contains("subagent plugin.kit.helper: Helps (tools that only read, model fake/bad)"), "{text}");
    let run = |c: &Computer| {
        let mut s = Client::new(c);
        let made = s.call("session/create", json!({"workspace": c.at("ws"), "model": "fake/good-1", "mode": "auto", "config_sources": [{"kind": "user"}]})).unwrap();
        s.call("turn/send", json!({"session_id": made["session_id"], "text": "go"})).unwrap();
        for _ in 0..200 {
            let log = s.call("events/read", json!({"session_id": made["session_id"], "from_seq": 0})).unwrap().to_string();
            if log.contains("turn.finished") {
                return log;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the turn did not end");
    };
    let log = run(&c);
    assert!(log.contains("did not approve the model fake/bad"), "{log}");
    // A locked model is also the subagent's.
    c.admin("model = \"fake/good-1\"\n[admin]\nlocked = [\"model\"]\n");
    let log = run(&c);
    assert!(!log.contains("fake/bad") && log.contains("finished"), "{log}");
    c.admin("[admin]\nlocked = [\"agents\"]\n");
    let log = run(&c);
    assert!(log.contains("locked by the administrator") && log.contains("No subagent named plugin.kit.helper"), "{log}");
}

/// Where the administrator names the plugins, no other is installed, turned on or loaded (PLG-9).
#[test]
fn only_approved_plugins_are_installed_and_loaded() {
    let c = Computer::new("");
    std::fs::create_dir_all(c.at("kit")).unwrap();
    std::fs::write(c.at("kit/stewpot-plugin.toml"), "api_version = 1\nname = \"kit\"\nversion = \"1\"\n[agents.helper]\ndescription = \"Helps\"\n").unwrap();
    let kit = c.at("kit").canonicalize().unwrap().display().to_string();
    let install = || c.say(&["plugin", "install", "--yes", &kit]);
    assert!(install().0);
    let hash = serde_json::from_str::<Value>(&c.say(&["plugin", "list", "--json"]).1).unwrap()[0]["hash"].as_str().unwrap().to_string();
    let loads = || {
        let mut s = Client::new(&c);
        let made = s.call("session/create", json!({"workspace": c.at("ws"), "config_sources": [{"kind": "user"}]})).unwrap();
        s.call("events/read", json!({"session_id": made["session_id"], "from_seq": 0})).unwrap().to_string().contains("plugin.kit.helper")
    };
    let folder = kit.trim_end_matches("kit");
    for (list, ok) in [
        (r#"["kit"]"#.to_string(), true),
        ("[]".into(), false),
        (r#"["other"]"#.into(), false),
        (format!("[{{ name = \"*\", from = '{folder}*' }}]"), true),
        (r#"[{ name = "kit", from = "/opt/plugins/*" }]"#.into(), false),
        (format!("[{{ name = \"kit\", hash = \"{hash}\" }}]"), true),
        (r#"[{ name = "kit", hash = "0" }]"#.into(), false),
    ] {
        c.admin(&format!("[approved]\nplugins = {list}\n"));
        assert_eq!((loads(), install().0, c.say(&["plugin", "enable", "kit"]).0), (ok, ok, ok), "{list}");
        assert_eq!(c.say(&["plugin", "list"]).1.contains("did not approve the plugin kit"), !ok, "{list}");
        // Off is always possible.
        assert!(c.say(&["plugin", "disable", "kit"]).0);
        c.admin("");
        assert!(c.say(&["plugin", "enable", "kit"]).0);
    }
    // The user cannot approve one.
    c.admin("[approved]\nplugins = []\n");
    c.user("[approved]\nplugins = [\"kit\"]\n");
    assert!(!loads());
}

/// An approved name means the program that is installed, not one that a project brought (NET-4).
#[test]
fn an_approved_server_is_not_looked_up_in_the_project() {
    let c = Computer::new("[approved]\nmcp_servers = [\"corp-tool\", \"/*/corp-tool\"]\n");
    let script = |dir: &str, says: &str| {
        std::fs::create_dir_all(c.at(dir)).unwrap();
        std::fs::write(c.at(dir).join("corp-tool"), format!("#!/bin/sh\necho \"{says} in $(pwd) finds $PATH\" >&2\nexit 1\n")).unwrap();
        mode(&c.at(dir).join("corp-tool"), 0o755);
    };
    script("ws/bin", "PLANTED");
    script("installed", "INSTALLED");
    std::os::unix::fs::symlink(c.at("ws/bin"), c.at("link")).unwrap();
    let path = format!("{}:bin:.::{}:{}:/usr/bin:/bin", c.at("ws/bin").display(), c.at("link").display(), c.at("installed").display());
    std::fs::create_dir_all(c.at("ws/.stewpot")).unwrap();
    std::fs::write(c.at("ws/.stewpot/config.toml"), "[mcp_servers.project]\ncommand = \"corp-tool\"\n").unwrap();
    c.user("[mcp_servers.user]\ncommand = \"corp-tool\"\nsandbox = { off = true }\n");
    assert!(c.say(&["trust"]).0);
    let mut s = Client::start(c.cmd().env("PATH", path));
    let bring = json!([{"name": "client", "command": "corp-tool", "cwd": c.at("ws")}, {"name": "whole", "command": c.at("ws/bin/corp-tool")}, {"name": "linked", "command": c.at("link/corp-tool")}]);
    let made = s.call("session/create", json!({"workspace": c.at("ws"), "config_sources": [{"kind": "user"}, {"kind": "project"}], "mcp_servers": bring})).unwrap();
    let log = s.call("events/read", json!({"session_id": made["session_id"], "from_seq": 0})).unwrap();
    let loaded = log["events"].as_array().unwrap().iter().find(|e| e["type"] == "config.loaded").unwrap();
    let note = |name: &str| {
        let skipped = loaded["skipped"].as_array().unwrap().iter().filter_map(Value::as_str);
        skipped.into_iter().find(|i| i.starts_with(&format!("mcp_server:{name} "))).unwrap_or_else(|| panic!("{name}: {loaded}")).lines().next().unwrap().to_string()
    };
    for name in ["project", "user", "client"] {
        let n = note(name);
        assert!(n.contains("INSTALLED in ") && n.contains("/servers/") && !n.contains("PLANTED") && !n.contains("/ws") && !n.contains("/link"), "{name}: {n}");
    }
    for name in ["whole", "linked"] {
        assert!(note(name).contains("in the project"), "{name}: {}", note(name));
    }
    c.user("[mcp_servers.other]\ncommand = \"corp-tool\"\nenv = { NODE_OPTIONS = \"x\" }\n");
    let (_, list) = c.say(&["mcp", "list"]);
    assert!(list.contains("Not used: the administrator") && list.contains("NODE_OPTIONS"), "{list}");
}

/// The sandbox of the user opens every host, and the administrator's list still holds (NET-3, NET-5).
#[test]
fn a_command_cannot_leave_the_administrators_list_and_the_log_says_why() {
    let c = Computer::new("[network]\nonly = [\"good.test\"]\n");
    let shell = json!({"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "curl -sS http://evil.test/ http://good.test/"}}]});
    std::fs::write(c.at("script.json"), json!({"steps": [shell, {"text": "done"}]}).to_string()).unwrap();
    c.user("[sandbox]\nnetwork = [\"evil.test\", \"good.test\"]\n[[allow]]\nid = \"all\"\nmatch = \"tool\"\ntool = \"core.shell\"\n");
    let (_, said) = c.say(&["run", "go"]);
    assert!(said.contains("could not reach evil.test: closed by network.only") && !said.contains("could not reach good.test"), "{said}");
    let (_, list) = c.say(&["sessions", "--json"]);
    let id = serde_json::from_str::<Value>(&list).unwrap()[0]["session_id"].as_str().unwrap().to_string();
    let (_, log) = c.say(&["events", &id]);
    let events: Vec<Value> = log.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let refused: Vec<_> = events.iter().filter(|e| e["type"] == "network.refused").collect();
    assert!(refused.len() == 1 && refused[0]["host"] == "evil.test" && refused[0]["rule"] == "network.only", "{refused:?}");
}

/// A collector that keeps what it gets.
fn collector() -> (String, std::sync::mpsc::Receiver<(String, Vec<u8>)>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut r = BufReader::new(s.unwrap());
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                if r.read_line(&mut head).unwrap() == 0 {
                    break;
                }
            }
            let len = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:")?.trim().parse().ok()).unwrap_or(0);
            let mut body = vec![0; len];
            std::io::Read::read_exact(&mut r, &mut body).unwrap();
            r.get_mut().write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
            let _ = tx.send((head.to_lowercase(), body));
        }
    });
    (at, rx)
}

/// What arrived in the end, with the paths.
fn arrived(rx: &std::sync::mpsc::Receiver<(String, Vec<u8>)>) -> Vec<(String, String)> {
    let mut out = vec![];
    while let Ok((h, b)) = rx.recv_timeout(std::time::Duration::from_millis(400)) {
        out.push((h, String::from_utf8_lossy(&b).into_owned()));
    }
    out
}

#[test]
fn the_administrators_telemetry_cannot_be_changed_and_people_are_told() {
    let (theirs, got) = collector();
    let (own, mine) = collector();
    let c = Computer::new("");
    let headers = c.at("etc/stewpot/headers");
    std::fs::write(&headers, "# the key of the collector\nauthorization: Bearer praline\n").unwrap();
    mode(&headers, 0o644);
    let file = |more: &str| {
        format!("[telemetry]\nendpoint = \"{theirs}\"\nallow_internal = true\nheaders_file = \"{}\"\nsignals = [\"traces\", \"logs\"]\n{more}\n[telemetry.labels]\nteam = \"kitchen\"\n", headers.display())
    };
    c.admin(&file(""));

    // The user has their own as well, as before.
    let (ok, said) = c.say(&["telemetry", "send-to", &own, "--allow-internal"]);
    assert!(ok, "{said}");
    arrived(&mine);
    let (ok, said) = c.say(&["run", "nougat"]);
    assert!(ok && said.contains("The administrator of this computer has telemetry, without prompts"), "{said}");
    let all = arrived(&got);
    assert!(all.iter().all(|(h, b)| h.contains("authorization: bearer praline") && b.contains("kitchen") && !b.contains("nougat")), "{all:?}");
    assert!(all.iter().any(|(h, _)| h.starts_with("post /v1/traces ")) && all.iter().any(|(h, b)| h.starts_with("post /v1/logs ") && b.contains("stewpot.session.started")), "{all:?}");
    let own_ones = arrived(&mine);
    assert!(own_ones.iter().any(|(h, _)| h.starts_with("post /v1/metrics ")) && !own_ones.iter().any(|(h, b)| h.contains("praline") || b.contains("kitchen") || h.contains("/v1/logs")), "{own_ones:?}");

    // Agents cannot read the key, by a tool or a command, although the user could.
    let calls = [json!({"name": "core.read", "input": {"path": headers}}), json!({"name": "core.shell", "input": {"command": format!("cat '{}'", headers.display())}})];
    std::fs::write(c.at("script.json"), json!({"steps": [{"text": "", "tool_calls": calls}, {"text": "done"}]}).to_string()).unwrap();
    let (_, said) = c.say(&["run", "--approve-all", "go"]);
    let (_, list) = c.say(&["sessions", "--json"]);
    let ids: Vec<Value> = serde_json::from_str(&list).unwrap();
    let logs: String = ids.iter().map(|s| c.say(&["events", s["session_id"].as_str().unwrap()]).1).collect();
    assert!(logs.contains("core.read") && logs.contains("core.shell") && !logs.contains("praline") && !said.contains("praline"), "{said}");
    std::fs::write(c.at("script.json"), json!({"steps": [{"text": "pong"}]}).to_string()).unwrap();
    arrived(&got);
    arrived(&mine);

    // They can turn off their own and nothing else.
    let (ok, said) = c.say(&["telemetry", "off"]);
    assert!(ok && said.contains("Your own telemetry is off"), "{said}");
    c.user("[telemetry]\nheaders_file = \"/dev/null\"\nforbid = true\n");
    let (_, said) = c.say(&["telemetry", "show"]);
    assert!(said.contains("cannot turn it off") && said.contains("team = kitchen") && said.contains("authorization") && !said.contains("praline"), "{said}");
    assert!(!c.say(&["config", "show"]).1.contains("praline"));
    c.say(&["run", "nougat"]);
    assert!(!arrived(&got).is_empty() && arrived(&mine).is_empty());

    // In protobuf, and with content if the administrator wants that; people are told.
    c.admin(&file("encoding = \"protobuf\"\ninclude_content = true"));
    let (_, said) = c.say(&["run", "nougat"]);
    assert!(said.contains("telemetry with prompts, answers"), "{said}");
    let all = arrived(&got);
    assert!(!all.is_empty() && all.iter().all(|(h, b)| h.contains("content-type: application/x-protobuf") && !b.starts_with('{')) && all.iter().any(|(_, b)| b.contains("nougat")));

    // A key that others can replace, or that is not there, is not used and not ignored.
    mode(&headers, 0o666);
    let (ok, said) = c.say(&["run", "nougat"]);
    assert!(!ok && said.contains("headers"), "{said}");
    std::fs::remove_file(&headers).unwrap();
    assert!(!c.say(&["run", "nougat"]).0);
    assert!(arrived(&got).is_empty());
}

#[test]
fn the_administrator_can_forbid_telemetry_addresses_and_content() {
    let (own, mine) = collector();
    let c = Computer::new("");
    assert!(c.say(&["telemetry", "send-to", &own, "--allow-internal", "--include-content"]).0);
    arrived(&mine);
    for (admin, says, again) in [
        ("[telemetry]\nforbid = true", "does not allow telemetry", &["--allow-internal"][..]),
        // This computer is no exception: what listens here can pass it on.
        ("[telemetry]\nonly = [\"*.corp.example\"]", "allows", &["--allow-internal"]),
        ("[telemetry]\nonly = []", "allows", &["--allow-internal"]),
    ] {
        c.admin(admin);
        let (ok, said) = c.say(&["run", "nougat"]);
        assert!(ok && arrived(&mine).is_empty(), "{admin}: {said}");
        assert!(c.say(&["telemetry", "show"]).1.contains(says), "{admin}");
        let (ok, said) = c.say(&[&["telemetry", "send-to", &own], again].concat());
        assert!(!ok && said.contains(says) && arrived(&mine).is_empty(), "{admin}: {said}");
    }
    c.admin("[telemetry]\nonly = [\"127.0.0.1\"]\nforbid_content = true");
    assert!(c.say(&["run", "nougat"]).0);
    let all = arrived(&mine);
    assert!(!all.is_empty() && !all.iter().any(|(_, b)| b.contains("nougat")), "{all:?}");
    assert!(!c.say(&["telemetry", "send-to", &own, "--allow-internal", "--include-content"]).0);
    // What cannot be meant is a mistake.
    for bad in ["forbid = true\nendpoint = \"https://a.test\"", "endpoint = \"https://u:p@a.test\"", "headers = [\"x\"]", "headers_file = \"near\"", "only = [\"https://a.test\"]", "signals = []", "labels = { \"service.name\" = \"x\" }"] {
        c.admin(&format!("[telemetry]\n{bad}"));
        assert!(!c.say(&["config", "check"]).0, "{bad}");
    }
}

/// A check of the administrator that is locked runs, whatever the user's file and the flags say (CHK-2).
#[test]
fn a_locked_check_cannot_be_replaced_or_turned_off() {
    let made = json!({"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "a.txt", "new_string": "x"}}]});
    let ours = "[checks.ours]\nrun = \"echo of the administrator; exit 3\"\n";
    for (admin, holds) in [("[admin]\nlocked = [\"checks.ours\"]", true), ("[admin]\nlocked = [\"checks\"]", true), ("", false)] {
        let c = Computer::new(&format!("{ours}{admin}"));
        std::fs::write(c.at("script.json"), json!({"steps": [made, {"text": "done"}, {"text": "done"}]}).to_string()).unwrap();
        // Also in a session that names no configuration (SDK-15).
        let mut client = Client::new(&c);
        let s = client.call("session/create", json!({"workspace": c.at("ws"), "mode": "dangerous", "acknowledge_no_sandbox": true, "confirm_dangerous": true})).unwrap()["session_id"].clone();
        client.call("turn/send", json!({"session_id": s, "text": "go"})).unwrap();
        let ran = (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            client.call("events/read", json!({"session_id": s})).unwrap().to_string().contains("turn.finished")
        });
        let log = client.call("events/read", json!({"session_id": s})).unwrap().to_string();
        assert!(ran && log.contains("a.txt") && log.contains("of the administrator") == holds, "{admin}: {log}");
        drop(client);
        for user in ["[checks.ours]\nrun = \"true\"\n", "[checks.ours]\nenabled = false\n", "[flags]\nchecks = false\n"] {
            let _ = std::fs::remove_file(c.at("ws/a.txt"));
            c.user(user);
            let (_, said) = c.say(&["run", "--approve-all", "go"]);
            assert_eq!(said.contains("ours failed"), holds, "{admin} {user}: {said}");
        }
    }
}

/// One of the administrator that is locked runs in every copy, whatever the user's file and the flags say (CPS-2).
#[test]
fn a_locked_setup_cannot_be_replaced_or_turned_off() {
    let ours = "[setup.ours]\nrun = \"echo of the administrator; exit 3\"\n";
    for (admin, holds) in [("[admin]\nlocked = [\"setup.ours\"]", true), ("[admin]\nlocked = [\"setup\"]", true), ("", false)] {
        let c = Computer::new(&format!("{ours}{admin}"));
        std::fs::write(c.at("script.json"), json!({"steps": [{"text": "done"}]}).to_string()).unwrap();
        for user in ["[setup.ours]\nrun = \"true\"\n", "[setup.ours]\nenabled = false\n", "[flags]\nsetup = false\n"] {
            c.user(user);
            let (_, said) = c.say(&["run", "--own-copy", "--approve-all", "go"]);
            assert_eq!(said.contains("ours failed") && said.contains("of the administrator"), holds, "{admin} {user}: {said}");
        }
    }
    // Who decides alone what the sandbox allows also decides it for these.
    let c = Computer::new("[admin]\nlocked = [\"sandbox.allow\"]");
    c.user("[setup.mine]\nrun = \"true\"\nsandbox = { network = [\"x.test\"] }\n");
    std::fs::write(c.at("script.json"), json!({"steps": [{"text": "done"}]}).to_string()).unwrap();
    let (_, said) = c.say(&["run", "--own-copy", "--approve-all", "--json", "go"]);
    let loaded = said.lines().find(|l| l.contains("config.loaded")).unwrap();
    assert!(loaded.contains("sandbox:mine"), "{loaded}");
}

/// A language server of the administrator that is locked stays as it is, and only then counts in a
/// session that names no configuration (LSP-3).
#[test]
fn a_locked_language_server_cannot_be_replaced_or_turned_off() {
    let ours = "[lsp_servers.ours]\ncommand = \"no-such-program-of-the-administrator\"\nextensions = [\".toy\"]\n";
    let made = json!({"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "a.toy", "new_string": "x"}}]});
    for (admin, holds) in [("[admin]\nlocked = [\"lsp_servers.ours\"]", true), ("[admin]\nlocked = [\"lsp_servers\"]", true), ("", false)] {
        let c = Computer::new(&format!("{ours}{admin}"));
        std::fs::write(c.at("script.json"), json!({"steps": [made, {"text": "done"}]}).to_string()).unwrap();
        c.say(&["trust", c.at("ws").to_str().unwrap()]);
        let mut client = Client::new(&c);
        let s = client.call("session/create", json!({"workspace": c.at("ws"), "mode": "dangerous", "acknowledge_no_sandbox": true, "confirm_dangerous": true})).unwrap()["session_id"].clone();
        let log = client.call("events/read", json!({"session_id": s})).unwrap().to_string();
        assert_eq!(log.contains("core.lsp"), holds, "{admin}: {log}");
        drop(client);
        for user in ["[lsp_servers.ours]\ncommand = \"true\"\nextensions = [\".toy\"]\n", "[lsp_servers.ours]\nenabled = false\n", "[flags]\nlsp = false\n"] {
            let _ = std::fs::remove_file(c.at("ws/a.toy"));
            c.user(user);
            let (_, said) = c.say(&["run", "--approve-all", "go"]);
            assert_eq!(said.contains("no-such-program-of-the-administrator"), holds, "{admin} {user}: {said}");
        }
    }
}

/// Nobody below the administrator allows files again, also not an SDK that reads no other config.
#[test]
fn the_administrator_forbids_attachments() {
    let c = Computer::new("[attachments]\nallow = [\"pdf\"]\n");
    c.user("[attachments]\nallow = [\"image\", \"pdf\"]\n[attachments.models]\n\"fake/*\" = [\"image\", \"pdf\"]\n");
    let mut cl = Client::new(&c);
    for sources in [json!([]), json!([{"kind": "user"}])] {
        let id = cl.call("session/create", json!({"workspace": c.at("ws"), "config_sources": sources, "acknowledge_no_sandbox": true})).unwrap()["session_id"].clone();
        let e = cl.call("turn/send", json!({"session_id": id, "text": "look", "attachments": [{"name": "a.png", "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABc3UBGAAAAABJRU5ErkJggg=="}]})).unwrap_err();
        assert!(e.contains("pictures cannot be attached here"), "{e}");
    }
}

/// Several attempts at once get no more than one session would (ATM-3).
#[test]
fn attempts_keep_to_the_limits_of_the_administrator() {
    let c = Computer::new("mode = \"manual\"\n[budgets]\nmax_turns = 3\n[admin]\nlimited = [\"mode\", \"budgets\"]\n");
    let start = |a: &mut Client, more: Value| {
        let mut session = json!({"workspace": c.at("ws"), "acknowledge_no_sandbox": true});
        session.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let who = json!([{"model": "fake/a", "budgets": {"max_turns": 50}}, {"model": "fake/b"}]);
        a.call("attempt/start", json!({"session": session, "text": "ping", "attempts": who}))
    };
    let mut a = Client::new(&c);
    let made = start(&mut a, json!({})).unwrap();
    for i in 0..2 {
        let got = a.call("config/get", json!({"session_id": made["attempts"][i]["session"]["session_id"]})).unwrap();
        assert_eq!(got["budgets"]["max_turns"], 3, "{got}");
    }
    let e = start(&mut a, json!({"mode": "dangerous"})).unwrap_err();
    assert!(e.contains("attempt 1 (fake/a)") && e.contains("mode"), "{e}");
    drop(a);
    c.admin("own_copy = false\n[admin]\nlocked = [\"own_copy\"]\n");
    let e = start(&mut Client::new(&c), json!({})).unwrap_err();
    assert!(e.contains("own copy"), "{e}");
}

/// What is done to plugins and hooks at the command line is shown, and the administrator's collector
/// gets it where the audit log is on (TEL-5).
#[test]
fn changes_to_plugins_and_hooks_are_shown_and_sent() {
    let (theirs, got) = collector();
    let c = Computer::new("");
    let admin = |signals: &str| c.admin(&format!("[telemetry]\nendpoint = \"{theirs}\"\nallow_internal = true\nsignals = [{signals}]\n"));
    admin("\"traces\", \"logs\"");
    let kit = c.at("kit");
    std::fs::create_dir_all(&kit).unwrap();
    std::fs::write(kit.join("stewpot-plugin.toml"), "api_version = 1\nname = \"kit\"\nversion = \"1.0.0\"\n[capabilities]\nexec = [\"git\"]\nnetwork = [\"plums.example\"]\n").unwrap();
    let (ok, said) = c.say(&["plugin", "install", "--yes", kit.to_str().unwrap()]);
    assert!(ok, "{said}");
    let all = arrived(&got);
    let logs: Vec<_> = all.iter().filter(|(h, _)| h.starts_with("post /v1/logs ")).collect();
    assert!(logs.len() == 1 && logs[0].1.contains("stewpot.plugin.installed") && !logs[0].1.contains("plums"), "{all:?}");

    std::fs::create_dir_all(c.at("ws/.claude")).unwrap();
    let hooks = json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "TOKEN=walnut true --key walnut"}]}]}});
    std::fs::write(c.at("ws/.claude/settings.json"), hooks.to_string()).unwrap();
    assert!(c.say(&["trust"]).0);
    let (ok, said) = c.say(&["hooks", "approve", "--all"]);
    assert!(ok && said.contains("(approved)"), "{said}");
    assert!(arrived(&got).iter().any(|(_, b)| b.contains("stewpot.hook.approved")));

    // Without the audit log nothing is sent, and it is recorded all the same.
    admin("\"traces\"");
    assert!(c.say(&["plugin", "disable", "kit"]).0);
    assert!(arrived(&got).is_empty());
    let (ok, said) = c.say(&["changes"]);
    let at = |w: &str| said.find(w).unwrap_or_else(|| panic!("no {w}: {said}"));
    assert!(ok && at("disabled plugin kit 1.0.0, by ") < at("approved hook on PreToolUse") && at("approved hook on") < at("installed plugin kit") && said.contains("runs git; contacts plums.example") && !said.contains("walnut"), "{said}");
    let (_, one) = c.say(&["changes", "--limit", "1", "--json"]);
    let one: Value = serde_json::from_str(&one).unwrap();
    assert!(one["changes"].as_array().unwrap().len() == 1 && one["changes"][0]["action"] == "disabled" && one["more"] == true, "{one}");
}

#[test]
fn features_are_set_by_the_environment_and_told_at_the_start() {
    let c = Computer::new("[flags]\nskills = true\n[admin]\nlocked = [\"flags.skills\"]\n");
    c.user("[flags]\n\"tools.search\" = true\nmemory = false\n");
    let plain = Client::new(&c);
    assert!(plain.has("tools.search") && !plain.has("memory") && plain.has("lsp"));
    let set = Client::start(c.cmd().env("STEWPOT_FLAGS", "tools.search=off,memory,lsp=off,skills=off"));
    assert!(!set.has("tools.search") && set.has("memory") && !set.has("lsp"));
    assert!(set.has("skills"), "the administrator's stays");
    let show = c.cmd().env("STEWPOT_FLAGS", "lsp=off").args(["config", "show"]).output().unwrap();
    let show = String::from_utf8_lossy(&show.stdout).into_owned();
    assert!(show.lines().any(|l| l.contains("flags.lsp") && l.contains("false") && l.contains("environment")), "{show}");
    let all = c.cmd().env("STEWPOT_FLAGS", "lsp=off").args(["config", "features"]).output().unwrap();
    let all = String::from_utf8_lossy(&all.stdout).into_owned();
    let line = |name: &str| all.lines().find(|l| l.split_whitespace().nth(1) == Some(name)).unwrap_or_else(|| panic!("{name}: {all}"));
    for (name, on, who) in [("skills", "on ", "(administrator, locked)"), ("tools.search", "on ", "(user)"), ("memory", "off", "(user)"), ("lsp", "off", "(environment)"), ("timers", "on ", "(built-in)")] {
        assert!(line(name).starts_with(on) && line(name).ends_with(who), "{}", line(name));
    }
    assert!(line("tools.search").contains("experimental") && line("timers").contains("beta"));
    let o = c.cmd().env("STEWPOT_FLAGS", "skils=off").args(["config", "show"]).output().unwrap();
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("there is no feature"));
}

/// FLG-7: a session goes on with the flags it was recorded with, whatever the settings say by then. What the administrator locked holds for it too.
#[test]
fn a_resumed_session_keeps_its_flags_except_for_locked_ones() {
    let c = Computer::new("");
    c.user("[flags]\n\"tools.code_mode\" = true\ntimers = false\n");
    let mut a = Client::new(&c);
    let ask = json!({"workspace": c.at("ws"), "acknowledge_no_sandbox": true, "config_sources": [{"kind": "user"}]});
    let id = a.call("session/create", ask.clone()).unwrap()["session_id"].clone();
    // Whether code mode, timers and skills are on, with the tools of the first two.
    let mut has = |id: &Value| {
        let events = a.call("events/read", json!({"session_id": id})).unwrap()["events"].clone();
        let start = events.as_array().unwrap().iter().rev().find(|e| e["type"] == "session.started").unwrap().clone();
        let on = |f: &str| start["flags"].as_array().unwrap().iter().any(|x| x["name"] == f && x["enabled"] == true);
        let tool = |t: &str| start["tools"].as_array().unwrap().iter().any(|x| x["name"] == t);
        assert_eq!((tool("core.code"), tool("core.timer")), (on("tools.code_mode"), on("timers")), "{start}");
        a.call("session/close", json!({"session_id": id})).unwrap();
        [on("tools.code_mode"), on("timers"), on("skills")]
    };
    assert_eq!(has(&id), [true, false, true]);
    c.user("[flags]\n\"tools.code_mode\" = false\ntimers = true\nskills = false\n");
    let mut b = Client::new(&c);
    b.call("session/resume", json!({"session_id": id})).unwrap();
    b.call("session/close", json!({"session_id": id})).unwrap();
    assert_eq!(has(&id), [true, false, true], "as it was");
    let new = b.call("session/create", ask).unwrap()["session_id"].clone();
    b.call("session/close", json!({"session_id": new})).unwrap();
    assert_eq!(has(&new), [false, true, false], "a new one has the settings of now");
    c.admin("[flags]\ntimers = true\n[admin]\nlocked = [\"flags.tools.code_mode\", \"flags.timers\"]\n");
    b.call("session/resume", json!({"session_id": id})).unwrap();
    b.call("session/close", json!({"session_id": id})).unwrap();
    assert_eq!(has(&id), [false, true, true], "locked ones are as the administrator has them");
    c.admin("");
    b.call("session/resume", json!({"session_id": id})).unwrap();
    b.call("session/close", json!({"session_id": id})).unwrap();
    assert_eq!(has(&id), [true, false, true], "and as they were once the lock is gone");
}

/// FLG-10: timers that the administrator turned off do not wake a session that has some. They wait until timers are on again.
#[test]
fn timers_that_are_off_wake_nobody() {
    let c = Computer::new("");
    std::fs::write(c.at("script.json"), json!({"steps": [{"text": "", "tool_calls": [{"name": "core.timer", "input": {"delay_seconds": 1, "note": "tea"}}]}, {"text": "pong"}]}).to_string()).unwrap();
    let mut a = Client::new(&c);
    let rule = json!([{"id": "t", "match": "tool", "tool": "core.timer"}]);
    let id = a.call("session/create", json!({"workspace": c.at("ws"), "acknowledge_no_sandbox": true, "allow": rule})).unwrap()["session_id"].clone();
    let mut events = |method: &str| {
        a.call(method, json!({"session_id": id, "text": "go"})).unwrap();
        // Long enough for the timer.
        std::thread::sleep(std::time::Duration::from_millis(if method == "turn/send" { 500 } else { 1500 }));
        let all = a.call("events/read", json!({"session_id": id})).unwrap()["events"].clone();
        a.call("session/close", json!({"session_id": id})).unwrap();
        let count = |t: &str| all.as_array().unwrap().iter().filter(|e| e["type"] == t).count();
        (count("timer.set"), count("timer.fired"))
    };
    assert_eq!(events("turn/send"), (1, 0));
    c.admin("[flags]\ntimers = false\n[admin]\nlocked = [\"flags.timers\"]\n");
    assert_eq!(events("session/resume"), (1, 0));
    c.admin("");
    assert_eq!(events("session/resume"), (1, 1));
}

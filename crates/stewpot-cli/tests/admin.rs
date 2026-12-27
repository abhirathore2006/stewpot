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

/// Locked, only the administrator's outside agents count. A project names none, locked or not.
#[test]
fn nobody_adds_an_outside_agent_to_locked_ones() {
    let agent = |name: &str| format!("[outside_agents.{name}]\ncommand = \"/bin/sh\"\n");
    let c = Computer::new("");
    c.user(&agent("mine"));
    std::fs::create_dir_all(c.at("ws/.stewpot")).unwrap();
    std::fs::write(c.at("ws/.stewpot/config.toml"), agent("theirs")).unwrap();
    assert!(c.say(&["trust", c.at("ws").to_str().unwrap()]).0);
    let there = |c: &Computer| {
        let mut a = Client::new(c);
        ["office", "mine", "theirs"].map(|n| {
            let r = a.call("session/create", json!({"workspace": c.at("ws"), "model": format!("outside/{n}"), "config_sources": [{"kind": "user"}, {"kind": "project"}]}));
            if let Err(e) = &r {
                assert!(e.contains("no outside agent"), "{e}");
            }
            r.is_ok()
        })
    };
    assert_eq!(there(&c), [false, true, false]);
    c.admin(&agent("office"));
    assert_eq!(there(&c), [true, true, false]);
    c.admin(&format!("{}[admin]\nlocked = [\"outside_agents\"]\n", agent("office")));
    assert_eq!(there(&c), [true, false, false]);
    let (ok, said) = c.say(&["outside"]);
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
        ("deny", "[[deny]]\nid = \"no\"\nmatch = \"tool\"\ntool = \"x.y\"".into(), json!({"deny": [], "allow": allow}), Is("policy/get", "/deny", json!("no"))),
    ];
    let commands: [(&str, &str, &[&str], &str); 4] = [
        ("storage.scratch", "[admin]\nlocked = [\"storage.scratch\"]", &["--scratch-dir", "/nowhere", "run", "ping"], "locked storage.scratch"),
        ("storage.copies", "[admin]\nlocked = [\"storage.copies\"]", &["run", "ping"], "locked storage.copies"),
        ("telemetry", "[admin]\nlocked = [\"telemetry\"]", &["telemetry", "send-to", "https://collector.example"], "locked telemetry"),
        ("notices.web", "[admin]\nlocked = [\"notices\"]", &["notices", "app", "on"], "locked notices"),
    ];
    // Only files set these, or a client can only add to them, as to `review_all`: see `of_locked_lists_only_the_administrators_part_stays` for what plugins add.
    let files = [
        "compaction_model", "review_all", "fallback_models", "hooks", "agents", "outside_agents", "tools", "limits", "skills.disabled", "plugins.disabled", "sandbox.network", "sandbox.write", "storage.sessions",
        "storage.memory", "storage.scratch_retention_days", "storage.scratch_max", "storage.scratch_max_files", "storage.scratch_total_max", "storage.state", "storage.large",
        "storage.postgres", "storage.s3", "notices.kinds",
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

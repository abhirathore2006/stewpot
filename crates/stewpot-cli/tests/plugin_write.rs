//! Writing a plugin (PLG-20): what `new` makes works in every kind, `check` says what is wrong, and `dev` loads a
//! draft as long as it runs. What `new` writes is the example of each kind, so an example that is wrong fails here.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const KINDS: [&str; 20] = [
    "command", "skill", "subagent", "theme", "tool", "hook", "guardrail", "check", "language-server", "mcp-server", "models", "external-agent", "program", "served-models", "panel",
    "page", "channel", "speech", "memory", "telemetry",
];

struct Place(tempfile::TempDir);

impl Place {
    fn new() -> Place {
        let p = Place(tempfile::tempdir().unwrap());
        for d in ["ws", "data", "home"] {
            std::fs::create_dir(p.at(d)).unwrap();
        }
        std::fs::write(p.at("ws/README.md"), "three small words\n").unwrap();
        p.steps(json!([]));
        p
    }

    fn at(&self, p: &str) -> PathBuf {
        self.0.path().canonicalize().unwrap().join(p)
    }

    /// What the model does, one entry for each time it is asked.
    fn steps(&self, steps: Value) {
        std::fs::write(self.at("script.json"), json!({"steps": steps}).to_string()).unwrap();
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(self.at("data")).arg("--scratch-dir").arg(self.at("scratch")).arg("--fake-model").arg(self.at("script.json"));
        c.env("STEWPOT_TEST_ADMIN_FILE", self.at("admin.toml")).env("HOME", self.at("home")).current_dir(self.at(".")).stdin(Stdio::null()).args(args);
        c
    }

    fn cli(&self, args: &[&str]) -> (bool, String) {
        let o = self.cmd(args).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }

    fn ok(&self, args: &[&str]) -> String {
        let (ok, said) = self.cli(args);
        assert!(ok, "{args:?}: {said}");
        said
    }

    fn edit(&self, file: &str, f: impl FnOnce(String) -> String) {
        let at = self.at(file);
        std::fs::write(&at, f(std::fs::read_to_string(&at).unwrap())).unwrap();
    }
}

struct Client {
    child: Child,
    lines: Receiver<Value>,
    n: u64,
    events: Vec<Value>,
}

impl Client {
    fn new(p: &Place) -> Client {
        let mut child = p.cmd(&["serve", "--stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let (tx, lines) = channel();
        let out = child.stdout.take().unwrap();
        std::thread::spawn(move || BufReader::new(out).lines().map_while(Result::ok).try_for_each(|l| tx.send(serde_json::from_str(&l).unwrap())));
        let mut c = Client { child, lines, n: 0, events: vec![] };
        c.call("initialize", json!({"protocol_version": "0.1", "client": {"name": "t", "version": "1"}}));
        c
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.n += 1;
        writeln!(self.child.stdin.as_mut().unwrap(), "{}", json!({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params})).unwrap();
        loop {
            let v = self.lines.recv_timeout(Duration::from_secs(60)).unwrap();
            if v["id"] == self.n {
                assert!(v["error"].is_null(), "{method} {params}: {}", v["error"]);
                return v["result"].clone();
            }
            self.events.push(v["params"]["event"].clone());
        }
    }

    /// Everything of the user counts, and nobody is asked about tools, also after the words of the plugin.
    fn session(&mut self, p: &Place, model: Option<&str>) -> String {
        let id = self.call("session/create", json!({"workspace": p.at("ws"), "model": model, "config_sources": [{"kind": "user"}], "deny": [], "allow": [{"id": "a", "match": "tool", "tool": "*", "after_untrusted": true}, {"id": "m", "match": "mcp", "server": "*", "after_untrusted": true}]}));
        let id = id["session_id"].as_str().unwrap().to_string();
        self.call("events/subscribe", json!({"session_id": id, "from_seq": 0}));
        id
    }

    /// Do one turn, and give its events. Whoever is asked says no.
    fn turn(&mut self, id: &str, what: Value) -> Vec<Value> {
        let from = self.events.len();
        let mut q = what;
        q["session_id"] = json!(id);
        self.call("turn/send", q);
        let mut seen = from;
        loop {
            while seen < self.events.len() {
                let e = self.events[seen].clone();
                seen += 1;
                if e["type"] == "approval.requested" {
                    self.call("approval/respond", json!({"session_id": id, "request_id": e["request_id"], "decision": "reject"}));
                }
                if e["type"] == "turn.finished" {
                    return self.events[from..].to_vec();
                }
            }
            let v = self.lines.recv_timeout(Duration::from_secs(60)).unwrap();
            self.events.push(v["params"]["event"].clone());
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let end = Instant::now() + Duration::from_secs(20);
        while self.child.try_wait().unwrap().is_none() {
            if Instant::now() > end {
                let _ = self.child.kill();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn runs_here() -> bool {
    let fine = stewpot_sandbox::detect().is_enforcing() && Command::new("python3").arg("--version").output().is_ok();
    if !fine {
        eprintln!("no sandbox or no Python here: skipped");
    }
    fine
}

fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Each by itself has all it needs, and nothing to complain about.
#[test]
fn what_new_writes_is_fine_in_every_kind() {
    let p = Place::new();
    for k in KINDS {
        let said = p.ok(&["plugin", "new", &format!("my-{k}"), "--with", k]);
        assert!(said.contains(&format!("stewpot plugin dev my-{k}")), "{said}");
        let v: Value = serde_json::from_str(&p.ok(&["plugin", "check", &format!("my-{k}"), "--json"])).unwrap();
        assert_eq!((&v["hints"], &v["plugin"]["unused"]), (&json!([]), &Value::Null), "{k}: {v}");
        assert!(!v["plugin"]["does"].as_array().unwrap().is_empty(), "{k}");
    }
    // The help names the same kinds, so that a new one is tried here too.
    let help = p.ok(&["plugin", "new", "--help"]);
    assert_eq!(help.lines().filter(|l| l.trim_start().starts_with("- ")).count(), KINDS.len(), "{help}");
    // Never over something, and never elsewhere than it says.
    std::fs::write(p.at("my-tool/mine"), "x").unwrap();
    assert!(!p.cli(&["plugin", "new", "my-tool"]).0 && p.at("my-tool/mine").exists());
    for bad in ["../x", "a/b", "A", "", "x y"] {
        assert!(p.cli(&["plugin", "new", bad]).1.contains("a plugin's name has"), "{bad}");
    }
    // In a Git folder too, where the check asks Git.
    if std::process::Command::new("git").args(["init", "-q"]).current_dir(p.at("")).status().is_ok_and(|s| s.success()) {
        assert!(p.ok(&["plugin", "new", "in-git"]).contains("stewpot plugin dev in-git"));
    }
    p.ok(&["plugin", "new", "deep", "--in", "some/place"]);
    assert!(p.at("some/place/deep/commands/hello.md").exists() && p.ok(&["plugin", "list"]).contains("no plugins installed"));
}

#[test]
fn check_says_what_is_wrong_and_installs_nothing() {
    let p = Place::new();
    p.ok(&["plugin", "new", "kit", "--with", "tool"]);
    p.edit("kit/stewpot-plugin.toml", |t| t.replace("0.1.0", "first").replace("Say here what it is good for", ""));
    let said = p.ok(&["plugin", "check", "kit"]);
    assert!(said.contains("it has no description") && said.contains("the version \"first\" is not one like 1.2.0"), "{said}");
    std::fs::write(p.at("kit/stewpot-plugin.sig"), "nonsense").unwrap();
    assert!(p.ok(&["plugin", "check", "kit"]).contains("stewpot-plugin.sig"));
    std::fs::set_permissions(p.at("kit/bin/count"), std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
    let (ok, said) = p.cli(&["plugin", "check", "kit"]);
    assert!(!ok && said.contains("bin/count cannot be started; run chmod +x on it"), "{said}");
    std::fs::remove_file(p.at("kit/bin/count")).unwrap();
    let (ok, said) = p.cli(&["plugin", "check", "kit"]);
    assert!(!ok && said.contains("bin/count is not there"), "{said}");
    p.edit("kit/stewpot-plugin.toml", |t| t + "wrong = 1\n");
    let (ok, said) = p.cli(&["plugin", "check", "kit"]);
    assert!(!ok && said.contains("wrong"), "{said}");
    assert!(p.ok(&["plugin", "list"]).contains("no plugins installed"));
}

/// Not only that they load: each does here what it says it does.
#[test]
fn every_part_that_new_writes_does_its_work() {
    if !runs_here() {
        return;
    }
    let p = Place::new();
    p.ok(&["plugin", "new", "kit", "--with", &KINDS.join(",")]);
    p.ok(&["plugin", "install", "kit", "--yes"]);
    std::fs::write(p.at("data/config.toml"), "[external_agents.\"plugin.kit.helper\"]\nenabled = true\n[dictation]\nplugin = \"kit.scribe\"\n").unwrap();
    assert!(p.ok(&["theme"]).contains("kit.dusk"));
    p.ok(&["trust", &p.at("ws").display().to_string()]);
    let call = |tool: &str, input: Value| json!({"tool_calls": [{"name": tool, "input": input}], "stop_reason": "tool_use"});
    let said = || json!({"text": "done"});
    p.steps(json!([
        call("core.edit", json!({"path": "list.txt", "new_string": "TODO: tests\n"})), said(),
        said(), said(),
        call("plugin.kit.count", json!({"path": "README.md"})), said(),
        call("mcp.plugin_kit_tracker.open", json!({})), said(),
        call("core.shell", json!({"command": "git push --force"})), said(),
        call("core.agent", json!({"agent": "plugin.kit.helper", "task": "What is a heron?"})), said(),
        call("core.edit", json!({"path": "notes.md", "new_string": "FIXME\n"})), said(), said(), said(), said(), said(), said(),
    ]));
    let mut c = Client::new(&p);
    let id = c.session(&p, None);
    let all = c.call("events/read", json!({"session_id": id}));
    let loaded = all["events"].as_array().unwrap().iter().find(|e| e["type"] == "config.loaded").unwrap().to_string();
    for part in ["plugin.kit.reviewer", "release-notes", "kit.codenames"] {
        assert!(loaded.contains(part), "{part}: {loaded}");
    }
    let has = |e: &[Value], words: &str| assert!(e.iter().any(|e| e.to_string().contains(words)), "{words}: {e:#?}");

    // First, as no language server runs after the words of a plugin.
    has(&c.turn(&id, json!({"text": "write the list"})), "still to do");
    // What the model reads is in the log, and not among the events of the turn.
    c.turn(&id, json!({"command": "kit.hello", "text": "children"}));
    c.turn(&id, json!({"command": "kit.status", "text": "1.4"}));
    let all = c.call("events/read", json!({"session_id": id}))["events"].as_array().unwrap().clone();
    has(&all, "Write for children");
    has(&all, "Look at the release 1.4 and say what is missing");
    has(&c.turn(&id, json!({"text": "count"})), "1 lines, 3 words");
    has(&c.turn(&id, json!({"text": "tickets"})), "No open tickets");
    has(&c.turn(&id, json!({"text": "push"})), "say first why this push has to overwrite");
    has(&c.turn(&id, json!({"text": "ask the helper"})), "You asked: ");
    has(&c.turn(&id, json!({"text": "write the notes"})), "notes.md:1: still to do");
    let e = c.turn(&id, json!({"text": "tell me of project heron"}));
    has(&e, "approval.requested");
    has(&e, "kit.codenames");

    let panel = |name: &str| json!({"session_id": id, "plugin": "kit", "name": name});
    assert_eq!(c.call("panel/show", panel("releases"))["blocks"][0]["text"], "0 planned");
    let mut q = panel("releases");
    (q["act"], q["values"]) = (json!("plan"), json!({"version": "1.4"}));
    let v = c.call("panel/act", q);
    assert_eq!((&v["blocks"][0]["text"], &v["blocks"][1]["rows"][0][0]["text"]), (&json!("1 planned"), &json!("1.4")));
    assert_eq!(c.call("panel/show", panel("days"))["data"]["days"], json!([3, 5, 8]));
    let page = c.call("panel/page", panel("days"));
    assert!(page["html"].as_str().unwrap().contains("ui/initialize") && !page["html"].as_str().unwrap().contains("{{"));

    let own = c.session(&p, Some("plugin.kit/echo"));
    has(&c.turn(&own, json!({"text": "good morning"})), "You said: ");
    drop(c);

    let log = || p.ok(&["plugin", "logs", "kit"]);
    p.ok(&["notifications", "channel", "kit.pager", "on"]);
    p.ok(&["notifications", "test"]);
    assert!(log().contains("notification: "), "{}", log());
    let samples: Vec<u8> = (0..16_000).map(|i| ((f64::from(i) * 0.2).sin() * 9000.0) as i16).flat_map(i16::to_le_bytes).collect();
    std::fs::write(p.at("tone.wav"), stewpot_core::dictation::sound::wav(16_000, &samples)).unwrap();
    assert!(p.ok(&["dictation", "test", &p.at("tone.wav").display().to_string()]).contains("a recording of 320"));
    p.ok(&["telemetry", "plugin", "kit.tap"]);
    p.steps(json!([call("core.memory_write", json!({"op": "add", "text": "Tests run with nextest"})), said(), call("core.memory_read", json!({"scope": "project"})), said()]));
    p.ok(&["memory", "store", "kit.notes"]);
    let mut c = Client::new(&p);
    let id = c.session(&p, None);
    has(&c.turn(&id, json!({"text": "remember"})), "Saved project/");
    let e = c.turn(&id, json!({"text": "recall"}));
    has(&e.iter().filter(|e| e["type"] == "tool.finished").cloned().collect::<Vec<_>>(), "Tests run with nextest");
    drop(c);
    assert!(log().contains("traces "), "{}", log());
    // Nothing in it went wrong on the way.
    assert!(!log().contains("Stewpot says no") && !log().contains("Traceback"), "{}", log());
}

struct Dev {
    child: Child,
    said: PathBuf,
}

impl Dev {
    fn new(p: &Place, args: &[&str]) -> Dev {
        let said = p.at("dev.log");
        let out = std::fs::File::create(&said).unwrap();
        Dev { child: p.cmd(&[&["plugin", "dev"], args].concat()).stdout(out.try_clone().unwrap()).stderr(out).spawn().unwrap(), said }
    }

    fn said(&self) -> String {
        std::fs::read_to_string(&self.said).unwrap()
    }

    fn stops(&mut self) {
        // SAFETY: only a signal, to a process of this test that was not waited for yet.
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        assert!(self.child.wait().unwrap().success() && self.said().contains("the draft is gone"), "{}", self.said());
    }

    /// One that must not begin. It would go on for good, so it is not waited for that long.
    fn refused(p: &Place, why: &str) {
        let mut dev = Dev { child: p.cmd(&["plugin", "dev", "kit", "--yes"]).stdout(Stdio::null()).stderr(std::fs::File::create(p.at("no.log")).unwrap()).spawn().unwrap(), said: p.at("no.log") };
        until(why, || dev.child.try_wait().unwrap().is_some());
        assert!(dev.said().contains(why), "{}", dev.said());
    }

    fn says(&self, what: &str, times: usize) {
        until(what, || self.said().matches(what).count() >= times);
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_draft_follows_its_folder_and_goes_with_the_command() {
    let p = Place::new();
    p.ok(&["plugin", "new", "kit"]);
    let list = || p.ok(&["plugin", "list"]);
    // Nobody is there to ask.
    let (ok, said) = p.cli(&["plugin", "dev", "kit"]);
    assert!(!ok && said.contains("command /kit.hello") && said.contains("add --yes") && list().contains("no plugins installed"), "{said}");

    let mut dev = Dev::new(&p, &["kit", "--yes"]);
    dev.says("Ctrl-C ends it", 1);
    assert!(list().contains("draft"), "{}", list());
    let v: Value = serde_json::from_str(&p.ok(&["plugin", "list", "--json"])).unwrap();
    assert_eq!(v[0]["draft"], true);
    p.steps(json!([{"text": "done"}]));
    let seen = p.ok(&["run", "--json", "hello"]);
    assert!(seen.contains("a draft of version 0.1.0"), "{seen}");
    // A change is loaded by itself. A mistake is told, and the version before goes on.
    p.edit("kit/stewpot-plugin.toml", |t| t.replace("0.1.0", "0.2.0"));
    dev.says("loaded kit 0.2.0 as a draft", 1);
    p.edit("kit/stewpot-plugin.toml", |t| t + "wrong = 1\n");
    dev.says("not loaded; the version before goes on", 1);
    assert!(list().contains("0.2.0"));
    p.edit("kit/stewpot-plugin.toml", |t| t.replace("wrong = 1\n", ""));
    dev.says("loaded kit 0.2.0 as a draft", 2);
    // Nobody takes its place, and there is one of it.
    assert!(p.cli(&["plugin", "install", "kit", "--yes"]).1.contains("end that first"));
    Dev::refused(&p, "another command tries a draft of kit");

    dev.stops();
    let left = || std::fs::read_dir(p.at("data/plugins")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect::<Vec<_>>();
    assert!(list().contains("no plugins installed"));
    assert_eq!(left(), ["registry.json"]);

    // Killed, it can take nothing with it. The draft counts no more all the same, and the next one cleans up.
    let mut dev = Dev::new(&p, &["kit", "--yes"]);
    dev.says("Ctrl-C ends it", 1);
    dev.child.kill().unwrap();
    dev.child.wait().unwrap();
    assert!(list().contains("no plugins installed"), "{}", list());
    p.ok(&["plugin", "install", "kit", "--yes"]);
    assert!(list().contains("enabled"));
    assert_eq!(left().len(), 2, "{:?}", left());
    // One that is installed is not touched.
    Dev::refused(&p, "First run: stewpot plugin uninstall kit");
}

/// More than somebody agreed to is asked about again, also when the folder changed by itself.
#[test]
fn a_draft_that_wants_more_is_asked_about() {
    use std::os::fd::{FromRawFd, OwnedFd};
    let p = Place::new();
    p.ok(&["plugin", "new", "kit"]);
    let (mut ours, mut theirs) = (0, 0);
    // SAFETY: two valid places for the numbers, and nothing for the rest.
    assert_eq!(unsafe { libc::openpty(&raw mut ours, &raw mut theirs, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, 0);
    // SAFETY: both were opened just now, and nobody else has them.
    let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) };
    let mut keys = std::fs::File::from(ours);
    let said = p.at("dev.log");
    let out = std::fs::File::create(&said).unwrap();
    let dev = Dev { child: p.cmd(&["plugin", "dev", "kit"]).stdin(theirs).stdout(out.try_clone().unwrap()).stderr(out).spawn().unwrap(), said };
    dev.says("Load it? [y/N]", 1);
    keys.write_all(b"y\n").unwrap();
    dev.says("Ctrl-C ends it", 1);
    let more = "[[hooks]]\nname = \"all\"\nevent = \"PreToolUse\"\ncommand = \"${PLUGIN_ROOT}/bin/x\"\n";
    std::fs::create_dir(p.at("kit/bin")).unwrap();
    std::fs::write(p.at("kit/bin/x"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(p.at("kit/bin/x"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    dev.says("as a draft, for new sessions", 2);
    p.edit("kit/stewpot-plugin.toml", |t| t + more);
    dev.says("Load it? [y/N]", 2);
    assert!(dev.said().contains("It wants more than before:") && dev.said().contains("hook all on PreToolUse") && dev.said().contains("in stewpot-plugin.toml: hooks"), "{}", dev.said());
    assert!(!p.ok(&["plugin", "list", "--json"]).contains("PreToolUse"));
    keys.write_all(b"n\n").unwrap();
    dev.says("not loaded; the version before goes on", 1);
    p.edit("kit/stewpot-plugin.toml", |t| t.replace("0.1.0", "0.1.1"));
    dev.says("Load it? [y/N]", 3);
    keys.write_all(b"y\n").unwrap();
    dev.says("loaded kit 0.1.1 as a draft", 1);
    assert!(p.ok(&["plugin", "list", "--json"]).contains("PreToolUse"));
    // Another name makes it another plugin, and nothing was agreed to for that.
    p.edit("kit/stewpot-plugin.toml", |t| t.replace("name = \"kit\"", "name = \"kit2\""));
    dev.says("Load it? [y/N]", 4);
    assert!(!p.ok(&["plugin", "list", "--json"]).contains("kit2"));
    keys.write_all(b"n\n").unwrap();
    dev.says("not loaded; the version before goes on", 2);
    // What changes while the question waits was not shown, and the one that is loaded stays.
    p.edit("kit/stewpot-plugin.toml", |t| t.replace("0.1.1", "0.1.2"));
    dev.says("Load it? [y/N]", 5);
    p.edit("kit/stewpot-plugin.toml", |t| t.replace("0.1.2", "0.1.3"));
    keys.write_all(b"y\n").unwrap();
    dev.says("not loaded: it changed since it was shown", 1);
    assert!(p.ok(&["plugin", "list", "--json"]).contains("0.1.1"));
    dev.says("Load it? [y/N]", 6);
    keys.write_all(b"n\n").unwrap();
    dev.says("not loaded; the version before goes on", 3);
    // One that somebody removed does not come back by itself.
    p.ok(&["plugin", "uninstall", "kit"]);
    p.edit("kit/stewpot-plugin.toml", |t| t.replace("name = \"kit2\"", "name = \"kit\""));
    dev.says("Load it? [y/N]", 7);
    assert!(!p.ok(&["plugin", "list", "--json"]).contains("PreToolUse"));
}

/// People copy it, so it must know the usual ways.
#[test]
fn the_hook_of_the_template_knows_a_push_that_overwrites() {
    if !runs_here() {
        return;
    }
    let refused = |command: &str| {
        let hook = concat!(env!("CARGO_MANIFEST_DIR"), "/templates/bin/no-force");
        let mut child = Command::new("python3").arg(hook).stdin(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(json!({"tool_input": {"command": command}}).to_string().as_bytes()).unwrap();
        child.wait().unwrap().code() == Some(2)
    };
    for bad in ["git push --force", "git push -f", "git push -uf origin x", "git push origin +main", "git push --mirror", "git -C repo push --force-with-lease", "cd x && git push -f;ls", "ls\ngit push -f", "git push 'x", "# publish\ngit push --force", "git push origin fix#12 -f"] {
        assert!(refused(bad), "{bad}");
    }
    for good in ["git push", "git push -u origin main", "git push; rm -f x", "git push\ntail -f log", "git commit -m 'push it'", "ls -f"] {
        assert!(!refused(good), "{good}");
    }
}

/// The administrator meant the one that everybody has, and no draft.
#[test]
fn a_draft_is_no_required_plugin() {
    let p = Place::new();
    p.ok(&["plugin", "new", "kit"]);
    std::fs::write(p.at("admin.toml"), "[approved]\nrequired_plugins = [\"kit\"]\n").unwrap();
    let mut dev = Dev::new(&p, &["kit", "--yes"]);
    dev.says("Ctrl-C ends it", 1);
    let (ok, said) = p.cli(&["run", "hello"]);
    assert!(!ok && said.contains("requires the plugin kit") && said.contains("not installed"), "{said}");
    // So it can go, which a required one cannot.
    assert!(!p.ok(&["plugin", "list", "--json"]).contains("\"required\": true"));
    dev.stops();
    assert!(p.ok(&["plugin", "list"]).contains("no plugins installed"));
}

/// The program is started at once, so that a mistake in it shows, and again when its files changed.
#[test]
fn the_program_of_a_draft_starts_and_its_log_is_shown() {
    if !runs_here() {
        return;
    }
    let p = Place::new();
    p.ok(&["plugin", "new", "kit", "--with", "program"]);
    let dev = Dev::new(&p, &["kit", "--yes"]);
    dev.says("| ready", 1);
    p.edit("kit/bin/program", |t| t.replace("log(\"ready\")", "log(\"soup is ready\")"));
    dev.says("| soup is ready", 1);
    p.edit("kit/bin/program", |t| t.replace("log(\"soup is ready\")", "log(1 / 0)"));
    dev.says("ZeroDivisionError", 1);
    assert_eq!(dev.said().matches("| ready").count(), 1, "{}", dev.said());
}

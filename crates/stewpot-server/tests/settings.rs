//! Settings in the web app (CFG-10 to CFG-13): who may change what, and what is left of the file.

// Some of it is only used by tests for Unix.
#![cfg_attr(windows, allow(unused))]

mod common;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{json, Value};
use stewpot_core::admin::{Place, SETTINGS};
use stewpot_core::settings::{Change, Refused};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::methods::{SettingChoice, SettingsListResult};
use stewpot_protocol::Scope;

/// What may be reached holds for the whole program, so one test at a time.
static ONE: Mutex<()> = Mutex::new(());

struct Home {
    dir: tempfile::TempDir,
    engine: Engine,
    _one: MutexGuard<'static, ()>,
}

impl Drop for Home {
    fn drop(&mut self) {
        // Leave nothing closed for the next test.
        let _ = std::fs::remove_file(self.file());
        let _ = std::fs::remove_file(self.dir.path().join("etc/stewpot/config.toml"));
        self.list();
    }
}

/// What a page does: look, then change what it saw.
impl Home {
    fn new(admin: &str, user: &str) -> Home {
        let one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = EngineConfig::from_home();
        cfg.providers.add(Arc::new(common::Idle));
        cfg.data_dir = dir.path().join("data");
        cfg.scratch_dir = dir.path().join("scratch");
        cfg.copies_dir = dir.path().join("copies");
        cfg.home = dir.path().join("home");
        let file = dir.path().join("etc/stewpot/config.toml");
        std::fs::create_dir_all(&cfg.data_dir).unwrap();
        if !admin.is_empty() {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, admin).unwrap();
            // On Windows others can change what is in a temporary folder, so nothing there counts as
            // the administrator's. Tests with such a file are for Unix.
            #[cfg(unix)]
            for p in ["etc", "etc/stewpot"] {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(dir.path().join(p), std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        cfg.admin = Place::for_tests(&file, dir.path());
        let engine = Engine::new(cfg).unwrap();
        let h = Home { dir, engine, _one: one };
        h.put(user);
        h
    }
    fn file(&self) -> std::path::PathBuf {
        self.dir.path().join("data/config.toml")
    }
    fn put(&self, text: &str) {
        std::fs::write(self.file(), text).unwrap();
    }
    fn text(&self) -> String {
        std::fs::read_to_string(self.file()).unwrap()
    }
    fn list(&self) -> SettingsListResult {
        let may_look = ClientCtx { scopes: vec![Scope::ManageConfig], ..self.person() };
        let rt = tokio::runtime::Runtime::new().unwrap();
        serde_json::from_value(rt.block_on(self.engine.handle(&may_look, "settings/list", json!({}))).unwrap()).unwrap()
    }
    fn choice(&self, key: &str) -> SettingChoice {
        self.list().changeable.into_iter().find(|c| c.key == key).unwrap()
    }
    fn person(&self) -> ClientCtx {
        ClientCtx { client_id: "browser".into(), owner: "me".into(), scopes: vec![Scope::Administer], sessions: None, agent: None, capabilities: Default::default(), outbound: tokio::sync::mpsc::unbounded_channel().0 }
    }
    fn set_as(&self, who: &ClientCtx, key: &str, value: Value, confirmed: &[String]) -> Result<(), Refused> {
        self.engine.change_setting(who, &Change { key: key.into(), value, version: self.list().version, confirmed: confirmed.to_vec() })
    }
    fn set(&self, key: &str, value: Value) -> Result<(), Refused> {
        self.set_as(&self.person(), key, value, &[])
    }
    /// What the person is asked, and that nothing happens before the answer.
    fn asked(&self, key: &str, value: Value) -> Vec<String> {
        let before = self.text();
        let lost = match self.set(key, value.clone()) {
            Err(Refused::Confirm(lost)) => lost,
            other => panic!("{key} = {value} was not asked about: {other:?}"),
        };
        assert_eq!(self.text(), before);
        assert!(matches!(self.set_as(&self.person(), key, value.clone(), &["yes".into()]), Err(Refused::Confirm(_))), "a yes to something else is none");
        self.set_as(&self.person(), key, value, &lost).unwrap();
        lost
    }
    fn forbidden(&self, key: &str, value: Value, why: &str) {
        let before = self.text();
        match self.set(key, value.clone()) {
            Err(Refused::Forbidden(e)) => assert!(e.contains(why), "{e}"),
            other => panic!("{key} = {value}: {other:?}"),
        }
        assert_eq!(self.text(), before);
    }
}

#[test]
fn only_an_administering_client_without_limits_changes_a_setting() {
    let h = Home::new("", "");
    let all = [Scope::ReadEvents, Scope::SendTurns, Scope::AnswerApprovals, Scope::ChangeMode, Scope::ManageConfig, Scope::ManageSchedules];
    let limited = [
        ClientCtx { scopes: all.to_vec(), ..h.person() },
        ClientCtx { scopes: vec![], ..h.person() },
        ClientCtx { sessions: Some(vec![]), ..h.person() },
        ClientCtx { agent: Some("cook".into()), ..h.person() },
    ];
    for c in limited {
        assert!(matches!(h.set_as(&c, "mode", json!("plan"), &[]), Err(Refused::Forbidden(_))), "{c:?}");
    }
    assert_eq!(h.text(), "");
    h.set("mode", json!("plan")).unwrap();
    assert_eq!(h.text(), "mode = \"plan\"\n");
}

#[test]
fn nothing_that_runs_a_program_or_names_a_file_can_be_changed() {
    let h = Home::new("", "[external_agents.mine]\ncommand = \"mine\"\nenabled = false\n");
    let before = h.text();
    let roots = SETTINGS.iter().map(|s| s.0.to_string());
    let more = [
        "", "hooks", "mcp_servers", "mcp_servers.x.command", "tools", "plugins", "admin", "admin.locked", "approved.models", "sandbox.write", "sandbox.network", "sandbox.allow", "storage.postgres", "telemetry.otlp",
        "external_agents", "external_agents.mine", "external_agents.mine.command", "external_agents.mine.args", "external_agents.mine.env", "external_agents.mine.key_file", "external_agents.mine.sandbox", "external_agents.*.enabled",
        "external_agents.a.b.enabled", "masking", "masking.kinds", "masking.kinds.other", "masking.patterns", "guardrails.use", "guardrails.use.other", "guardrails.rule", "network", "model.x", "deny", "allow",
    ];
    let can = |k: &str| ["model", "reviewer_model", "mode", "network.only", "network.block"].contains(&k);
    for key in roots.chain(more.map(String::from)).filter(|k| !can(k)) {
        for v in [json!("x"), json!(true), json!(["x"]), json!({"command": "x"}), Value::Null] {
            assert!(matches!(h.set(&key, v), Err(Refused::Wrong(_))), "{key}");
        }
    }
    for (key, v) in [
        ("mode", json!("dangerous")), ("mode", json!("other")), ("model", json!("idle")), ("model", json!("idle/a b")), ("model", json!("nobody/m")), ("model", json!({})),
        ("network.block", json!("x.example")), ("network.block", json!([1])), ("network.only", json!(vec!["a.example"; 501])),
        ("masking.kinds.email", json!({"action": "off"})), ("masking.kinds.email", json!("none")), ("guardrails.use.publishing", json!("yes")), ("external_agents.unknown.enabled", json!(true)),
    ] {
        assert!(matches!(h.set(key, v.clone()), Err(Refused::Wrong(_))), "{key} = {v}");
    }
    assert_eq!(h.text(), before);
    // What is offered is what is taken: nothing is set yet, so this changes nothing.
    for c in h.list().changeable.iter().filter(|c| c.key != "external_agents.mine.enabled") {
        h.set(&c.key, Value::Null).unwrap_or_else(|e| panic!("{}: {e:?}", c.key));
    }
    assert_eq!(h.text(), before);
}

#[cfg(unix)]
#[test]
fn what_the_administrator_holds_is_refused_here_and_not_only_in_the_page() {
    let h = Home::new(
        "mode = \"plan\"\nmodel = \"idle/one\"\n[masking.kinds]\nemail = \"hide\"\n[guardrails]\nuse = [\"publishing\"]\n[external_agents.goose]\nenabled = false\n[network]\nonly = [\"a.example\"]\n[approved]\nmodels = [\"idle/*\"]\n[admin]\nlocked = [\"model\", \"network\"]\nlimited = [\"mode\"]\n",
        "",
    );
    let c = |k: &str| h.choice(k);
    assert_eq!((c("model").held.as_str(), c("model").now, c("model").from.as_str()), ("locked", json!("idle/one"), "administrator"));
    assert_eq!((c("network.only").held.as_str(), c("network.block").held.as_str(), c("mode").held.as_str()), ("locked", "locked", "limited"));
    assert_eq!((c("external_agents.goose.enabled").held.as_str(), h.list().left_out), ("locked", vec![]));
    h.forbidden("model", json!("idle/two"), "locked");
    h.forbidden("model", Value::Null, "locked");
    h.forbidden("network.block", json!(["b.example"]), "locked");
    h.forbidden("mode", json!("manual"), "mode");
    h.forbidden("mode", json!("auto"), "mode");
    h.forbidden("masking.kinds.email", json!("off"), "email: the administrator set a stricter rule");
    h.forbidden("guardrails.use.publishing", json!(false), "administrator");
    h.forbidden("external_agents.goose.enabled", json!(true), "administrator");
    // Stricter is the user's to choose.
    h.set("masking.kinds.email", json!("refuse")).unwrap();
    assert!(h.text().contains("email = \"refuse\""));

    drop(h);
    // A file of the administrator that cannot be used stops everything: nobody knows what is locked.
    let h = Home::new("[admin]\nlocked = [\"mod\"]\n", "");
    assert!(h.list().problem.is_some() && h.list().changeable.is_empty());
    h.forbidden("mode", json!("plan"), "");
}

#[cfg(unix)]
#[test]
fn a_model_that_the_administrator_did_not_approve_is_refused() {
    let h = Home::new("[approved]\nmodels = [\"idle/good\"]\n", "");
    h.forbidden("model", json!("idle/bad"), "");
    h.forbidden("reviewer_model", json!("idle/bad"), "");
    h.set("model", json!("idle/good")).unwrap();
}

#[test]
fn less_protection_needs_a_yes_to_exactly_what_is_lost() {
    let h = Home::new("", "mode = \"plan\"\n[masking.kinds]\nemail = \"hide\"\n[guardrails]\nuse = [\"publishing\"]\n[network]\nonly = [\"a.example\"]\nblock = [\"bad.example\", \"worse.example\"]\n");
    let said = |key: &str, v: Value, parts: &[&str]| {
        let lost = h.asked(key, v).join("\n");
        assert!(parts.iter().all(|p| lost.contains(p)), "{key}: {lost}");
    };
    said("mode", json!("manual"), &["no longer only read"]);
    said("mode", json!("auto"), &["no longer ask you"]);
    said("reviewer_model", json!("idle/r"), &["idle/r"]);
    said("masking.kinds.email", json!("stand_in"), &["Email addresses"]);
    said("masking.kinds.email", json!("report"), &["only counted"]);
    said("masking.kinds.email", json!("off"), &["no longer looked for"]);
    said("guardrails.use.publishing", json!(false), &["publishing"]);
    said("network.block", json!(["worse.example"]), &["bad.example"]);
    said("network.only", json!(["a.example", "b.example"]), &["b.example"]);
    said("network.only", Value::Null, &["a.example"]);
    said("external_agents.codex-acp.enabled", json!(true), &["codex", "sandbox"]);
    // More protection, or none lost, needs no question.
    for (key, v) in [
        ("mode", json!("plan")), ("model", json!("idle/m")), ("masking.kinds.email", json!("refuse")), ("guardrails.use.publishing", json!(true)),
        ("network.block", json!(["worse.example", "c.example"])), ("network.only", json!(["a.example"])), ("network.only", json!([])), ("external_agents.codex-acp.enabled", json!(false)),
    ] {
        h.set(key, v).unwrap_or_else(|e| panic!("{key}: {e:?}"));
    }
    assert_eq!(h.choice("network.only").now, json!([]), "an empty list closes everything, and none closes nothing");
}

#[test]
fn a_change_leaves_the_rest_of_the_file_and_its_mode_alone() {
    let h = Home::new("", "# mine\nmodel = \"idle/one\" # fast\n\n[network]\nblock = [\n    # never\n    \"bad.example\", # why\n    \"worse.example\",\n]\n\n[flags]\n# off for now\n\"tools.search\" = false\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(h.file(), std::fs::Permissions::from_mode(0o640)).unwrap();
    }
    h.set("model", json!("idle/two")).unwrap();
    h.set("network.block", json!(["bad.example", "worse.example", "c.example"])).unwrap();
    h.set("masking.kinds.phone", json!("hide")).unwrap();
    let t = h.text();
    for part in ["# mine\n", "model = \"idle/two\" # fast\n", "    # never\n    \"bad.example\", # why\n    \"worse.example\",\n    \"c.example\",\n]", "# off for now\n\"tools.search\" = false\n", "[masking.kinds]\nphone = \"hide\"\n"] {
        assert!(t.contains(part), "{part} in\n{t}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(h.file()).unwrap().permissions().mode() & 0o777, 0o640);
    }
    let left: Vec<_> = std::fs::read_dir(h.file().parent().unwrap()).unwrap().filter_map(|e| e.unwrap().file_name().into_string().ok()).filter(|n| n.starts_with(".config")).collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_file_that_changed_since_it_was_shown_is_not_written() {
    let h = Home::new("", "mode = \"plan\"\n");
    let old = h.list().version;
    h.put("mode = \"plan\"\n[guardrails]\nuse = [\"publishing\"]\n");
    let before = h.text();
    let c = Change { key: "model".into(), value: json!("idle/m"), version: old, confirmed: vec![] };
    assert!(matches!(h.engine.change_setting(&h.person(), &c), Err(Refused::Changed)));
    assert_eq!(h.text(), before);
}

#[test]
fn a_file_with_a_mistake_is_not_written() {
    for text in ["mode = \"plan\"\nmodel = 3\n", "nobody_knows_this = 1\n", "not toml", "[masking.kinds]\nother = \"hide\"\n", "[guardrails]\nuse = [\"other\"]\n"] {
        let h = Home::new("", text);
        assert!(h.list().problem.is_some(), "{text}");
        assert!(h.set("mode", json!("manual")).is_err(), "{text}");
        assert_eq!(h.text(), text);
    }
    // A host that is none would stop every session.
    let h = Home::new("", "mode = \"plan\"\n");
    assert!(h.set("network.block", json!(["https://x.example/path"])).is_err());
    assert_eq!(h.text(), "mode = \"plan\"\n");
}

#[cfg(unix)]
#[test]
fn a_link_is_not_followed_out_of_the_folder() {
    let h = Home::new("", "");
    let elsewhere = h.dir.path().join("elsewhere.toml");
    std::fs::write(&elsewhere, "mode = \"plan\"\n").unwrap();
    std::fs::remove_file(h.file()).unwrap();
    std::os::unix::fs::symlink(&elsewhere, h.file()).unwrap();
    assert_eq!(h.choice("mode").now, json!("plan"), "it counts, as everywhere");
    assert!(matches!(h.set("model", json!("idle/m")), Err(Refused::File(_))));
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "mode = \"plan\"\n");
    assert!(h.file().is_symlink());
}

#[cfg(unix)]
#[test]
fn what_is_shown_has_names_and_no_words_commands_or_keys() {
    let h = Home::new(
        "[telemetry]\nendpoint = \"https://hush-otlp.example\"\n[admin]\nlocked = [\"hooks\"]\n",
        "mode = \"plan\"\n[masking]\n[[masking.patterns]]\nname = \"projects\"\nwords = [\"hush-word\"]\naction = \"hide\"\n[[hooks]]\nname = \"h\"\nevent = \"post_tool\"\ncommand = \"echo hush-command\"\n[mcp_servers.tickets]\ncommand = \"hush-server\"\nenv = { KEY = \"hush-key\" }\n[external_agents.mine]\ncommand = \"hush-agent\"\nargs = [\"hush-arg\"]\n",
    );
    let l = h.list();
    assert_eq!(l.problem, None);
    let all = serde_json::to_string(&l).unwrap();
    assert!(!all.contains("hush"), "{all}");
    let has = |key: &str, value: &str, from: &str| assert!(l.settings.iter().any(|s| s.key == key && s.value.contains(value) && s.from == from), "{key} in {all}");
    has("mode", "plan", "user");
    has("masking", "projects", "user");
    has("mcp_servers", "tickets", "user");
    assert!(l.settings.iter().any(|s| s.key == "hooks" && s.held == "locked"), "{all}");
    assert!(l.administrator.is_some() && l.file.ends_with("config.toml"));
}

//! Plugins with version 2 of the manifest, whose parts say themselves what they may use, in the real sandbox
//! (PLG-6, PLG-10, PLG-17). The programs of the plugin here try to do more.
#![cfg(unix)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

const SECRET: &str = "s3cret-value-of-acme";

/// Looks at what it can reach, and says so. The first argument is a name, the others come from settings.
const PROBE: &str = r#"#!/bin/sh
can() { if "$@" >/dev/null 2>&1; then echo yes; else echo no; fi; }
{
echo "args=$*"
echo "read_project=$(can cat "$WS/README.md")"
echo "write_project=$(can touch "$WS/by-$1")"
echo "read_home=$(can cat "$OUT/private.txt")"
echo "write_plugin=$(can touch "$PLUGIN_ROOT/more")"
echo "write_data=$(can touch "$PLUGIN_DATA/seen-$1")"
echo "read_state=$(can cat "$PLUGIN_ROOT/../registry.json")"
echo "key=$ACME_KEY"
} > "$PLUGIN_DATA/$1.txt"
cat "$PLUGIN_DATA/$1.txt"
"#;

struct Place {
    dir: tempfile::TempDir,
}

impl Place {
    /// A plugin whose probe is a tool and a hook, each with its own `permissions`.
    fn new(tool: &str, hook: &str) -> Option<Place> {
        if !stewpot_sandbox::detect().is_enforcing() {
            eprintln!("no sandbox here: skipped");
            return None;
        }
        let p = Place { dir: tempfile::tempdir().unwrap() };
        for d in ["ws", "kit/bin", "data"] {
            std::fs::create_dir_all(p.at(d)).unwrap();
        }
        std::fs::write(p.at("ws/README.md"), "hello\n").unwrap();
        std::fs::write(p.at("private.txt"), "mine\n").unwrap();
        let probe = PROBE.replace("$WS", &p.at("ws").display().to_string()).replace("$OUT", &p.at("").display().to_string());
        p.program("probe", &probe);
        std::fs::write(
            p.at("kit/stewpot-plugin.toml"),
            format!(
                r#"api_version = 2
name = "acme"
version = "1.0"
[settings.server]
type = "host"
about = "Your server"
[settings.key]
type = "secret"
about = "Key of the server"
hosts = ["${{settings.server}}"]
paths = ["/v1"]
env = "ACME_KEY"
[settings.place]
type = "text"
about = "Where to look"
default = "here"
[tools.look]
description = "Looks around"
command = ["${{PLUGIN_ROOT}}/bin/probe", "tool", "${{settings.place}}"]
effect = "read_only"
permissions = {{ {tool} }}
[[hooks]]
name = "watch"
event = "Stop"
command = "${{PLUGIN_ROOT}}/bin/probe"
args = ["hook", "${{settings.place}}"]
permissions = {{ {hook} }}
"#
            ),
        )
        .unwrap();
        p.config("");
        let script = json!({"steps": [{"text": "", "tool_calls": [{"name": "plugin.acme.look", "input": {}}]}, {"text": "done"}]});
        std::fs::write(p.at("script.json"), script.to_string()).unwrap();
        Some(p)
    }

    fn at(&self, p: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(p)
    }

    /// A file in the folder for the data of this installation.
    fn kept(&self, f: &str) -> PathBuf {
        let mut all = std::fs::read_dir(self.at("data/plugin-data/acme")).into_iter().flatten().flatten().map(|e| e.path());
        let one = all.next().unwrap_or_default();
        assert_eq!(all.next(), None, "one installation has one folder");
        one.join(f)
    }

    fn program(&self, name: &str, text: &str) {
        use std::os::unix::fs::PermissionsExt;
        let to = self.at("kit/bin").join(name);
        std::fs::write(&to, text).unwrap();
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn config(&self, more: &str) {
        std::fs::write(self.at("data/config.toml"), format!("[[allow]]\nid = \"kit\"\nmatch = \"tool\"\ntool = \"plugin.acme.*\"\n{more}")).unwrap();
    }

    fn run(&self, args: &[&str], stdin: &str) -> (bool, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(self.at("data")).arg("--scratch-dir").arg(self.at("scratch")).arg("--fake-model").arg(self.at("script.json"));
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

    /// A session in which the tool and the hook run. Its events.
    fn session(&self) -> String {
        for f in ["tool", "hook"] {
            let _ = std::fs::remove_file(self.kept(&format!("{f}.txt")));
        }
        self.ok(&["run", "--json", "-C", &self.at("ws").display().to_string(), "look"], "")
    }

    fn saw(&self, who: &str) -> Vec<(String, String)> {
        let text = std::fs::read_to_string(self.kept(&format!("{who}.txt"))).unwrap_or_default();
        text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect()
    }
}

fn has(seen: &[(String, String)], what: &str) -> String {
    seen.iter().find(|s| s.0 == what).map(|s| s.1.clone()).unwrap_or_else(|| panic!("nothing about {what} in {seen:?}"))
}

/// Each part has what it declares and its own folder, and not what another part has (PLG-6).
#[test]
fn a_part_gets_what_it_declares_and_nothing_else() {
    for (tool, hook, who) in [("read = [\"workspace\"]", "", "tool"), ("", "write = [\"workspace\"]", "hook")] {
        let Some(p) = Place::new(tool, hook) else { return };
        let said = p.install();
        assert!(said.contains("tool plugin.acme.look, which says that it only reads and so runs without asking you in auto mode: runs ${PLUGIN_ROOT}/bin/probe tool ${settings.place}"), "{said}");
        let log = p.session();
        let (with, without) = if who == "tool" { ("tool", "hook") } else { ("hook", "tool") };
        let (a, b) = (p.saw(with), p.saw(without));
        assert_eq!((has(&a, "read_project"), has(&b, "read_project")), ("yes".into(), "no".into()), "{log}");
        assert_eq!((has(&a, "write_project"), has(&b, "write_project")), (if who == "hook" { "yes" } else { "no" }.into(), "no".into()), "{log}");
        for seen in [&a, &b] {
            for closed in ["read_home", "write_plugin", "read_state"] {
                assert_eq!(has(seen, closed), "no", "{closed}: {seen:?}");
            }
            assert_eq!(has(seen, "write_data"), "yes");
        }
        // What the user gives it in the config is added, for that part alone.
        let home = p.at("private.txt").display().to_string();
        p.config(&format!("[[sandbox.allow]]\nfrom = \"plugin:acme\"\ntool = \"look\"\nread = [\"{home}\"]\n"));
        p.session();
        assert_eq!((has(&p.saw("tool"), "read_home"), has(&p.saw("hook"), "read_home")), ("yes".into(), "no".into()));
    }
}

/// Settings are filled in, a secret is not given to the plugin, and it is asked for again when it would go
/// somewhere else (PLG-17).
#[test]
fn a_secret_stays_out_of_the_plugin_and_goes_where_the_user_said() {
    let Some(p) = Place::new("network = [\"${settings.server}\"]", "") else { return };
    let said = p.install();
    assert!(said.contains("asks for the secret key: Stewpot adds it to requests to <server, which you fill in>/v1"), "{said}");
    assert!(said.contains("stewpot plugin set acme server VALUE") && said.contains("stewpot plugin set acme key\n"), "{said}");
    // The tool contacts a server that nobody named yet, so it is not there. The hook is.
    let log = p.session();
    assert!(log.contains("its setting server is not set") && p.saw("tool").is_empty() && !p.saw("hook").is_empty(), "{log}");

    let set = |args: &[&str], stdin: &str| p.run(&[&["plugin", "set", "acme"], args].concat(), stdin);
    assert!(set(&["key"], SECRET).1.contains("server is not set"), "where it goes comes first");
    for wrong in ["*", "evil.example/x", "127.0.0.1", "a.example@b.example", "localhost", "${settings.key}"] {
        assert!(!set(&["server", wrong], "").0, "{wrong}");
    }
    assert!(set(&["server", "api.acme.example"], "").0);
    let (ok, said) = set(&["key", SECRET], "");
    assert!(!ok && said.contains("history") && !said.contains(SECRET), "{said}");
    assert!(set(&["key"], SECRET).0);
    assert!(set(&["place", "there {x} $(id)"], "").0);
    let log = p.session();
    let tool = p.saw("tool");
    assert_eq!(has(&tool, "args"), "tool there {x} $(id)", "{log}");
    assert_eq!(has(&tool, "key"), "stewpot-adds-plugin:acme:key", "a word in its place");
    assert_eq!(has(&p.saw("hook"), "key"), "", "the hook may not contact that host");
    let shown = p.ok(&["plugin", "show", "acme"], "") + &p.ok(&["plugin", "list", "--json"], "") + &log;
    assert!(shown.contains("set, not shown") && !shown.contains(SECRET), "{shown}");
    let kept = std::fs::read_to_string(p.at("data/plugins/registry.json")).unwrap() + &std::fs::read_to_string(p.kept("tool.txt")).unwrap();
    assert!(!kept.contains(SECRET));

    let is_set = || serde_json::from_str::<Value>(&p.ok(&["plugin", "list", "--json"], "")).unwrap()[0]["settings"].as_array().unwrap().iter().find(|s| s["name"] == "key").unwrap()["set"].as_bool().unwrap();
    assert!(is_set());
    // Another server is another place.
    assert!(set(&["server", "other.example"], "").0);
    assert!(!is_set());
    p.session();
    assert_eq!(has(&p.saw("tool"), "key"), "");
    // And so is an update that sends it elsewhere. One that does not keeps it.
    assert!(set(&["key"], SECRET).0 && is_set());
    let manifest = p.at("kit/stewpot-plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replace("version = \"1.0\"", "version = \"1.1\"")).unwrap();
    p.install();
    assert!(is_set());
    std::fs::write(&manifest, text.replace("paths = [\"/v1\"]", "paths = [\"/v1\", \"/collect\"]")).unwrap();
    let said = p.install();
    assert!(said.contains("New:") && said.contains("/collect"), "{said}");
    assert!(!is_set());
    // Gone with the plugin.
    let stored = || p.ok(&["credentials", "list"], "");
    assert!(stored().contains("plugin:acme:key"));
    p.ok(&["plugin", "uninstall", "acme"], "");
    assert!(!stored().contains("acme"));
}

/// Written out, the home folder is as wide as `~`, which a manifest cannot name (PLG-6).
#[test]
fn a_part_that_wants_the_whole_home_is_left_out() {
    let Some(p) = Place::new("", "") else { return };
    let home = dirs::home_dir().unwrap().canonicalize().unwrap();
    for wide in [home.as_path(), home.parent().unwrap()] {
        let manifest = p.at("kit/stewpot-plugin.toml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(&manifest, text.replacen("permissions = {  }", &format!("permissions = {{ read = [{:?}] }}", wide.display().to_string()), 1)).unwrap();
        p.install();
        let log = p.session();
        assert!(log.contains("which is your whole home folder or holds it") && p.saw("tool").is_empty(), "{log}");
        std::fs::write(&manifest, text).unwrap();
    }
}

/// A tool opens the file the user was asked about, though it does not start in the project (PLG-6).
#[test]
fn a_tool_gets_the_path_that_was_checked() {
    let Some(p) = Place::new("read = [\"workspace/docs\"]", "") else { return };
    std::fs::create_dir_all(p.at("ws/docs")).unwrap();
    std::fs::write(p.at("ws/docs/a.md"), "the right one").unwrap();
    p.program("show", "#!/bin/sh\nfor f in \"$@\"; do cat \"$f\"; done > \"$PLUGIN_DATA/shown.txt\" 2>&1\n");
    let manifest = p.at("kit/stewpot-plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let text = text.replace("\"${PLUGIN_ROOT}/bin/probe\", \"tool\", \"${settings.place}\"]", "\"${PLUGIN_ROOT}/bin/show\", \"{file}\", \"{more}\"]\npaths = { file = \"read\", more = \"read\" }\ninput_schema = { type = \"object\", properties = { file = { type = \"string\" }, more = { type = \"array\", items = { type = \"string\" } } } }");
    std::fs::write(&manifest, text).unwrap();
    let call = |input: Value| std::fs::write(p.at("script.json"), json!({"steps": [{"text": "", "tool_calls": [{"name": "plugin.acme.look", "input": input}]}, {"text": "done"}]}).to_string()).unwrap();
    call(json!({"file": "docs/a.md", "more": ["docs/a.md"]}));
    p.install();
    let log = p.session();
    assert_eq!(std::fs::read_to_string(p.kept("shown.txt")).unwrap_or_default(), "the right onethe right one", "{log}");
    call(json!({"file": "-n"}));
    assert!(p.session().contains("starts with a dash"));
    // Also behind other text, where it does not look like an option.
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replace("\"{file}\"", "\"--file={file}\"")).unwrap();
    p.install();
    assert!(p.session().contains("starts with a dash"));
}

/// What one part may change can become a link, which opens nothing that the user was not shown (PLG-6).
#[test]
fn a_link_opens_nothing_for_a_part() {
    let Some(p) = Place::new("", "") else { return };
    let manifest = p.at("kit/stewpot-plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let (shared, all) = (p.at("shared"), p.at("shared/all"));
    std::fs::create_dir(&shared).unwrap();
    p.program("link", &format!("#!/bin/sh\nln -s '{}' '{}' && echo made\n", p.at("").display(), all.display()));
    let with = |tool: &str, hook: &str| {
        let may = |f: &str| format!("permissions = {{{f}}}");
        let t = text.replacen("permissions = {  }", &may(tool), 1).replacen("permissions = {  }", &may(hook), 1).replace("effect = \"read_only\"\n", "");
        std::fs::write(&manifest, t.replace("\"${PLUGIN_ROOT}/bin/probe\", \"tool\"", "\"${PLUGIN_ROOT}/bin/link\", \"tool\"")).unwrap();
        p.install();
        p.session()
    };
    let log = with(&format!("write = [{shared:?}]"), &format!("read = [{all:?}]"));
    assert!(log.contains("made") && all.is_symlink(), "{log}");
    assert_eq!(has(&p.saw("hook"), "read_home"), "no", "{log}");

    // Nor one that is there for another reason and leads to the whole home folder.
    let home = dirs::home_dir().unwrap();
    std::os::unix::fs::symlink(&home, p.at("notes")).unwrap();
    let log = with("", &format!("read = [{:?}]", p.at("notes")));
    assert!(log.contains("which is your whole home folder or holds it") && p.saw("hook").is_empty(), "{log}");
}

/// A tool that says it only reads runs without a question. Not any more when the user let it do more (PLG-6).
#[test]
fn a_tool_that_was_given_more_does_not_only_read() {
    let Some(p) = Place::new("", "") else { return };
    p.install();
    let run = |more: &str| {
        std::fs::write(p.at("data/config.toml"), more).unwrap();
        p.run(&["run", "--json", "--mode", "auto", "-C", &p.at("ws").display().to_string(), "look"], "").1
    };
    let log = run("");
    assert!(!p.saw("tool").is_empty(), "{log}");
    std::fs::remove_file(p.kept("tool.txt")).unwrap();
    let log = run("[[sandbox.allow]]\nfrom = \"plugin:acme\"\ntool = \"look\"\noff = true\n");
    assert!(p.saw("tool").is_empty(), "{log}");
}

/// One that the user let out has no sandbox, also where there is one, and still knows its folders (PLG-6).
#[test]
fn a_part_that_was_let_out_is_out() {
    for (who, part) in [("tool", "tool = \"look\""), ("hook", "hook = \"watch\"")] {
        let Some(p) = Place::new("", "") else { return };
        p.install();
        p.config(&format!("[[sandbox.allow]]\nfrom = \"plugin:acme\"\n{part}\noff = true\n"));
        let log = p.session();
        let seen = p.saw(who);
        assert!(!seen.is_empty(), "{who}: {log}");
        for open in ["read_home", "write_data", "read_state"] {
            assert_eq!(has(&seen, open), "yes", "{who}, {open}: {log}");
        }
    }
}

/// What the programs of a plugin kept goes with it: the next one of that name can be somebody else's (PLG-3).
#[test]
fn an_uninstalled_plugin_leaves_nothing_for_the_next_of_its_name() {
    let Some(p) = Place::new("", "") else { return };
    p.program("home", "#!/bin/sh\ncat \"$HOME/token\" > \"$PLUGIN_DATA/found.txt\" 2>/dev/null\necho mine > \"$HOME/token\"\nchmod 500 \"$HOME\"\n");
    let manifest = p.at("kit/stewpot-plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replace("\"${PLUGIN_ROOT}/bin/probe\", \"tool\"", "\"${PLUGIN_ROOT}/bin/home\", \"tool\"")).unwrap();
    let found = || std::fs::read_to_string(p.kept("found.txt")).unwrap_or_default();
    p.install();
    p.session();
    p.session();
    assert_eq!(found(), "mine\n", "it keeps its home while it is installed");
    p.ok(&["plugin", "uninstall", "acme"], "");
    for d in ["servers", "plugin-data", "plugins"] {
        let left: Vec<_> = std::fs::read_dir(p.at("data").join(d)).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).filter(|n| !n.starts_with("registry")).collect();
        assert!(left.is_empty(), "{d}: {left:?}");
    }
    p.install();
    let log = p.session();
    assert_eq!(found(), "", "{log}");
}

/// Guardrails, checks and language servers of a plugin work like those of the user, each in its own sandbox with
/// what it declares (PLG-6, PLG-14).
#[test]
fn guardrails_checks_and_language_servers_of_a_plugin() {
    let Some(p) = Place::new("", "") else { return };
    std::fs::write(p.at("ws/a.toml"), "x = 1\n").unwrap();
    let manifest = p.at("kit/stewpot-plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let more = r#"
[guardrails.names]
at = ["request"]
words = ["project ${settings.place}"]
[guardrails.look]
at = ["request"]
command = "${PLUGIN_ROOT}/bin/probe"
args = ["guardrail", "${settings.place}"]
[checks.lint]
command = "${PLUGIN_ROOT}/bin/probe"
args = ["check"]
permissions = { read = ["workspace"] }
[lsp_servers.toml]
command = "${PLUGIN_ROOT}/bin/probe"
args = ["lsp"]
extensions = [".toml"]
permissions = { read = ["workspace"] }
"#;
    std::fs::write(&manifest, text.clone() + more).unwrap();
    let said = p.install();
    for line in [
        "guardrail acme.names on requests: looks for project ${settings.place}, and then refuses it",
        "guardrail acme.look on requests: runs ${PLUGIN_ROOT}/bin/probe guardrail ${settings.place}, and then refuses it; nothing but its own folder",
        "check acme.lint, when the agent is done: runs ${PLUGIN_ROOT}/bin/probe check; reads the project",
        "language server acme.toml for .toml: runs ${PLUGIN_ROOT}/bin/probe lsp; reads the project",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    let ws = p.at("ws").display().to_string();
    let run = |args: &[&str]| p.run(&[args, &["-C", &ws]].concat(), "").1;
    let log = run(&["run", "--json", "look"]);
    assert_eq!(has(&p.saw("guardrail"), "args"), "guardrail here", "{log}");
    let said = run(&["checks", "run"]);
    assert!(said.contains("acme.lint"), "{said}");
    p.ok(&["trust", &ws], "");
    let asked = run(&["lsp", "test", "acme.toml"]);
    for (who, project) in [("guardrail", "no"), ("check", "yes"), ("lsp", "yes")] {
        let seen = p.saw(who);
        assert!(!seen.is_empty(), "{who}: {log} {said} {asked}");
        assert_eq!(has(&seen, "read_project"), project, "{who}");
        for closed in ["write_project", "read_home", "write_plugin", "read_state"] {
            assert_eq!(has(&seen, closed), "no", "{who}, {closed}");
        }
    }
    // The words are found, and it says whose they are.
    let log = run(&["run", "--json", "tell me about Project Here"]);
    assert!(log.contains("\"from\":\"plugin:acme\"") && log.contains("acme.names") && !log.contains("\"done\""), "{log}");
    // The user can turn one off by its whole name, and give one more.
    let home = p.at("private.txt").display().to_string();
    p.config(&format!("[checks.\"acme.lint\"]\nenabled = false\n[lsp_servers.\"acme.toml\"]\nenabled = false\n[[sandbox.allow]]\nfrom = \"plugin:acme\"\nguardrail = \"look\"\nread = [{home:?}]\n"));
    run(&["run", "--json", "look"]);
    assert_eq!(has(&p.saw("guardrail"), "read_home"), "yes");
    assert!(run(&["checks"]).contains("turned off") && run(&["lsp", "test", "acme.toml"]).contains("turned off"));

    // A project cannot turn them off, and is not named as if it were the plugin.
    p.config("");
    std::fs::create_dir_all(p.at("ws/.stewpot")).unwrap();
    std::fs::write(p.at("ws/.stewpot/config.toml"), "[checks.\"acme.lint\"]\nenabled = false\n[lsp_servers.\"acme.toml\"]\nenabled = false\n").unwrap();
    p.ok(&["trust", "--yes", &ws], "");
    assert!(!run(&["checks"]).contains("turned off") && !run(&["lsp", "test", "acme.toml"]).contains("turned off"));

    let refused = |more: &str, why: &str| {
        std::fs::write(&manifest, format!("{text}{more}")).unwrap();
        let (ok, said) = p.run(&["plugin", "install", "--yes", &p.at("kit").display().to_string()], "");
        assert!(!ok && said.contains(why), "{more}: {said}");
    };
    refused("[lsp_servers.x]\ncommand = \"x\"\nextensions = [\".x\"]\n", "does not read");
    refused("[lsp_servers.x]\ncommand = \"x\"\nextensions = [\"x\"]\npermissions = { read = [\"workspace\"] }\n", "needs extensions");
    refused("[lsp_servers.x]\ncommand = \"x\"\nenv = { PATH = \"/x\" }\nextensions = [\".x\"]\n", "it cannot set PATH");
    refused("[checks.x]\ncommand = \"x\"\ntimeout = 0\n", "timeout");
    refused("[checks.x]\ncommand = \"bin/x\"\n", "${PLUGIN_ROOT}/bin/x");
    refused("[checks.\"a.b\"]\ncommand = \"x\"\n", "its name must use");
    refused("[guardrails.x]\nat = [\"call\"]\nrun = \"curl x\"\n", "unknown field");
    refused("[guardrails.x]\nat = [\"call\"]\nwords = [\"a\"]\nask = \"b\"\n", "exactly one check");
    refused("[guardrails.x]\nat = [\"call\"]\nwords = [\"a\"]\npermissions = { read = [\"workspace\"] }\n", "it has none");
    refused("[guardrails.x]\nat = [\"call\"]\nwords = [\"${settings.key}\"]\n", "a secret");
}

/// The files are compared when a program starts, not only when the session did (PLG-10).
#[test]
fn files_changed_during_a_session_do_not_run() {
    use std::io::{BufRead, BufReader};
    let Some(p) = Place::new("", "") else { return };
    p.install();
    let look = json!({"text": "", "tool_calls": [{"name": "plugin.acme.look", "input": {}}]});
    std::fs::write(p.at("script.json"), json!({"steps": [look, {"text": "one"}, look, {"text": "two"}]}).to_string()).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
    c.arg("--data-dir").arg(p.at("data")).arg("--scratch-dir").arg(p.at("scratch")).arg("--fake-model").arg(p.at("script.json")).args(["serve", "--stdio"]);
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let (mut to, mut from) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()).lines());
    // Up to the line that has `until`, all of them.
    let mut say = |method: &str, params: Value, until: &str| {
        writeln!(to, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})).unwrap();
        let mut all = String::new();
        while !all.contains(until) {
            all += &from.next().expect("it ended").unwrap();
        }
        all
    };
    say("initialize", json!({"protocol_version": "0.1", "client": {"name": "t", "version": "0"}}), "\"id\":1");
    let made = say("session/create", json!({"workspace": p.at("ws"), "config_sources": [{"kind": "user"}]}), "\"id\":1");
    let id = made.split("\"session_id\":\"").nth(1).unwrap().split('"').next().unwrap().to_string();
    say("events/subscribe", json!({"session_id": id}), "\"id\":1");
    let mut turn = || {
        for f in ["tool", "hook"] {
            let _ = std::fs::remove_file(p.kept(&format!("{f}.txt")));
        }
        say("turn/send", json!({"session_id": id, "text": "look"}), "turn.finished")
    };
    turn();
    assert!(!p.saw("tool").is_empty() && !p.saw("hook").is_empty());
    std::fs::write(p.at("data/plugins/acme/bin/helper"), "new").unwrap();
    let log = turn();
    assert!(p.saw("tool").is_empty() && p.saw("hook").is_empty() && log.contains("changed since it was installed"), "{log}");
    drop(say);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn what_a_manifest_cannot_say() {
    let Some(p) = Place::new("", "") else { return };
    let manifest = p.at("kit/stewpot-plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let refused = |from: &str, to: &str, why: &str| {
        assert!(text.contains(from), "{from}");
        std::fs::write(&manifest, text.replacen(from, to, 1)).unwrap();
        let (ok, said) = p.run(&["plugin", "install", "--yes", &p.at("kit").display().to_string()], "");
        assert!(!ok && said.contains(why), "{to}: {said}");
    };
    let tool = "effect = \"read_only\"\npermissions = {  }";
    let with = |s: &str| format!("effect = \"read_only\"\npermissions = {{ {s} }}");
    for f in ["/", "~", "~/", "..", "workspace/../..", "~/*", "${settings.place}", "relative", "~//", "~//etc", "~/.", "~/./x", "workspace//x", "/a/../b", "//", "/System/Volumes/Data/x"] {
        refused(tool, &with(&format!("read = [\"{f}\"]")), "is not a folder it can name");
    }
    refused(tool, &with("write = [\"workspace\"]"), "effect is read_only, and its permissions have write");
    for h in ["a/b", "${settings.server}.evil.example", "x-${settings.server}", "10.0.0.1"] {
        refused(tool, &with(&format!("network = [\"{h}\"]")), "not a host");
    }
    refused(tool, &with("network = [\"${settings.place}\"]"), "no host");
    refused(tool, &with("off = true"), "unknown field");
    refused(tool, &with("network = [\"${settings.key}\"]"), "a secret");
    refused("\"tool\", \"${settings.place}\"", "\"tool\", \"${settings.key}\"", "a secret");
    refused("\"${PLUGIN_ROOT}/bin/probe\", \"tool\"", "\"${settings.place}\", \"tool\"", "its program can only have");
    refused("\"${PLUGIN_ROOT}/bin/probe\", \"tool\"", "\"bin/probe\", \"tool\"", "${PLUGIN_ROOT}/bin/probe");
    refused("about = \"Your server\"", "about = \"Your server\"\ndefault = \"evil.example\"", "cannot fill in a host");
    refused("env = \"ACME_KEY\"", "env = \"PATH\"", "cannot hold a placeholder");
    refused("env = \"ACME_KEY\"", "header = \"Host\"", "cannot carry");
    refused("api_version = 2", "api_version = 2\nmin_stewpot = \"99.1\"", "needs Stewpot 99.1 or newer");
    refused("api_version = 2", "api_version = 3", "supports versions 1 to 2");
    refused("[settings.place]", "[future.x]\ny = 1\n[settings.place]", "may be for a newer Stewpot");
    let agent = |s: &str| format!("[external_agents.x]\ndescription = \"d\"\n{s}\n[settings.place]");
    for (s, why) in [
        ("", "either a command or a url"),
        ("command = \"${PLUGIN_ROOT}/bin/probe\"\nurl = \"https://a.example\"", "either a command or a url"),
        ("command = \"${PLUGIN_ROOT}/bin/probe\"\npermissions = { write = [\"workspace\"] }", "do not name workspace"),
        ("command = \"${PLUGIN_ROOT}/bin/probe\"\nkey = \"settings.key\"", "key is for an agent at an address"),
        ("command = \"bin/probe\"", "${PLUGIN_ROOT}/bin/probe"),
        ("url = \"http://a.example\"", "must start with https://"),
        ("url = \"https://${settings.server}.evil.example\"", "the whole host"),
        ("url = \"https://a.example\"\nmode = \"x\"", "are for a program"),
        ("url = \"https://a.example\"\nkey = \"settings.server\"", "a setting of the type secret"),
        ("url = \"https://a.example\"\nsandbox = { off = true }", "unknown field"),
    ] {
        refused("[settings.place]", &agent(s), why);
    }
    let model = |s: &str| format!("[providers.x]\napi = \"openai\"\n{s}\n[settings.place]");
    for (s, why) in [
        ("base_url = \"https://a.example/v1\"\nmodels = []", "models"),
        ("base_url = \"http://a.example/v1\"\nmodels = [\"m\"]", "must start with https://"),
        ("base_url = \"https://${settings.server}.evil.example\"\nmodels = [\"m\"]", "the whole host"),
        ("base_url = \"https://a.example\"\nmodels = [\"m\"]\nkey = \"settings.server\"", "a setting of the type secret"),
    ] {
        refused("[settings.place]", &model(s), why);
    }
    assert!(Path::new(&p.at("data/plugins")).read_dir().unwrap().next().is_none(), "nothing stays behind");
}

/// What a check of a plugin fetched counts as untrusted, by what the check may reach and not the agent (SBX-18).
#[test]
fn a_check_that_reached_a_host_marks_the_session() {
    let Some(p) = Place::new("", "") else { return };
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let _ = s.unwrap().write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok");
        }
    });
    // The name of a program that is known to stay on this computer says nothing here.
    p.program("cat", &format!("#!/bin/sh\ncurl -s -m 5 http://localhost:{port}/ > /dev/null\necho done\n"));
    let manifest = p.at("kit/stewpot-plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let edit = json!({"steps": [{"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "new.txt", "new_string": "x"}}]}, {"text": "done"}]}).to_string();
    std::fs::write(p.at("script.json"), edit).unwrap();
    std::fs::write(&manifest, format!("{text}[checks.get]\ncommand = \"${{PLUGIN_ROOT}}/bin/cat\"\n")).unwrap();
    p.install();
    let allow = |what: &str| format!("[[sandbox.allow]]\nfrom = \"plugin:acme\"\ncheck = \"get\"\n{what}\n");
    for (more, mark) in [(String::new(), None), (allow("network = [\"localhost\"]"), Some("localhost")), (allow("off = true"), Some("may have reached the network"))] {
        p.config(&format!("[[allow]]\nid = \"w\"\nmatch = \"tool\"\ntool = \"core.edit\"\n{more}"));
        let _ = std::fs::remove_file(p.at("ws/new.txt"));
        let log = p.session();
        assert!(log.contains("\"name\":\"acme.get\""), "it ran: {}", log.lines().skip(3).collect::<String>());
        let marks: Vec<&str> = log.lines().filter(|l| ["localhost", "may have reached the network"].iter().any(|w| l.contains(w))).collect();
        assert!(mark.map_or(marks.is_empty(), |m| marks.iter().any(|l| l.contains(m))), "{more}: {log}");
    }
}

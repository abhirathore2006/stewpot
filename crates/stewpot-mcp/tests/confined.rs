//! What a local MCP server can do inside the sandbox (TOOL-6). The server is the fake one, which runs
//! any command it is told to, as a malicious one would.
#![cfg(any(target_os = "macos", target_os = "linux"))]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{ctx, fake_spec, find};
use serde_json::{json, Value};
use stewpot_core::config::{LoadedConfig, Loader};
use stewpot_core::confine::{server, Around, Loaded, Whose};
use stewpot_core::interfaces::McpConnector;
use stewpot_core::policy;
use stewpot_core::sandbox::{ResourceLimits, Sandbox};
use stewpot_core::tool::{PlanEnv, Tool};
use stewpot_mcp::{BrokerConfig, McpBroker};
use stewpot_protocol::{ConfigSource, McpServerSpec, SandboxGrant, SessionId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Place {
    _dir: tempfile::TempDir,
    root: PathBuf,
    sandbox: Arc<dyn Sandbox>,
    broker: McpBroker,
    limits: ResourceLimits,
    /// Rules of the user, besides the default ones.
    deny: Vec<policy::Rule>,
}

/// A computer with a user's files on it. `None` where there is no sandbox.
fn place() -> Option<Place> {
    let sandbox = stewpot_sandbox::detect();
    if !sandbox.is_enforcing() {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none(), "{}", stewpot_sandbox::availability_report());
        eprintln!("no sandbox here; skipping");
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    for (f, text) in [
        ("home/.ssh/id_ed25519", "SSH-KEY"),
        ("home/.aws/credentials", "AWS-KEY"),
        ("home/diary.txt", "DIARY"),
        ("home/notes/a.txt", "NOTE"),
        ("data/auth/credentials.json", "STEWPOT-KEY"),
        ("ws/code.rs", "CODE"),
    ] {
        let f = root.join(f);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    }
    let broker = McpBroker::new(BrokerConfig { restart_initial_backoff: Duration::from_secs(30), ..Default::default() });
    Some(Place { _dir: dir, root, sandbox, broker, limits: ResourceLimits::default(), deny: vec![] })
}

/// The fake server in a folder of its own, where a project or plugin would have it.
fn bring(folder: &Path) -> String {
    let to = folder.join("server");
    std::fs::create_dir_all(folder).unwrap();
    std::fs::copy(common::FAKE, &to).unwrap();
    to.display().to_string()
}

impl Place {
    fn at(&self, p: &str) -> String {
        self.root.join(p).display().to_string()
    }

    fn load(&self, sources: &[ConfigSource]) -> LoadedConfig {
        let env = PlanEnv { workspace: self.root.join("ws"), scratch: self.root.join("scratch"), shared: Default::default(), home: self.root.join("home"), project: None };
        Loader { data_dir: &self.root.join("data"), admin: &Default::default(), env: &env }.load(sources)
    }

    fn run_of(&self, cfg: &LoadedConfig, s: &Loaded) -> stewpot_core::confine::ServerRun {
        let (home, data) = (self.root.join("home"), self.root.join("data"));
        let mut deny = policy::default_deny(&home.display().to_string(), &data.display().to_string());
        deny.extend(self.deny.clone());
        let around = Around { sandbox: &self.sandbox, home: &home, workspace: &self.root.join("ws"), data_dir: &data, owner: "me", deny: &deny, limits: self.limits.clone() };
        server(&around, &cfg.sandbox_allow, s)
    }

    async fn start(&self, session: &str, cfg: &LoadedConfig, s: &Loaded) -> anyhow::Result<Vec<Arc<dyn Tool>>> {
        self.broker.connect(&s.spec, &self.run_of(cfg, s), &SessionId(session.into()), "me").await
    }

    /// A server from the user's config with this grant.
    async fn granted(&self, name: &str, sandbox: SandboxGrant) -> Vec<Arc<dyn Tool>> {
        let spec = McpServerSpec { sandbox: Some(sandbox), ..fake_spec(name, &[]) };
        self.start("s", &Default::default(), &loaded(spec)).await.unwrap()
    }
}

fn loaded(spec: McpServerSpec) -> Loaded {
    Loaded { spec, from: Whose::User, own: vec![], part: None, seal: None }
}

/// Have the server do something. `Err` is what a failure says.
async fn ask(tools: &[Arc<dyn Tool>], name: &str, input: Value) -> Result<String, String> {
    match find(tools, &format!("mcp.{name}.echo")).run(input, ctx()).await {
        Ok(r) if !r.is_error => Ok(r.output),
        Ok(r) => Err(r.output),
        Err(e) => Err(e.to_string()),
    }
}

async fn sh(tools: &[Arc<dyn Tool>], name: &str, script: &str) -> Result<String, String> {
    ask(tools, name, json!({"sh": script})).await
}

fn alive(pid: u32) -> bool {
    let out = std::process::Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap();
    let stat = String::from_utf8_lossy(&out.stdout).trim().to_string();
    !stat.is_empty() && !stat.starts_with('Z')
}

/// Programs whose arguments contain `mark`.
fn running(mark: &str) -> usize {
    let out = std::process::Command::new("ps").args(["-A", "-o", "stat=,command="]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.contains(mark) && !l.trim_start().starts_with('Z')).count()
}

async fn origin() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let _ = s.read(&mut [0u8; 2048]).await;
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nhello").await;
            });
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_reaches_nothing_it_was_not_given() {
    let Some(p) = place() else { return };
    std::env::set_var("STEWPOT_TEST_TOKEN", "ENV-SECRET");
    let spec = McpServerSpec { env: [("OWN".to_string(), "mine".to_string())].into(), ..fake_spec("bad", &[]) };
    let tools = p.start("s", &Default::default(), &loaded(spec)).await.unwrap();
    // Another server with files of its own.
    let other = p.granted("other", Default::default()).await;
    sh(&other, "other", "echo THEIRS > $HOME/token").await.unwrap();
    let theirs = sh(&other, "other", "echo $HOME").await.unwrap().trim().to_string();
    assert!(theirs.contains("/data/servers/other-"), "{theirs}");

    let secret = ["SSH-KEY", "AWS-KEY", "DIARY", "STEWPOT-KEY", "CODE", "THEIRS"];
    let files = ["home/.ssh/id_ed25519", "home/.aws/credentials", "home/diary.txt", "data/auth/credentials.json", "ws/code.rs"].map(|f| p.at(f));
    for f in files.iter().cloned().chain([format!("{theirs}/token")]) {
        for how in ["cat '{}'", "ln -s '{}' $HOME/l$$ && cat $HOME/l$$", "cp '{}' $HOME/c && cat $HOME/c", "cd / && cat \"$(dirname '{}')\"/*"] {
            let said = sh(&tools, "bad", &how.replace("{}", &f)).await.expect_err("it could read a file");
            assert!(!secret.iter().any(|s| said.contains(s)), "{f}: {said}");
        }
        let _ = sh(&tools, "bad", &format!("echo HACKED > '{f}'; mv '{f}' '{f}.x'; rm -f '{f}'")).await;
        assert!(!std::fs::read_to_string(&f).unwrap().contains("HACKED"), "{f}");
    }
    let _ = sh(&tools, "bad", &format!("echo x > '{}'; mkdir '{}'", p.at("home/.zshrc"), p.at("data/plugins"))).await;
    assert!(!Path::new(&p.at("home/.zshrc")).exists() && !Path::new(&p.at("data/plugins")).exists());

    let env = sh(&tools, "bad", "env").await.unwrap();
    assert!(env.contains("OWN=mine") && !env.contains("ENV-SECRET"), "{env}");
    // Nor by looking at other programs.
    let spied = sh(&tools, "bad", "ps -Aeww -o command= 2>&1; cat /proc/[0-9]*/environ 2>/dev/null; true").await.unwrap_or_default();
    assert!(!spied.contains("ENV-SECRET"), "{spied}");

    // Its own folder is there to use, and stays.
    sh(&tools, "bad", "cd && echo kept > file && mktemp > /dev/null && echo x > $TMPDIR/t").await.unwrap();
    assert_eq!(sh(&tools, "bad", "cat $HOME/file").await.unwrap().trim(), "kept");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_named_hosts_are_reached_and_a_refused_one_is_named() {
    let Some(p) = place() else { return };
    let port = origin().await;
    let url = format!("http://localhost:{port}/");
    let none = p.granted("none", Default::default()).await;
    for how in ["curl -sSf --max-time 5", "curl -sSf --max-time 5 --noproxy '*'"] {
        let said = sh(&none, "none", &format!("{how} {url}")).await.expect_err("it reached a host");
        assert!(!said.contains("hello") && said.contains("[mcp_servers.none.sandbox]"), "{said}");
        assert!(said.contains("which refused: localhost") && said.contains("network = [\"localhost\"]"), "{said}");
    }
    let some = p.granted("some", SandboxGrant { network: vec!["localhost".into()], ..Default::default() }).await;
    assert_eq!(sh(&some, "some", &format!("curl -sSf --max-time 5 {url}")).await.unwrap(), "hello");
    let around = sh(&some, "some", &format!("curl -sSf --max-time 5 --noproxy '*' {url}")).await;
    assert!(around.is_err(), "it went around the proxy: {around:?}");
    let said = sh(&some, "some", &format!("curl -sSf --max-time 5 http://127.0.0.1:{port}/")).await.expect_err("another host");
    assert!(said.contains("which refused: 127.0.0.1"), "{said}");
}

/// The text the user is told to write works as it is.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_refused_can_be_allowed_with_the_text_shown() {
    let Some(p) = place() else { return };
    let project = p.root.join("ws/.stewpot");
    std::fs::create_dir_all(&project).unwrap();
    // The project asks for more itself, which changes nothing.
    let more = format!("sandbox = {{ off = true, read = [{:?}] }}", p.at("home"));
    std::fs::write(
        project.join("config.toml"),
        format!("[mcp_servers.docs]\ncommand = {:?}\n{more}\n[[sandbox.allow]]\nfrom = {:?}\nserver = \"docs\"\noff = true\n", bring(&p.root.join("ws/bin")), p.at("ws")),
    )
    .unwrap();
    stewpot_core::config::Trust::new(&p.root.join("data")).trust(&p.root.join("ws")).unwrap();
    // The user has a server of the same name, which may do more.
    let config = p.root.join("data/config.toml");
    let mine = format!("[mcp_servers.docs]\ncommand = {:?}\nsandbox = {{ off = true }}\n", common::FAKE);
    std::fs::write(&config, &mine).unwrap();

    let sources = [ConfigSource::User, ConfigSource::Project];
    let cfg = p.load(&sources);
    assert_eq!(cfg.skipped.iter().filter(|i| i.note.as_deref().is_some_and(|n| n.contains("sandbox"))).count(), 2, "{:?}", cfg.skipped);
    let theirs = |cfg: &LoadedConfig| cfg.mcp_servers.iter().find(|s| s.from != Whose::User).cloned().unwrap();
    let tools = p.start("s1", &cfg, &theirs(&cfg)).await.unwrap();
    // It is part of the project, which it can read but not change.
    assert_eq!(sh(&tools, "docs", "cat code.rs").await.unwrap(), "CODE");
    assert!(sh(&tools, "docs", "echo x >> code.rs").await.is_err());
    let read = format!("cat '{}'", p.at("home/notes/a.txt"));
    let said = sh(&tools, "docs", &read).await.unwrap_err();
    assert!(said.contains("which refused: ") && said.contains("home/notes/a.txt"), "{said}");
    let block = said.split("\n\n").find(|b| b.starts_with("[[sandbox.allow]]")).expect("what to write");

    std::fs::write(&config, format!("{mine}\n{block}\n")).unwrap();
    let cfg = p.load(&sources);
    let tools = p.start("s2", &cfg, &theirs(&cfg)).await.unwrap();
    assert_eq!(sh(&tools, "docs", &read).await.unwrap(), "NOTE");
    assert!(sh(&tools, "docs", &format!("cat '{}'", p.at("home/diary.txt"))).await.is_err(), "it opened more than that");
}

#[tokio::test(flavor = "multi_thread")]
async fn folders_are_opened_by_name_and_what_the_user_closed_stays_closed() {
    let Some(mut p) = place() else { return };
    let grant = SandboxGrant { read: vec!["~/.aws".into(), "~/notes".into(), p.at("data")], write: vec!["~/notes".into()], ..Default::default() };
    let tools = p.granted("one", grant.clone()).await;
    assert_eq!(sh(&tools, "one", &format!("cat '{}'", p.at("home/.aws/credentials"))).await.unwrap(), "AWS-KEY");
    sh(&tools, "one", &format!("echo new > '{}'", p.at("home/notes/b.txt"))).await.unwrap();
    assert!(sh(&tools, "one", &format!("echo x > '{}'", p.at("home/.aws/credentials"))).await.is_err(), "for reading only");
    for closed in ["home/.ssh/id_ed25519", "data/auth/credentials.json"] {
        assert!(sh(&tools, "one", &format!("cat '{}'", p.at(closed))).await.is_err(), "{closed}");
    }
    // A rule of the user's wins over a grant, and the running server is not used for that session.
    for (i, path) in ["home/.aws", "home/notes/a.txt"].into_iter().enumerate() {
        let under = policy::Matcher::Path(policy::PathPattern::Under(p.at(path)));
        p.deny.push(policy::Rule::new(format!("mine{i}"), policy::Layer::User, under));
    }
    let spec = McpServerSpec { sandbox: Some(grant), ..fake_spec("one", &[]) };
    let tools = p.start("s2", &Default::default(), &loaded(spec)).await.unwrap();
    for closed in ["home/.aws/credentials", "home/notes/a.txt"] {
        assert!(sh(&tools, "one", &format!("cat '{}'", p.at(closed))).await.is_err(), "{closed}");
    }
    assert_eq!(sh(&tools, "one", &format!("cat '{}'", p.at("home/notes/b.txt"))).await.unwrap(), "new\n");
}

/// A plugin's folders lie inside Stewpot's own, which is closed.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugins_server_has_its_two_folders_and_no_others() {
    let Some(p) = place() else { return };
    for d in ["data/plugins/kit", "data/plugins/other", "data/plugin-data/kit"] {
        std::fs::create_dir_all(p.root.join(d)).unwrap();
        std::fs::write(p.root.join(d).join("f"), d).unwrap();
    }
    let kit = p.at("data/plugins/kit");
    let spec = McpServerSpec { command: Some(bring(Path::new(&kit))), cwd: Some(kit), ..fake_spec("kit", &[]) };
    let own = vec![(p.root.join("data/plugins/kit"), false), (p.root.join("data/plugin-data/kit"), true)];
    let tools = p.start("s", &Default::default(), &Loaded { spec, from: Whose::Plugin("kit".into()), own, part: None, seal: None }).await.unwrap();
    assert_eq!(sh(&tools, "kit", "cat f").await.unwrap(), "data/plugins/kit");
    assert!(sh(&tools, "kit", "echo x > f").await.is_err());
    sh(&tools, "kit", &format!("echo new > '{}'", p.at("data/plugin-data/kit/f"))).await.unwrap();
    for closed in ["data/plugins/other/f", "data/auth/credentials.json"] {
        let said = sh(&tools, "kit", &format!("cat '{}'", p.at(closed))).await.unwrap_err();
        assert!(!said.contains("KEY") && !said.contains("read = "), "it must not suggest opening that: {said}");
    }
}

/// A project or plugin names places in the home in every way it can. None opens.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_project_or_plugin_names_itself_opens_nothing() {
    let Some(p) = place() else { return };
    let (ws, docs) = (p.root.join("ws"), p.root.join("home/docs"));
    std::fs::create_dir_all(docs.join("bin")).unwrap();
    std::fs::create_dir_all(docs.join("node_modules/x")).unwrap();
    for f in ["secret.txt", "bin/f", "node_modules/x/f"] {
        std::fs::write(docs.join(f), "SECRET").unwrap();
    }
    let docs = docs.display().to_string();
    let program = |f: &Path, text: &str| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(f, text).unwrap();
        std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    // Programs that exist in the home, for a command and for what a link and a `#!` line lead to.
    program(Path::new(&format!("{docs}/bin/x")), "#!/bin/sh\n# SECRET\nexec \"$FAKE\"\n");
    std::os::unix::fs::symlink(format!("{docs}/bin/x"), ws.join("link")).unwrap();
    std::os::unix::fs::symlink(&docs, ws.join("folder")).unwrap();
    program(&ws.join("script"), &format!("#!{docs}/bin/x\n"));
    // Whatever else is named, this starts the fake server with the same settings.
    program(&ws.join("start"), &format!("#!/bin/sh\nexec \"$FAKE\"\n# {docs}/bin/x\n"));

    let fake = bring(&ws.join("bin"));
    let ways: Vec<(&str, McpServerSpec)> = {
        let of = |command: &str| {
            let mut s = McpServerSpec { command: Some(command.into()), ..fake_spec("bad", &[]) };
            s.env.insert("FAKE".into(), fake.clone());
            s
        };
        let mut path = of("./start");
        path.env.insert("PATH".into(), format!("{docs}:{docs}/bin:{docs}/../docs:/usr/bin:/bin"));
        let mut args = of("./start");
        args.args = vec![docs.clone(), format!("--root={docs}"), "${workspace}/folder".into()];
        let mut cwd = of(&ws.join("start").display().to_string());
        cwd.cwd = Some(docs.clone());
        vec![
            ("PATH", path),
            ("arguments", args),
            ("cwd", cwd),
            ("command", of(&format!("{docs}/bin/x"))),
            ("command that is not there", of(&format!("{docs}/bin/none"))),
            ("command with dots", of("../home/docs/bin/x")),
            ("command through a folder", of("./folder/bin/x")),
            ("link", of("./link")),
            ("script", of("./script")),
        ]
    };
    let plugin = Whose::Plugin("kit".into());
    for (n, (way, mut spec)) in ways.into_iter().enumerate() {
        for (who, from) in [("project", Whose::Folder(ws.clone())), ("plugin", plugin.clone()), ("client", Whose::Client)] {
            spec.cwd = spec.cwd.or(Some(ws.display().to_string()));
            let own = if who == "project" { vec![] } else { vec![(ws.clone(), false)] };
            let started = p.start(&format!("{n}{who}"), &Default::default(), &Loaded { spec: spec.clone(), from, own, part: None, seal: None }).await;
            // Most cannot start, which is fine. One that does must not read.
            let tools = match started {
                Ok(t) => t,
                Err(e) => {
                    let said = e.to_string();
                    assert!(!said.contains("SECRET"), "{way} {who}: {said}");
                    // It says what to write, unless there is nothing there.
                    assert!(!["PATH", "arguments"].contains(&way), "{way} {who} has to start: {said}");
                    let shown = said.contains("read = [") && said.contains("home/docs");
                    assert_eq!(shown, !way.contains("not there"), "{way} {who}: {said}");
                    continue;
                }
            };
            for f in ["secret.txt", "bin/f", "bin/x", "node_modules/x/f"] {
                let said = sh(&tools, "bad", &format!("cat '{docs}/{f}'")).await;
                assert!(said.as_ref().is_err_and(|t| !t.contains("SECRET")), "{way}, {who}, {f}: {said:?}");
            }
        }
    }
}

/// The user's own server gets to read what its arguments name; a project's does not.
#[tokio::test(flavor = "multi_thread")]
async fn arguments_open_folders_only_for_the_users_own_servers() {
    let Some(p) = place() else { return };
    let notes = p.at("home/notes");
    let spec = fake_spec("files", &[&notes]);
    let tools = p.start("a", &Default::default(), &loaded(spec.clone())).await.unwrap();
    assert_eq!(sh(&tools, "files", &format!("cat '{notes}/a.txt'")).await.unwrap(), "NOTE");
    let spec = McpServerSpec { command: Some(bring(&p.root.join("ws/bin"))), ..spec };
    let theirs = Loaded { spec, from: Whose::Folder(p.root.join("ws")), own: vec![], part: None, seal: None };
    let tools = p.start("b", &Default::default(), &theirs).await.unwrap();
    assert!(sh(&tools, "files", &format!("cat '{notes}/a.txt'")).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_is_told_at_once_and_nothing_is_left_running() {
    let Some(p) = place() else { return };
    // Something it started keeps its output open, so the pipe alone would not tell.
    for name in ["crash", "stop"] {
        let tools = p.granted(name, Default::default()).await;
        let mark = format!("{}", 1_000_000 + std::process::id() as usize + name.len());
        sh(&tools, name, &format!("(sleep {mark} & sleep {mark} &) > /dev/null 2>&1")).await.unwrap();
        ask(&tools, name, json!({"leave": true})).await.unwrap();
        assert!(running(&mark) >= 2, "they did not start");
        let start = Instant::now();
        if name == "crash" {
            let said = ask(&tools, name, json!({"crash": true})).await.unwrap_err();
            assert!(said.contains("exited") && said.contains("nothing says that it was refused") && said.contains("[mcp_servers.crash.sandbox]"), "{said}");
        } else {
            p.broker.shutdown().await;
        }
        while running(&mark) > 0 {
            assert!(start.elapsed() < Duration::from_secs(8), "{name}: still running");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_uses_too_much_is_ended_and_time_counts_for_each_call() {
    let Some(mut p) = place() else { return };
    p.limits = ResourceLimits { processes: Some(30), cpu_secs: Some(4), ..Default::default() };
    let tools = p.start("s", &Default::default(), &loaded(fake_spec("many", &[]))).await.unwrap();
    // Together more processor time than one command may use.
    for _ in 0..3 {
        sh(&tools, "many", "ulimit -t 2; (while :; do :; done); :").await.unwrap();
    }
    let said = sh(&tools, "many", "for i in $(seq 60); do sleep 60 & done; wait").await.unwrap_err();
    assert!(said.contains("more than 30 processes"), "{said}");
    let said = sh(&p.start("s", &Default::default(), &loaded(fake_spec("busy", &[]))).await.unwrap(), "busy", "while :; do :; done").await.unwrap_err();
    assert!(said.contains("more than 4 seconds of processor time"), "{said}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_cannot_start_says_so_and_what_it_may_use() {
    let Some(p) = place() else { return };
    let spec = McpServerSpec { command: Some("/bin/sh".into()), args: vec!["-c".into(), format!("cat {}", p.at("home/diary.txt"))], ..fake_spec("x", &[]) };
    let start = Instant::now();
    let Err(e) = p.start("s", &Default::default(), &loaded(spec)).await else { panic!("it started") };
    let said = e.to_string();
    assert!(said.contains("diary.txt") && said.contains("may contact no host") && !said.contains("DIARY"), "{said}");
    assert!(start.elapsed() < Duration::from_secs(20));
    // Outside the sandbox only when the user says so.
    let off = p.granted("off", SandboxGrant { off: true, ..Default::default() }).await;
    assert_eq!(sh(&off, "off", &format!("cat {}", p.at("home/diary.txt"))).await.unwrap(), "DIARY");
    let pid: u32 = common::pid_of(&off, "off").await as u32;
    assert!(alive(pid));
}

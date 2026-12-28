//! The lists of hosts hold for the programs of a push too (REV-12). In a program of its own, as those
//! lists count for a whole process.
#![cfg(unix)]

mod share;

use serde_json::json;
use share::*;
use stewpot_core::*;

static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn a_closed_server_is_refused_before_anything_starts() {
    let _one = ONE_AT_A_TIME.lock().await;
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    let id = h.create().await;
    let set = |text: &str| std::fs::write(h.root.join("data/config.toml"), text).unwrap();
    let p = h.params(&id);
    let pr = PushParams { pull: true, title: "T".into(), ..p.clone() };
    for lists in ["block = [\"github.invalid\"]", "only = [\"*.example.com\"]"] {
        set(&format!("[network]\n{lists}\n"));
        for p in [&p, &pr] {
            let e = h.look(p).await.unwrap_err();
            assert!(e.message.contains("github.invalid") && e.data.code == stewpot_protocol::ErrorCode::Forbidden, "{lists}: {e:?}");
        }
        assert!(h.checks(&id).await.is_err());
    }
    assert!(h.log("ssh.log").is_empty() && h.log("gh.log").is_empty(), "something was started");
    // Open for it, ssh has to go to the host that was checked, whatever its own settings say.
    set("[network]\nonly = [\"github.invalid\"]\n");
    h.look(&p).await.unwrap();
    assert!(h.log("ssh.log").contains("\n-oHostName=github.invalid\n-oProxyCommand=none\n"), "{}", h.log("ssh.log"));
    assert!(h.checks(&id).await.unwrap().pull.is_none());
    // A command that is not known to go there is not run.
    h.sh("git config --global core.sshCommand 'ssh -J elsewhere.invalid'");
    let before = h.log("ssh.log").len();
    assert!(h.look(&p).await.unwrap_err().message.contains("core.sshCommand"));
    assert_eq!(h.log("ssh.log").len(), before);
    set("");
    h.look(&p).await.unwrap();
}

/// It could have said `no_push`. Here as well, because such a file closes the lists.
#[tokio::test]
async fn settings_that_cannot_be_read_are_no_permission() {
    let _one = ONE_AT_A_TIME.lock().await;
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    let id = h.create().await;
    std::fs::write(h.root.join("data/config.toml"), "no_push = maybe\n").unwrap();
    for e in [h.look(&h.params(&id)).await.unwrap_err(), h.checks(&id).await.unwrap_err()] {
        assert!(e.data.code == stewpot_protocol::ErrorCode::Forbidden && e.message.contains("config.toml"), "{e:?}");
    }
    assert!(h.log("ssh.log").is_empty() && h.log("gh.log").is_empty());
    // The lists of every data folder count in this program, so those of this one have to be read again as open.
    std::fs::write(h.root.join("data/config.toml"), "").unwrap();
    h.look(&h.params(&id)).await.unwrap();
}

/// Folders that settings, rules or other sessions open to agents count like the project (REV-12). Here, as it changes the settings.
#[tokio::test]
async fn what_any_agent_can_write_chooses_nothing() {
    let _one = ONE_AT_A_TIME.lock().await;
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    let id = h.create().await;
    let p = h.params(&id);
    let dots = h.home("dots");
    std::fs::create_dir_all(dots.join("bin")).unwrap();
    h.sh("mv \"$HOME/.gitconfig\" \"$HOME/dots/gitconfig\"; ln -s \"$HOME/dots/gitconfig\" \"$HOME/.gitconfig\"");
    h.look(&p).await.unwrap();
    let config = h.root.join("data/config.toml");
    for (set, why) in [
        ("[sandbox]\nwrite = [\"~/dots\"]", "[sandbox] write"),
        ("[sandbox]\nwrite = [\"~/\"]", "[sandbox] write"),
        ("[[sandbox.allow]]\nfrom = \"/somewhere\"\nserver = \"x\"\nwrite = [\"~/dots\"]", "[[sandbox.allow]]"),
        ("[mcp_servers.x]\ncommand = \"x\"\nsandbox = { write = [\"~/dots\"] }", "[mcp_servers]"),
        ("[lsp_servers.x]\ncommand = \"x\"\nextensions = [\".x\"]\nsandbox = { write = [\"~/dots\"] }", "[lsp_servers]"),
        ("[setup.x]\nrun = \"x\"\nsandbox = { write = [\"~/dots\"] }", "[setup]"),
        ("[external_agents.x]\ncommand = \"x\"\nsandbox = { write = [\"~/dots\"] }", "[external_agents]"),
        ("[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"x\"\nsandbox = { write = [\"~/dots\"] }", "a hook in your settings"),
        ("[[allow]]\nid = \"x\"\nmatch = \"write\"\npath = \"~/dots/**\"", "a rule allows"),
    ] {
        std::fs::write(&config, set).unwrap();
        let e = h.look(&p).await.unwrap_err();
        assert!(e.message.contains("an agent can write") && e.message.contains(why), "{set}: {e:?}");
    }
    // A program there is passed over, and one that is nowhere else is not started.
    h.sh("rm \"$HOME/.gitconfig\"; mv \"$HOME/dots/gitconfig\" \"$HOME/.gitconfig\"");
    let ran = h.root.join("ran");
    for n in ["git", "ssh"] {
        script(&dots.join("bin").join(n), &format!("#!/bin/sh\ntouch '{}'\n", ran.display()));
    }
    let first = |d: &[&str]| {
        let mut cfg = EngineConfig::from_home();
        (cfg.data_dir, cfg.scratch_dir, cfg.home, cfg.copies_dir) = (h.root.join("data"), h.root.join("scratch"), h.root.join("home"), h.root.join("copies"));
        cfg.path = Some(std::env::join_paths(d.iter().map(|d| h.root.join(d))).unwrap());
        cfg
    };
    std::fs::write(&config, "[sandbox]\nwrite = [\"~/dots\"]").unwrap();
    let look = |cfg: EngineConfig| {
        let (engine, client, p) = (Engine::new(cfg).unwrap(), h.client.clone(), p.clone());
        tokio::task::spawn_blocking(move || engine.push_preview(&client, &p))
    };
    let seen = look(first(&["home/dots/bin", "bin", "tools"])).await.unwrap().unwrap();
    assert_eq!(seen.programs[1], h.root.join("bin/ssh").display().to_string());
    let e = look(first(&["home/dots/bin", "tools"])).await.unwrap().unwrap_err();
    assert!(e.message.contains("ssh is not installed, or only in folders where an agent can write"), "{e:?}");
    assert!(!ran.exists());
    // The project of another session.
    std::fs::remove_file(&config).unwrap();
    h.sh("mv \"$HOME/.gitconfig\" \"$HOME/dots/gitconfig\"; ln -s \"$HOME/dots/gitconfig\" \"$HOME/.gitconfig\"");
    h.look(&p).await.unwrap();
    h.call("session/create", json!({"workspace": dots, "acknowledge_no_sandbox": true})).await.unwrap();
    assert!(h.look(&p).await.unwrap_err().message.contains("the project of a session"));
}

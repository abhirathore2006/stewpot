//! The lists of hosts hold for the programs of a push too (REV-12). In a program of its own, as those
//! lists count for a whole process.
#![cfg(unix)]

mod share;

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

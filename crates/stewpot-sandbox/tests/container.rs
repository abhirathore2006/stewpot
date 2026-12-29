//! Commands in real containers. Only where the variable names them, as in CI: `docker debian:stable`, `podman …`, or with a
//! runtime `docker debian:stable runsc`.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use stewpot_core::sandbox::{run_command, CommandSpec, ExecOutput, NetworkAccess, ResourceLimits, Sandbox, SandboxProfile};
use stewpot_sandbox::{Container, ContainerSandbox};
use tokio_util::sync::CancellationToken;

fn profile(write: &[&Path]) -> SandboxProfile {
    SandboxProfile {
        fixed: vec![],
        credentials: None,
        exceptions: vec![],
        refused: None,
        reached: None,
        read_roots: vec![],
        write_roots: write.iter().map(|p| p.to_path_buf()).collect(),
        deny_paths: vec![],
        denied: Default::default(),
        network: NetworkAccess::None,
        limits: ResourceLimits::default(),
    }
}

async fn run(sb: &ContainerSandbox, script: &str, cwd: &Path, p: &SandboxProfile) -> ExecOutput {
    let env = BTreeMap::from([("MINE".to_string(), "it's $HOME".to_string())]);
    let cmd = CommandSpec { program: "/bin/sh".into(), args: vec!["-c".into(), script.into()], cwd: cwd.into(), env, stdin: Some(b"from outside".to_vec()), after_kill: None };
    run_command(&sb.wrap(cmd, p).unwrap(), &p.limits, &CancellationToken::new(), None).await.unwrap()
}

/// SBX-1, CLD-23. Opening it tries out what it has to hold, so that is not repeated here.
#[tokio::test]
async fn a_real_container_confines_commands() {
    let Ok(named) = std::env::var("STEWPOT_TEST_CONTAINER") else {
        eprintln!("STEWPOT_TEST_CONTAINER is not set; skipping");
        return;
    };
    let parts: Vec<&str> = named.split_whitespace().collect();
    let container = Container { program: Some(parts[0].into()), image: parts[1].into(), runtime: parts.get(2).map(|r| r.to_string()) };
    let sb = ContainerSandbox::open(container.clone()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let ws = root.join("w, s");
    std::fs::create_dir_all(ws.join("shut/open")).unwrap();
    std::fs::write(ws.join("shut/a"), "TOPSECRET").unwrap();
    std::fs::write(ws.join("shut/open/b"), "plums").unwrap();
    std::fs::write(ws.join("key"), "TOPSECRET").unwrap();
    std::fs::write(root.join("mine"), "TOPSECRET").unwrap();

    let mut p = profile(&[&ws]);
    p.deny_paths = vec![ws.join("shut"), ws.join("key")];
    p.exceptions = vec![(ws.join("shut/open"), false)];
    let out = run(&sb, "cat; echo; echo $MINE; cat shut/open/b; echo made > ok; cat shut/a key ../mine; mv shut other; echo x > /usr/x; exit 7", &ws, &p).await;
    assert_eq!(out.status, Some(7), "{}", out.output);
    assert!(out.output.starts_with("from outside\nit's $HOME\nplums") && !out.output.contains("TOPSECRET"), "{}", out.output);
    // What it made belongs to who started it.
    use std::os::unix::fs::MetadataExt;
    assert_eq!(std::fs::metadata(ws.join("ok")).unwrap().uid(), std::fs::metadata(&root).unwrap().uid());
    assert!(ws.join("shut/a").exists());
    if parts.get(2) == Some(&"runsc") {
        let out = run(&sb, "cat /proc/version", &ws, &p).await;
        assert!(out.output.contains("gvisor"), "the kernel is not that of gVisor: {}", out.output);
    }

    // It ends with the command that is stopped.
    p.limits.wall = Duration::from_secs(4);
    let out = run(&sb, "while true; do date > tick; sleep 0.2; done", &ws, &p).await;
    assert!(out.timed_out && ws.join("tick").exists(), "{}", out.output);
    tokio::time::sleep(Duration::from_secs(8)).await;
    let last = std::fs::metadata(ws.join("tick")).unwrap().modified().unwrap();
    assert!(last.elapsed().unwrap() > Duration::from_secs(2), "the container still runs");

    let gone = ContainerSandbox::open(Container { image: "stewpot.invalid/none:0".into(), ..container }).unwrap_err();
    assert!(gone.contains("pull stewpot.invalid/none:0"), "{gone}");
}

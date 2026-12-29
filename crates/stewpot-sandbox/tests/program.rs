//! A sandbox program that the user brings (SDK-8). The one that holds is the example of the Python SDK.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use stewpot_core::reach::{By, Network};
use stewpot_core::denied::{ClosedPattern, Denied};
use stewpot_core::sandbox::{run_command, CommandSpec, NetworkAccess, ResourceLimits, Sandbox, SandboxProfile};
use stewpot_protocol::{SandboxNetwork, SandboxOpen, SandboxRequest, SANDBOX_ENV};
use stewpot_sandbox::ProgramSandbox;
use tokio_util::sync::CancellationToken;

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/python/examples/sandbox.py")
}

/// The example, where this system can run it.
fn opened() -> Option<ProgramSandbox> {
    let there = stewpot_sandbox::detect().is_enforcing() && std::process::Command::new("python3").arg("--version").output().is_ok_and(|o| o.status.success());
    if !there {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none(), "{}", stewpot_sandbox::availability_report());
        eprintln!("no sandbox or no Python here; skipping");
        return None;
    }
    Some(ProgramSandbox::open(&example(), false).unwrap())
}

fn sh(script: &str, cwd: &Path) -> CommandSpec {
    CommandSpec { program: "/bin/sh".into(), args: vec!["-c".into(), script.into()], cwd: cwd.into(), env: BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into()), ("MINE".into(), "yes".into())]), stdin: Some(b"from outside".to_vec()) }
}

fn profile(write: &[&Path]) -> SandboxProfile {
    SandboxProfile {
        credentials: None,
        exceptions: vec![],
        refused: None,
        reached: None,
        read_roots: vec![],
        write_roots: write.iter().map(|p| p.to_path_buf()).collect(),
        deny_paths: vec![],
        denied: Denied::default(),
        network: NetworkAccess::None,
        limits: ResourceLimits::default(),
    }
}

fn request(c: &CommandSpec) -> SandboxRequest {
    serde_json::from_str(&c.env[SANDBOX_ENV]).unwrap()
}

#[tokio::test]
async fn a_program_confines_commands() {
    let Some(sb) = opened() else { return };
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::create_dir_all(root.join("ws/shut")).unwrap();
    std::fs::write(root.join("ws/shut/a"), "TOPSECRET").unwrap();
    let mut p = profile(&[&root.join("ws")]);
    p.deny_paths = vec![root.join("ws/shut")];
    let run = sb.wrap(sh("cat; echo $MINE; echo x > ok; cat shut/a; echo x > ../no; exit 7", &root.join("ws")), &p).unwrap();
    let out = run_command(&run, &p.limits, &CancellationToken::new(), None).await.unwrap();
    assert_eq!(out.status, Some(7), "{}", out.output);
    assert!(out.output.starts_with("from outsideyes") && !out.output.contains("TOPSECRET"), "{}", out.output);
    assert!(root.join("ws/ok").exists() && !root.join("no").exists());
}

/// Each of these forgets one thing, and is not used.
#[test]
fn a_program_that_does_not_hold_is_not_used() {
    let Some(_) = opened() else { return };
    let dir = tempfile::tempdir().unwrap();
    let whole = std::fs::read_to_string(example()).unwrap();
    let try_with = |from: &str, to: &str| {
        assert!(whole.contains(from), "{from}");
        let file = dir.path().join("program");
        std::fs::write(&file, whole.replace(from, to)).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        ProgramSandbox::open(&file, false).err().unwrap_or_default()
    };
    let start = "    argv = mac(q, rules)";
    for (from, to, why) in [
        (start, "    rules = [r for r in rules if r[1] != \"closed\"]\n    argv = mac(q, rules)", "can read what is closed"),
        (start, "    rules = [r for r in rules if r[1] != \"read\"]\n    argv = mac(q, rules)", "write to what it may only read"),
        (start, "    rules.insert(0, (os.path.dirname(q[\"cwd\"]), \"write\"))\n    argv = mac(q, rules)", "can write everywhere"),
        (start, "    rules = [r for r in rules if r[1] != \"write\"]\n    argv = mac(q, rules)", "did not write to a folder that it may"),
        (start, "    q[\"network\"] = {\"kind\": \"any\"}\n    argv = mac(q, rules)", "reaches this computer"),
        ("def main() -> None:\n", "def main() -> None:\n    sys.exit(\"no soup today\")\n", "no soup today"),
    ] {
        // That it reaches something is only seen with curl.
        if why == "reaches this computer" && !Path::new("/usr/bin/curl").exists() {
            continue;
        }
        let said = try_with(from, to);
        assert!(said.contains(why), "{why}: {said}");
    }
    let said = |p: &str| ProgramSandbox::open(Path::new(p), false).unwrap_err();
    assert!(said("sandbox.py").contains("give its whole path") && said("/nowhere/at/all").contains("is not a file"));
}

/// What a program is told is plain: the longest path decides, and nothing is listed that a deny rule closes.
#[test]
fn a_program_is_told_what_counts() {
    let Some(sb) = opened() else { return };
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    for d in ["ws/state/mine", "ws/keys"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    for f in ["ws/state/mine/a.key", "ws/keys/b.key", "ws/fixed.lock"] {
        std::fs::write(root.join(f), "x").unwrap();
    }
    let at = |p: &str| root.join(p).display().to_string();
    // One root lies in what is closed.
    let mut p = profile(&[&root.join("ws"), &root.join("ws/state/other")]);
    p.deny_paths = vec![root.join("ws/state"), root.join("ws/given")];
    p.exceptions = vec![(root.join("ws/state/mine"), true), (root.join("elsewhere"), true), (root.join("ws/state/mine/a.key"), true), (root.join("ws/given"), false)];
    p.denied.paths = [("*.key", false), ("*.lock", true)].map(|(g, w)| ClosedPattern { glob: format!("{}/{g}", at("ws")), only_writing: w }).to_vec();
    let c = sb.wrap(sh("true", &root), &p).unwrap();
    assert_eq!((c.args.len(), c.cwd.as_path()), (0, Path::new("/")));
    assert!(!c.env.contains_key("MINE"), "what the command has does not reach the program");
    let q = request(&c);
    assert_eq!((q.version, &q.command[..], q.env["MINE"].as_str(), q.read.as_ref()), (1, &["/bin/sh".to_string(), "-c".into(), "true".into()][..], "yes", None));
    assert_eq!(q.write, [at("ws")]);
    assert_eq!(q.closed, [at("ws/keys/b.key"), at("ws/state"), at("ws/state/mine/a.key")]);
    assert_eq!(q.read_only, [at("ws/fixed.lock")]);
    assert_eq!(q.open, [SandboxOpen { path: at("ws/given"), write: false }, SandboxOpen { path: at("ws/state/mine"), write: true }]);
    assert_eq!(q.network, SandboxNetwork::None);
    p.network = NetworkAccess::Hosts(vec!["good.test".into()]);
    let q = request(&sb.wrap(sh("true", &root), &p).unwrap());
    let SandboxNetwork::Proxy { port } = q.network else { panic!("{q:?}") };
    assert!(q.env["https_proxy"].ends_with(&format!(":{port}")), "{q:?}");
    p.network = NetworkAccess::Any;
    p.read_roots = vec![root.join("ws"), root.join("ws/state/other")];
    let q = request(&sb.wrap(sh("true", &root), &p).unwrap());
    assert_eq!((q.network, q.read), (SandboxNetwork::Any, Some(vec![at("ws")])));
}

#[test]
fn a_program_that_a_command_could_change_runs_nothing() {
    let Some(_) = opened() else { return };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sandbox");
    std::fs::copy(example(), &file).unwrap();
    let sb = ProgramSandbox::open(&file, false).unwrap();
    let mut p = profile(&[dir.path()]);
    let said = |p: &SandboxProfile| sb.wrap(sh("true", Path::new("/")), p).err().map(|e| e.0).unwrap_or_default();
    assert!(said(&p).contains("could be changed by one"), "{}", said(&p));
    p.write_roots.clear();
    assert_eq!(said(&p), "");
    p.exceptions = vec![(file.clone(), true)];
    assert!(said(&p).contains("could be changed by one"));
    p.exceptions.clear();
    // Whom the administrator did not choose cannot be held to the hosts that they allow.
    p.denied.network = Network::default().with(By::Administrator, None, &["evil.test".into()]).unwrap();
    assert!(said(&p).contains("did not choose this sandbox program"));
    assert!(ProgramSandbox::open(&file, true).unwrap().wrap(sh("true", Path::new("/")), &p).is_ok());
    p.denied = Denied::default();
    let long = sb.wrap(sh(&"x".repeat(200_000), Path::new("/")), &p).unwrap_err().0;
    assert!(long.contains("a sandbox program can be given"), "{long}");
}

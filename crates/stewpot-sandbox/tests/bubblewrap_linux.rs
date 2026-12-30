//! Real runs of the Bubblewrap backend through `stewpot_core::sandbox::run_command`.
//!
//! Tests skip when `bwrap` is missing or cannot create namespaces, unless
//! `STEWPOT_REQUIRE_BWRAP` is set (CI and `scripts/linux-test.sh` set it).
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use stewpot_core::sandbox::{
    allowlisted_env, run_command, CommandSpec, ExecOutput, NetworkAccess, ResourceLimits, Sandbox, SandboxProfile,
};
use stewpot_sandbox::BubblewrapSandbox;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

fn profile(write_roots: Vec<PathBuf>, network: NetworkAccess) -> SandboxProfile {
    SandboxProfile {
        fixed: vec![],
        credentials: None,
        exceptions: vec![],
        refused: None,
        reached: None,
        read_roots: vec![],
        write_roots,
        deny_paths: vec![],
        denied: Default::default(),
        network,
        limits: ResourceLimits { wall: Duration::from_secs(30), ..Default::default() },
    }
}

fn spec(program: &str, args: &[&str], cwd: &Path) -> CommandSpec {
    CommandSpec {
        program: program.into(),
        args: args.iter().map(|s| s.to_string()).collect(),
        cwd: cwd.to_path_buf(),
        env: allowlisted_env(&[]),
        stdin: None,
        after_kill: None,
    }
}

async fn run(sb: &BubblewrapSandbox, cmd: CommandSpec, p: &SandboxProfile) -> ExecOutput {
    let wrapped = sb.wrap(cmd, p).expect("wrap");
    run_command(&wrapped, &p.limits, &CancellationToken::new(), None).await.expect("spawn")
}

async fn sandbox() -> Option<BubblewrapSandbox> {
    let problem = match BubblewrapSandbox::detect() {
        None => "bwrap is not installed".to_string(),
        Some(sb) => {
            let out = run(&sb, spec("true", &[], Path::new("/")), &profile(vec![], NetworkAccess::None)).await;
            if out.status == Some(0) {
                return Some(sb);
            }
            format!("bwrap cannot run here: {}", out.output)
        }
    };
    assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none(), "{problem}");
    eprintln!("{problem}; skipping");
    None
}

fn curl() -> Option<&'static str> {
    ["/usr/bin/curl", "/opt/homebrew/bin/curl", "/usr/local/bin/curl"].into_iter().find(|p| Path::new(p).is_file())
}

/// A local HTTP server answering `hello` to every request.
async fn origin() -> u16 {
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello").await;
                let _ = s.shutdown().await;
            });
        }
    });
    port
}

#[tokio::test]
async fn writes_only_inside_write_roots() {
    let ws = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let Some(sb) = sandbox().await else { return };
    let p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);

    let inside = ws.path().join("inside");
    let out = run(&sb, spec("touch", &[inside.to_str().unwrap()], ws.path()), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);
    assert!(inside.exists());

    let outside = other.path().join("outside");
    let out = run(&sb, spec("touch", &[outside.to_str().unwrap()], ws.path()), &p).await;
    assert_ne!(out.status, Some(0));
    assert!(out.output.contains("Read-only file system"), "{}", out.output);
    assert!(!outside.exists());

    // Shell redirection to /dev/null and a nested directory inside the root both work.
    let out = run(&sb, spec("/bin/sh", &["-c", "mkdir -p a/b && echo x > a/b/f && echo y > /dev/null && cat a/b/f"], ws.path()), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);
    assert_eq!(out.output.trim(), "x");
}

#[tokio::test]
async fn write_root_with_quotes_in_its_name() {
    let base = tempfile::tempdir().unwrap();
    let ws = base.path().join(r#"we"ird\ dir"#);
    std::fs::create_dir(&ws).unwrap();
    let Some(sb) = sandbox().await else { return };
    let p = profile(vec![ws.clone()], NetworkAccess::None);
    let f = ws.join("f");
    let out = run(&sb, spec("touch", &[f.to_str().unwrap()], &ws), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);
    let sibling = base.path().join("sibling");
    let out = run(&sb, spec("touch", &[sibling.to_str().unwrap()], &ws), &p).await;
    assert_ne!(out.status, Some(0));
}

#[tokio::test]
async fn deny_path_inside_workspace_is_unreadable_and_unwritable() {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir(ws.path().join("secrets")).unwrap();
    std::fs::write(ws.path().join("secrets/key"), "TOPSECRET").unwrap();
    std::fs::write(ws.path().join(".env"), "TOKEN=abc").unwrap();
    std::fs::write(ws.path().join("public"), "hello").unwrap();
    let Some(sb) = sandbox().await else { return };
    let mut p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    p.deny_paths = vec![ws.path().join("secrets"), ws.path().join(".env")];

    let out = run(&sb, spec("cat", &["public"], ws.path()), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);

    for target in ["secrets/key", ".env"] {
        let out = run(&sb, spec("cat", &[target], ws.path()), &p).await;
        assert_ne!(out.status, Some(0), "{target} was readable");
        assert!(!out.output.contains("TOPSECRET") && !out.output.contains("TOKEN"), "{}", out.output);
    }
    let out = run(&sb, spec("/bin/sh", &["-c", "echo pwned > .env"], ws.path()), &p).await;
    assert_ne!(out.status, Some(0));
    assert_eq!(std::fs::read_to_string(ws.path().join(".env")).unwrap(), "TOKEN=abc");
    let out = run(&sb, spec("ls", &["secrets"], ws.path()), &p).await;
    // A denied directory looks empty.
    assert_eq!(out.output.trim(), "");
    // A hard link or a symlink does not give a second name that escapes the rule.
    let out = run(&sb, spec("/bin/sh", &["-c", "ln .env hl; cat hl; ln -s secrets/key sl; cat sl"], ws.path()), &p).await;
    assert!(!out.output.contains("TOPSECRET") && !out.output.contains("TOKEN"), "{}", out.output);
}

#[tokio::test]
async fn deny_path_cannot_be_moved_out_from_under_the_rule() {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(ws.path().join("conf/creds")).unwrap();
    std::fs::write(ws.path().join("conf/creds/key"), "TOPSECRET").unwrap();
    let Some(sb) = sandbox().await else { return };
    let mut p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    p.deny_paths = vec![ws.path().join("conf/creds")];
    let out = run(&sb, spec("/bin/sh", &["-c", "mv conf moved; cat moved/creds/key"], ws.path()), &p).await;
    assert!(!out.output.contains("TOPSECRET"), "{}", out.output);
    assert!(ws.path().join("conf/creds/key").exists());
    // Nor does a later command, with fresh mounts, find the secret under a new name.
    let out = run(&sb, spec("/bin/sh", &["-c", "cat moved/creds/key"], ws.path()), &p).await;
    assert!(!out.output.contains("TOPSECRET"), "{}", out.output);
    // The directory around the denied path stays writable.
    let out = run(&sb, spec("/bin/sh", &["-c", "echo ok > conf/other && cat conf/other"], ws.path()), &p).await;
    assert_eq!(out.output.trim(), "ok");
}

#[tokio::test]
async fn nested_deny_paths_still_start() {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir(ws.path().join("secrets")).unwrap();
    std::fs::write(ws.path().join("secrets/key"), "TOPSECRET").unwrap();
    let Some(sb) = sandbox().await else { return };
    let mut p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    p.deny_paths = vec![ws.path().join("secrets"), ws.path().join("secrets/key")];
    let out = run(&sb, spec("/bin/sh", &["-c", "cat secrets/key; echo started"], ws.path()), &p).await;
    assert!(out.output.contains("started"), "{}", out.output);
    assert!(!out.output.contains("TOPSECRET"), "{}", out.output);
}

#[tokio::test]
async fn whole_file_system_is_readable_when_read_roots_is_empty() {
    let ws = tempfile::tempdir().unwrap();
    let Some(sb) = sandbox().await else { return };
    let p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    let out = run(&sb, spec("cat", &["/etc/hosts"], ws.path()), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);
    assert!(out.output.contains("localhost"));
}

#[tokio::test]
async fn read_roots_limit_reads() {
    let ws = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("mine"), "MINE").unwrap();
    std::fs::write(other.path().join("theirs"), "THEIRS").unwrap();
    let Some(sb) = sandbox().await else { return };
    let mut p = profile(vec![], NetworkAccess::None);
    p.read_roots = vec![ws.path().to_path_buf()];
    let out = run(&sb, spec("cat", &["mine"], ws.path()), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);
    assert!(out.output.contains("MINE"));
    let theirs = other.path().join("theirs");
    let out = run(&sb, spec("cat", &[theirs.to_str().unwrap()], ws.path()), &p).await;
    assert_ne!(out.status, Some(0));
    assert!(!out.output.contains("THEIRS"));
}

/// The environment comes from whoever wrote the server. It must not reach the programs that build the
/// sandbox, which run outside it: `LD_PRELOAD` would run code in them.
#[tokio::test]
async fn the_environment_cannot_load_code_outside_the_sandbox() {
    let ws = tempfile::tempdir().unwrap();
    let Some(sb) = sandbox().await else { return };
    for network in [NetworkAccess::None, NetworkAccess::Hosts(vec!["a.test".into()]), NetworkAccess::Any] {
        let mut cmd = spec("sh", &["-c", "echo inside=$LD_AUDIT,$LD_LIBRARY_PATH,$KEPT"], ws.path());
        for (k, v) in [("LD_PRELOAD", "/nowhere/evil.so"), ("LD_AUDIT", "/nowhere/audit.so"), ("LD_LIBRARY_PATH", "/x"), ("BASH_ENV", "/x"), ("BASH_FUNC_exec%%", "() { :; }"), ("KEPT", "yes")] {
            cmd.env.insert(k.into(), v.into());
        }
        let wrapped = sb.wrap(cmd.clone(), &profile(vec![], network.clone())).unwrap();
        let bad: Vec<_> = wrapped.env.keys().filter(|k| k.starts_with("LD_") || k.starts_with("BASH_")).collect();
        assert!(bad.is_empty(), "{network:?}: {bad:?}");
        // The program itself still gets them.
        let out = run(&sb, cmd, &profile(vec![], network)).await;
        assert!(out.output.contains("inside=/nowhere/audit.so,/x,yes"), "{}", out.output);
    }
}

/// Something open inside a denied folder, with something denied inside that.
#[tokio::test]
async fn exceptions_open_only_their_own_place() {
    let ws = tempfile::tempdir().unwrap();
    let Some(sb) = sandbox().await else { return };
    for d in ["closed/open/shut", "closed/read"] {
        std::fs::create_dir_all(ws.path().join(d)).unwrap();
    }
    for f in ["closed/f", "closed/open/f", "closed/open/shut/f", "closed/read/f"] {
        std::fs::write(ws.path().join(f), f).unwrap();
    }
    let at = |f: &str| ws.path().join(f);
    let mut p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    p.deny_paths = vec![at("closed"), at("closed/open/shut")];
    p.exceptions = vec![(at("closed/open"), true), (at("closed/read"), false)];
    for (script, ok) in [
        ("cat closed/f", false),
        ("cat closed/open/shut/f", false),
        ("cat closed/open/f && echo x > closed/open/new", true),
        ("cat closed/read/f", true),
        ("echo x > closed/read/f", false),
        ("echo x > closed/new", false),
        ("mv closed elsewhere", false),
        ("mv closed/open/shut closed/open/other && cat closed/open/other/f", false),
        ("mkdir closed/open2", false),
    ] {
        let out = run(&sb, spec("sh", &["-c", script], ws.path()), &p).await;
        assert_eq!(out.status == Some(0), ok, "{script}: {}", out.output);
    }
}

#[tokio::test]
async fn no_network_blocks_curl() {
    let Some(curl) = curl() else {
        eprintln!("curl not installed; skipping");
        return;
    };
    let ws = tempfile::tempdir().unwrap();
    let Some(sb) = sandbox().await else { return };
    let p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    let out = run(&sb, spec(curl, &["-sS", "--max-time", "5", "http://example.com"], ws.path()), &p).await;
    assert_ne!(out.status, Some(0), "{}", out.output);
    assert!(!out.output.contains("Example Domain"));

    // Loopback is network too.
    let port = origin().await;
    let url = format!("http://127.0.0.1:{port}/");
    let out = run(&sb, spec(curl, &["-sS", "--max-time", "5", &url], ws.path()), &p).await;
    assert_ne!(out.status, Some(0), "{}", out.output);
    assert!(!out.output.contains("hello"));
}

#[tokio::test]
async fn any_network_allows_curl_to_a_local_server() {
    let Some(curl) = curl() else {
        eprintln!("curl not installed; skipping");
        return;
    };
    let ws = tempfile::tempdir().unwrap();
    let port = origin().await;
    let Some(sb) = sandbox().await else { return };
    let p = profile(vec![ws.path().to_path_buf()], NetworkAccess::Any);
    let url = format!("http://127.0.0.1:{port}/");
    let out = run(&sb, spec(curl, &["-sS", "--max-time", "5", &url], ws.path()), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);
    assert_eq!(out.output, "hello");
}

#[tokio::test]
async fn hosts_network_goes_only_through_the_filtering_proxy() {
    let Some(curl) = curl() else {
        eprintln!("curl not installed; skipping");
        return;
    };
    let ws = tempfile::tempdir().unwrap();
    let port = origin().await;
    let Some(sb) = sandbox().await else { return };
    let p = profile(vec![ws.path().to_path_buf()], NetworkAccess::Hosts(vec!["localhost".into()]));

    // Allowed host, through the proxy from the environment.
    let url = format!("http://localhost:{port}/");
    let out = run(&sb, spec(curl, &["-sS", "--max-time", "5", &url], ws.path()), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);
    assert_eq!(out.output, "hello");

    // Same server under a name that is not allowlisted: the proxy refuses it.
    let url = format!("http://127.0.0.1:{port}/");
    let out = run(&sb, spec(curl, &["-sS", "--fail", "--max-time", "5", &url], ws.path()), &p).await;
    assert_ne!(out.status, Some(0), "{}", out.output);
    assert!(out.output.contains("403"), "{}", out.output);
    // Bypassing the proxy reaches nothing, neither the host's loopback nor the outside.
    for url in [format!("http://localhost:{port}/"), format!("http://127.0.0.1:{port}/"), "http://1.1.1.1/".into()] {
        let out = run(&sb, spec(curl, &["-sS", "--noproxy", "*", "--max-time", "5", &url], ws.path()), &p).await;
        assert_ne!(out.status, Some(0), "{url}: {}", out.output);
        assert!(!out.output.contains("hello"));
    }
}

#[tokio::test]
async fn hosts_network_keeps_the_file_system_limits() {
    let ws = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join(".env"), "TOKEN=abc").unwrap();
    let Some(sb) = sandbox().await else { return };
    let mut p = profile(vec![ws.path().to_path_buf()], NetworkAccess::Hosts(vec!["localhost".into()]));
    p.deny_paths = vec![ws.path().join(".env")];
    let outside = other.path().join("outside");
    let script = format!("cat .env; touch {}; touch inside", outside.display());
    let out = run(&sb, spec("/bin/sh", &["-c", &script], ws.path()), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);
    assert!(ws.path().join("inside").exists());
    assert!(!outside.exists());
    assert!(!out.output.contains("TOKEN"));
}

#[tokio::test]
async fn timeout_still_kills_a_sandboxed_sleep() {
    let ws = tempfile::tempdir().unwrap();
    let Some(sb) = sandbox().await else { return };
    let mut p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    p.limits.wall = Duration::from_millis(500);
    let start = Instant::now();
    let out = run(&sb, spec("/bin/sh", &["-c", "(sleep 2; touch orphan) & sleep 30; echo never"], ws.path()), &p).await;
    assert!(out.timed_out);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(!out.output.contains("never"));
    // The background child died with the PID namespace.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!ws.path().join("orphan").exists());
}

#[tokio::test]
async fn common_tools_run_under_the_profile() {
    let ws = tempfile::tempdir().unwrap();
    let Some(sb) = sandbox().await else { return };
    let p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    let script = "set -e; id -un >/dev/null; date >/dev/null; ls / >/dev/null; \
                  printf 'b\\na\\n' | sort | head -1; git --version >/dev/null 2>&1 || true; \
                  python3 -c 'print(1)' >/dev/null 2>&1 || true";
    let out = run(&sb, spec("/bin/sh", &["-c", script], ws.path()), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);
    assert_eq!(out.output.trim(), "a");
}

#[tokio::test]
async fn unix_sockets_are_out_of_reach_without_full_network() {
    let ws = tempfile::tempdir().unwrap();
    let path = ws.path().join("daemon.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let _ = s.write_all(b"REACHED").await;
        }
    });
    let Some(sb) = sandbox().await else { return };
    let connect = "import socket\ns = socket.socket(socket.AF_UNIX)\ns.connect('daemon.sock')\nprint(s.recv(9))";
    for (network, reachable) in [
        (NetworkAccess::None, false),
        (NetworkAccess::Hosts(vec!["localhost".into()]), false),
        (NetworkAccess::Any, true),
    ] {
        let p = profile(vec![ws.path().to_path_buf()], network);
        let out = run(&sb, spec("python3", &["-c", connect], ws.path()), &p).await;
        assert_eq!(out.output.contains("REACHED"), reachable, "{:?}: {}", p.network, out.output);
        assert!(reachable || out.output.contains("PermissionError"), "{}", out.output);
    }
    // Pairs within the command still work; io_uring, which could open sockets unseen, does not.
    let script = "import socket, ctypes, os\na, b = socket.socketpair()\na.send(b'hi')\nprint(b.recv(2))\n\
                  libc = ctypes.CDLL(None, use_errno=True)\n\
                  print(libc.syscall(425, 1, None), os.strerror(ctypes.get_errno()))";
    let p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    let out = run(&sb, spec("python3", &["-c", script], ws.path()), &p).await;
    assert!(out.output.contains("b'hi'"), "{}", out.output);
    assert!(out.output.contains("-1 Function not implemented"), "{}", out.output);
    // A pair for datagrams could send to an address too.
    let log = ws.path().join("log.sock");
    let log = std::os::unix::net::UnixDatagram::bind(&log).unwrap();
    log.set_nonblocking(true).unwrap();
    let script = "import socket\nfor k in (socket.SOCK_DGRAM, socket.SOCK_RAW):\n  try:\n    socket.socketpair(socket.AF_UNIX, k)[0].sendto(b'x', 'log.sock')\n    print('SENT')\n  except PermissionError: print('refused')";
    let out = run(&sb, spec("python3", &["-c", script], ws.path()), &p).await;
    assert_eq!(out.output.matches("refused").count(), 2, "{}", out.output);
    assert!(log.recv(&mut [0; 4]).is_err());
}

/// The limits count what runs inside the sandbox.
#[tokio::test]
async fn a_sandboxed_command_over_its_limits_is_ended() {
    let Some(sb) = sandbox().await else { return };
    let ws = tempfile::tempdir().unwrap();
    let mut p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    p.limits.memory_bytes = Some(50 << 20);
    let hold = "import os, time; os.setsid(); b = b'x' * (60 << 20); time.sleep(15)";
    let memory = spec("/bin/sh", &["-c", &format!("python3 -c \"{hold}\" & wait")], ws.path());
    let started = Instant::now();
    let out = run(&sb, memory, &p).await;
    assert_eq!(out.over, Some(stewpot_core::limits::Over::Memory(50 << 20)), "{out:?}");
    p.limits = ResourceLimits { processes: Some(6), wall: Duration::from_secs(30), ..Default::default() };
    let many = spec("/bin/sh", &["-c", "for i in 1 2 3 4 5 6 7 8; do sleep 15 & done; wait"], ws.path());
    let out = run(&sb, many, &p).await;
    assert_eq!(out.over, Some(stewpot_core::limits::Over::Processes(6)), "{out:?}");
    assert!(started.elapsed() < Duration::from_secs(12), "nothing is left that keeps the output open");
}

/// What marks a session as having read untrusted content (SEC-5): the hosts one command reached, and
/// not those it was refused, nor those of another command at the same time.
#[tokio::test]
async fn each_command_says_which_hosts_it_reached() {
    let Some(curl) = curl() else {
        eprintln!("curl not installed; skipping");
        return;
    };
    let ws = tempfile::tempdir().unwrap();
    let port = origin().await;
    let Some(sb) = sandbox().await else { return };
    let with = || {
        let mut p = profile(vec![ws.path().to_path_buf()], NetworkAccess::Hosts(vec!["localhost".into()]));
        p.reached = Some(Default::default());
        p
    };
    let (good, bad, none) = (with(), with(), with());
    let to = |host: &str| spec(curl, &["-sS", "--fail", "--max-time", "5", &format!("http://{host}:{port}/")], ws.path());
    let (a, b, c) = tokio::join!(run(&sb, to("localhost"), &good), run(&sb, to("127.0.0.1"), &bad), run(&sb, spec("/bin/sh", &["-c", "echo hi"], ws.path()), &none));
    assert_eq!(a.output, "hello");
    assert!(b.output.contains("403"), "{}", b.output);
    assert_eq!(c.status, Some(0), "{}", c.output);
    let hosts = |p: &SandboxProfile| p.reached.as_ref().unwrap().hosts();
    assert_eq!((hosts(&good), hosts(&bad), hosts(&none)), (vec!["localhost".to_string()], vec![], vec![]));
    // Once released, its proxy is gone.
    good.reached.as_ref().unwrap().release();
}

#[tokio::test]
async fn what_is_closed_in_an_exception_cannot_be_moved_away() {
    let Some(sb) = sandbox().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let at = |p: &str| dir.path().join(p);
    std::fs::create_dir_all(at("closed/tool/prod")).unwrap();
    std::fs::write(at("closed/tool/prod/key"), "KEY").unwrap();
    let mut p = profile(vec![], NetworkAccess::None);
    p.deny_paths = vec![at("closed"), at("closed/tool/prod/key")];
    p.exceptions = vec![(at("closed/tool"), true)];
    let o = run(&sb, spec("sh", &["-c", "mv closed/tool/prod closed/tool/p2; echo x > closed/tool/prod/new"], dir.path()), &p).await;
    assert!(at("closed/tool/prod/key").exists() && at("closed/tool/prod/new").exists(), "{o:?}");
}

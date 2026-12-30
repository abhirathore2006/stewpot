//! Real runs of the Seatbelt backend through `stewpot_core::sandbox::run_command`.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use stewpot_core::sandbox::{
    allowlisted_env, run_command, CommandSpec, ExecOutput, NetworkAccess, ResourceLimits, Sandbox, SandboxProfile,
};
use stewpot_sandbox::SeatbeltSandbox;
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

async fn run(sb: &SeatbeltSandbox, cmd: CommandSpec, p: &SandboxProfile) -> ExecOutput {
    let wrapped = sb.wrap(cmd, p).expect("wrap");
    run_command(&wrapped, &p.limits, &CancellationToken::new(), None).await.expect("spawn")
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
    let sb = SeatbeltSandbox::new();
    let p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);

    let inside = ws.path().join("inside");
    let out = run(&sb, spec("touch", &[inside.to_str().unwrap()], ws.path()), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);
    assert!(inside.exists());

    let outside = other.path().join("outside");
    let out = run(&sb, spec("touch", &[outside.to_str().unwrap()], ws.path()), &p).await;
    assert_ne!(out.status, Some(0));
    assert!(out.output.contains("Operation not permitted"), "{}", out.output);
    assert!(!outside.exists());

    // Shell redirection to /dev/null and a nested directory inside the root both work.
    let out = run(&sb, spec("/bin/sh", &["-c", "mkdir -p a/b && echo x > a/b/f && echo y > /dev/null && cat a/b/f"], ws.path()), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);
    assert_eq!(out.output.trim(), "x");
}

/// The next command that gets the folder would else get what a link in its place leads to.
#[tokio::test]
async fn what_may_be_written_cannot_be_moved_away() {
    let dir = tempfile::tempdir().unwrap();
    let at = |p: &str| dir.path().canonicalize().unwrap().join(p);
    std::fs::create_dir_all(at("outer/between/inner")).unwrap();
    std::fs::write(at("one.txt"), "old").unwrap();
    let sb = SeatbeltSandbox::new();
    let mut p = profile(vec![at("outer"), at("outer/between/inner"), at("one.txt")], NetworkAccess::None);
    // A folder that is open inside one that is denied, as a plugin's own is.
    std::fs::create_dir_all(at("state/own")).unwrap();
    p.deny_paths = vec![at("state")];
    p.exceptions = vec![(at("state/own"), true)];
    p.write_roots.push(at("state/own"));
    for f in ["outer", "outer/between", "outer/between/inner", "one.txt", "state/own"] {
        let to = at("outer/moved");
        let o = run(&sb, spec("/bin/mv", &[at(f).to_str().unwrap(), to.to_str().unwrap()], dir.path()), &p).await;
        assert!(o.status != Some(0) && at(f).exists() && !to.exists(), "{f}: {o:?}");
        let o = run(&sb, spec("/bin/ln", &["-sfh", "/etc", at(f).to_str().unwrap()], dir.path()), &p).await;
        assert!(!at(f).is_symlink(), "{f}: {o:?}");
    }
    // One that is not there yet can be made as a folder or file, and not as a link, nor can a link be moved there.
    p.write_roots.extend([at("later/deep"), at("outer/new/deep"), at("made")]);
    std::fs::create_dir(at("later")).unwrap();
    for f in ["later/deep", "outer/new/deep", "made"] {
        let o = run(&sb, spec("/bin/ln", &["-s", "/etc", at(f).to_str().unwrap()], dir.path()), &p).await;
        assert!(o.status != Some(0) && !at(f).is_symlink(), "{f}: {o:?}");
        let work = format!("ln -s /etc outer/ready && mv outer/ready '{}'; rm -f outer/ready", at(f).display());
        let o = run(&sb, spec("/bin/sh", &["-c", &work], &at("")), &p).await;
        assert!(!at(f).is_symlink(), "{f}: {o:?}");
    }
    let o = run(&sb, spec("/bin/mkdir", &[at("later/deep").to_str().unwrap(), at("made").to_str().unwrap()], &at("")), &p).await;
    assert!(o.status == Some(0), "{o:?}");
    // Nor can a folder with a link in it be moved to where one above the place is missing.
    let far = tempfile::tempdir().unwrap();
    std::fs::write(at("outer/plain"), "").unwrap();
    p.write_roots.extend([at("outer/late/deep"), at("outer/plain/x/y"), at("first"), at("first/late/deep")]);
    let work = format!("mkdir outer/t && ln -s '{}' outer/t/deep && mv outer/t outer/late", far.path().display());
    run(&sb, spec("/bin/sh", &["-c", &work], &at("")), &p).await;
    assert!(!at("outer/late/deep").is_symlink() && at("outer/late").is_dir());
    run(&sb, spec("/bin/sh", &["-c", "echo x > outer/late/deep/file"], &at("")), &p).await;
    assert!(!far.path().join("file").exists());
    // Also where the outer place is missing too.
    std::fs::remove_dir_all(at("first")).unwrap();
    let work = format!("mkdir -p first/t && ln -s '{}' first/t/deep && mv first/t first/late", far.path().display());
    run(&sb, spec("/bin/sh", &["-c", &work], &at("")), &p).await;
    assert!(!at("first/late/deep").is_symlink() && at("first/late").is_dir());
    // What is closed inside such a place cannot be moved out from under its rule either.
    std::fs::create_dir_all(at("state/own/prod")).unwrap();
    std::fs::write(at("state/own/prod/key"), "KEY").unwrap();
    p.deny_paths.push(at("state/own/prod/key"));
    let o = run(&sb, spec("/bin/sh", &["-c", "mv state/own/prod state/own/p2; cat state/own/p2/key state/own/prod/key"], &at("")), &p).await;
    assert!(at("state/own/prod/key").exists() && !o.output.contains("KEY"), "{o:?}");
    // The same with a pattern, in a place that is only open as an exception.
    let mut q = profile(vec![at("w")], NetworkAccess::None);
    std::fs::create_dir_all(at("closed/tool/prod")).unwrap();
    std::fs::create_dir_all(at("w")).unwrap();
    std::fs::write(at("closed/tool/prod/key"), "KEY").unwrap();
    q.deny_paths = vec![at("closed")];
    q.exceptions = vec![(at("closed/tool"), true)];
    q.denied.paths = vec![stewpot_core::denied::ClosedPattern { glob: format!("{}/closed/tool/prod/*", at("").canonicalize().unwrap().display()), only_writing: false }];
    let o = run(&sb, spec("/bin/sh", &["-c", "mv closed/tool/prod closed/tool/p2; cat closed/tool/p2/key"], &at("")), &q).await;
    assert!(at("closed/tool/prod/key").exists() && !o.output.contains("KEY"), "{o:?}");
    // Everything in them can still come and go.
    let work = "echo new > one.txt && mkdir outer/a && mv outer/a outer/between/b && rmdir outer/between/b && touch outer/between/inner/x state/own/y && mv state/own/y state/own/z";
    let o = run(&sb, spec("/bin/sh", &["-c", work], &at("")), &p).await;
    assert!(o.status == Some(0) && std::fs::read_to_string(at("one.txt")).unwrap() == "new\n", "{o:?}");
}

#[tokio::test]
async fn write_root_with_quotes_in_its_name() {
    let base = tempfile::tempdir().unwrap();
    let ws = base.path().join(r#"we"ird\ dir"#);
    std::fs::create_dir(&ws).unwrap();
    let sb = SeatbeltSandbox::new();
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
    let sb = SeatbeltSandbox::new();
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
    assert_ne!(out.status, Some(0));
    // A hard link or a symlink does not give a second name that escapes the rule.
    let out = run(&sb, spec("/bin/sh", &["-c", "ln .env hl; cat hl; ln -s secrets/key sl; cat sl"], ws.path()), &p).await;
    assert!(!out.output.contains("TOPSECRET") && !out.output.contains("TOKEN"), "{}", out.output);
}

#[tokio::test]
async fn deny_path_cannot_be_moved_out_from_under_the_rule() {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(ws.path().join("conf/creds")).unwrap();
    std::fs::write(ws.path().join("conf/creds/key"), "TOPSECRET").unwrap();
    let sb = SeatbeltSandbox::new();
    let mut p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    p.deny_paths = vec![ws.path().join("conf/creds")];
    let out = run(&sb, spec("/bin/sh", &["-c", "mv conf moved; cat moved/creds/key"], ws.path()), &p).await;
    assert!(!out.output.contains("TOPSECRET"), "{}", out.output);
    assert!(ws.path().join("conf/creds/key").exists());
}

#[tokio::test]
async fn whole_file_system_is_readable_when_read_roots_is_empty() {
    let ws = tempfile::tempdir().unwrap();
    let sb = SeatbeltSandbox::new();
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
    let sb = SeatbeltSandbox::new();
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

/// Something open inside a denied folder, with something denied inside that.
#[tokio::test]
async fn exceptions_open_only_their_own_place() {
    let ws = tempfile::tempdir().unwrap();
    let sb = SeatbeltSandbox::new();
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
    let sb = SeatbeltSandbox::new();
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
    let sb = SeatbeltSandbox::new();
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
    let sb = SeatbeltSandbox::new();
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

    // Bypassing the proxy is blocked by the sandbox, even for the allowed host.
    let url = format!("http://localhost:{port}/");
    let out = run(&sb, spec(curl, &["-sS", "--noproxy", "*", "--max-time", "5", &url], ws.path()), &p).await;
    assert_ne!(out.status, Some(0), "{}", out.output);
    assert!(!out.output.contains("hello"));
}

#[tokio::test]
async fn timeout_still_kills_a_sandboxed_sleep() {
    let ws = tempfile::tempdir().unwrap();
    let sb = SeatbeltSandbox::new();
    let mut p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    p.limits.wall = Duration::from_millis(500);
    let start = Instant::now();
    let out = run(&sb, spec("/bin/sh", &["-c", "sleep 30 & sleep 30; echo never"], ws.path()), &p).await;
    assert!(out.timed_out);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(!out.output.contains("never"));
}

#[tokio::test]
async fn common_tools_run_under_the_profile() {
    let ws = tempfile::tempdir().unwrap();
    let sb = SeatbeltSandbox::new();
    let p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
    let script = "set -e; id -un >/dev/null; date >/dev/null; ls / >/dev/null; \
                  printf 'b\\na\\n' | sort | head -1; git --version >/dev/null 2>&1 || true; \
                  python3 -c 'print(1)' >/dev/null 2>&1 || true";
    let out = run(&sb, spec("/bin/sh", &["-c", script], ws.path()), &p).await;
    assert_eq!(out.status, Some(0), "{}", out.output);
    assert_eq!(out.output.trim(), "a");
}

extern "C" {
    fn sysctl(name: *const i32, len: u32, old: *mut u8, old_len: *mut usize, new: *const u8, new_len: usize) -> i32;
}

/// Not a test of its own: the other half of `other_programs_environment_stays_out_of_reach`, which
/// starts this program again as the victim or as the thief.
#[test]
fn helper_process() {
    match std::env::var("STEWPOT_TEST_ROLE").as_deref() {
        Ok("victim") => {
            println!("ready");
            std::thread::sleep(Duration::from_secs(60));
        }
        Ok("thief") => {
            let pid: i32 = std::env::var("STEWPOT_TEST_PID").unwrap().parse().unwrap();
            // KERN_PROCARGS2 and the older KERN_PROCARGS.
            for call in [49, 38] {
                let mut buf = vec![0u8; 1 << 20];
                let mut len = buf.len();
                // SAFETY: the pointers and lengths describe live buffers of this function.
                let r = unsafe { sysctl([1, call, pid].as_ptr(), 3, buf.as_mut_ptr(), &mut len, std::ptr::null(), 0) };
                let seen = r == 0 && buf[..len].windows(17).any(|w| w == b"made-up-value-123");
                println!("call {call}: {}", if seen { "STOLEN" } else { "nothing" });
            }
        }
        _ => {}
    }
}

#[tokio::test]
async fn other_programs_environment_stays_out_of_reach() {
    use std::io::BufRead;
    let me = std::env::current_exe().unwrap();
    let args = ["--exact", "helper_process", "--nocapture"];
    let mut victim = std::process::Command::new(&me)
        .args(args)
        .env("STEWPOT_TEST_ROLE", "victim")
        .env("MADE_UP_KEY", "made-up-value-123")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = std::io::BufReader::new(victim.stdout.take().unwrap()).lines();
    assert!(lines.any(|l| l.unwrap().contains("ready")));
    let pid = victim.id().to_string();
    let thief = [("STEWPOT_TEST_ROLE", "thief"), ("STEWPOT_TEST_PID", pid.as_str())];

    let outside = std::process::Command::new(&me).args(args).envs(thief).output().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let mut results = vec![];
    for net in [NetworkAccess::None, NetworkAccess::Any] {
        let mut cmd = spec(me.to_str().unwrap(), &args, ws.path());
        cmd.env.extend(thief.map(|(k, v)| (k.to_string(), v.to_string())));
        results.push(run(&SeatbeltSandbox::new(), cmd, &profile(vec![ws.path().into()], net)).await);
    }
    victim.kill().unwrap();
    victim.wait().unwrap();

    assert!(String::from_utf8_lossy(&outside.stdout).contains("STOLEN"), "the test can see a leak: {outside:?}");
    for r in results {
        let text = format!("{r:?}");
        assert!(text.contains("call 49: nothing") && text.contains("call 38: nothing"), "{text}");
    }
}

/// The limits count what runs inside the sandbox.
/// A command could type into the user's terminal, or read what is typed there (SBX-1). It can use one that it makes.
#[tokio::test]
async fn only_its_own_terminals_are_open_to_a_command() {
    use std::io::{BufRead, BufReader};
    let mut other = std::process::Command::new("python3")
        .args(["-c", "import os, sys; m, s = os.openpty(); print(os.ttyname(s), flush=True); sys.stdin.read()"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut name = String::new();
    BufReader::new(other.stdout.take().unwrap()).read_line(&mut name).unwrap();
    assert!(name.starts_with("/dev/ttys"), "{name}");
    let script = "
import os, pty, sys
for how in (os.O_RDONLY, os.O_WRONLY, os.O_RDWR):
    try:
        os.open(sys.argv[1], how | os.O_NOCTTY)
        print('OPEN', how)
    except OSError as e:
        print('closed', how)
sys.stdout.flush()
pty.spawn(['/bin/sh', '-c', 'test -t 0 && echo mine; echo by name > /dev/tty; echo again > $(tty); stty size > /dev/null && echo sized'])
";
    let ws = tempfile::tempdir().unwrap();
    for read_roots in [vec![], vec![ws.path().to_path_buf(), "/Library".into(), "/opt".into(), "/Applications".into()]] {
        let mut p = profile(vec![ws.path().to_path_buf()], NetworkAccess::None);
        p.read_roots = read_roots;
        let out = run(&SeatbeltSandbox::new(), spec("python3", &["-c", script, name.trim()], ws.path()), &p).await.output;
        assert!(out.matches("closed").count() == 3 && !out.contains("OPEN"), "{out}");
        assert!(["mine", "by name", "again", "sized"].iter().all(|w| out.contains(w)), "{out}");
    }
    drop(other.stdin.take());
    other.wait().unwrap();
}

#[tokio::test]
async fn a_sandboxed_command_over_its_limits_is_ended() {
    let sb = SeatbeltSandbox::new();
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
    let sb = SeatbeltSandbox::new();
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

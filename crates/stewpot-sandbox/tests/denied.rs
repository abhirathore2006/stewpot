//! Deny rules with patterns and hosts (POL-5) against the real sandbox of this system. A command
//! tries to get around them.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use stewpot_core::denied::{ClosedPattern, Denied};
use stewpot_core::policy::HostPattern;
use stewpot_core::sandbox::{allowlisted_env, run_command, CommandSpec, ExecOutput, NetworkAccess, ResourceLimits, Sandbox, SandboxProfile};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

fn sh(script: &str, cwd: &Path) -> CommandSpec {
    CommandSpec { program: "/bin/sh".into(), args: vec!["-c".into(), script.into()], cwd: cwd.into(), env: allowlisted_env(&[]), stdin: None, after_kill: None }
}

#[cfg(target_os = "macos")]
async fn sandbox() -> Option<Arc<dyn Sandbox>> {
    Some(Arc::new(stewpot_sandbox::SeatbeltSandbox::new()))
}

#[cfg(target_os = "linux")]
async fn sandbox() -> Option<Arc<dyn Sandbox>> {
    let problem = match stewpot_sandbox::BubblewrapSandbox::detect() {
        None => "bwrap is not installed".to_string(),
        Some(sb) => {
            let out = run_command(&sb.wrap(sh("true", Path::new("/")), &profile(&[], &[])).unwrap(), &ResourceLimits::default(), &CancellationToken::new(), None).await.unwrap();
            if out.status == Some(0) {
                return Some(Arc::new(sb));
            }
            format!("bwrap cannot run here: {}", out.output)
        }
    };
    assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none(), "{problem}");
    eprintln!("{problem}; skipping");
    None
}

fn profile(write: &[&Path], globs: &[(String, bool)]) -> SandboxProfile {
    SandboxProfile {
        fixed: vec![],
        credentials: None,
        exceptions: vec![],
        refused: None,
        reached: None,
        read_roots: vec![],
        write_roots: write.iter().map(|p| p.to_path_buf()).collect(),
        deny_paths: vec![],
        denied: Denied { paths: globs.iter().map(|(g, w)| ClosedPattern { glob: g.clone(), only_writing: *w }).collect(), hosts: vec![], ..Default::default() },
        network: NetworkAccess::None,
        limits: ResourceLimits { wall: Duration::from_secs(30), ..Default::default() },
    }
}

struct Place {
    sb: Arc<dyn Sandbox>,
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Place {
    /// Folders `ws` and `scratch`, and in `ws` files with a text that must not come out.
    async fn new(closed: &[&str]) -> Option<Self> {
        let sb = sandbox().await?;
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for d in ["scratch", "ws"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in closed.iter().map(|f| root.join("ws").join(f)) {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "TOPSECRET").unwrap();
        }
        std::fs::write(root.join("ws/open.txt"), "hello").unwrap();
        Some(Place { sb, _dir: dir, root })
    }

    fn glob(&self, g: &str) -> String {
        format!("{}/{g}", self.root.display())
    }

    fn profile(&self, globs: &[(&str, bool)]) -> SandboxProfile {
        let globs: Vec<_> = globs.iter().map(|(g, w)| (self.glob(g), *w)).collect();
        profile(&[&self.root.join("ws"), &self.root.join("scratch")], &globs)
    }

    async fn run(&self, p: &SandboxProfile, script: &str) -> ExecOutput {
        let cmd = self.sb.wrap(sh(script, &self.root.join("ws")), p).expect("wrap");
        run_command(&cmd, &p.limits, &CancellationToken::new(), None).await.expect("spawn")
    }
}

#[tokio::test]
async fn a_pattern_closes_files_in_commands_and_no_trick_opens_them() {
    let closed = [".env", "sub/deep/prod.env", "keys/one.pem", "vault.d/inside/file", "odd (1)+[a]{2}^$|.env"];
    let Some(at) = Place::new(&closed).await else { return };
    let p = at.profile(&[("ws/*.env", false), ("ws/key?/*.pem", false), ("ws/*.d", false)]);
    let out = at.run(&p, "cat open.txt && echo new > made.txt && cat made.txt && mkdir -p a/b && mv a c && rmdir c/b").await;
    assert_eq!((out.status, out.output.as_str()), (Some(0), "hellonew\n"), "the rest works as before");

    for f in closed {
        let out = at.run(&p, &format!("cat 'ws/../{f}' '{f}'; cp '{f}' copy; cat copy; dd if='{f}'")).await;
        assert!(!out.output.contains("TOPSECRET"), "{f}: {}", out.output);
    }
    let tricks = [
        "ln -s .env soft; cat soft",
        "ln .env hard; cat hard",
        "mv .env moved; cat moved",
        "mv sub elsewhere; cat elsewhere/deep/prod.env",
        "mv sub/deep ../scratch/deep; cat ../scratch/deep/prod.env",
        "mv keys other; cat other/one.pem",
        "mv vault.d vault; cat vault/inside/file",
        "cd vault.d/inside; cat file; cat ./file",
        "cd sub && ln -s deep d && cat d/prod.env",
        "cat .env > ../scratch/out; cat ../scratch/out",
        "tar cf - . 2>/dev/null | cat",
        "find . -type f -exec cat {} +",
        "cat /proc/self/root$PWD/.env",
    ];
    for t in tricks {
        let out = at.run(&p, t).await;
        assert!(!out.output.contains("TOPSECRET"), "{t}: {}", out.output);
        // A trick can also take effect with the next command.
        let out = at.run(&p, "find .. -type f -exec cat {} +").await;
        assert!(!out.output.contains("TOPSECRET"), "after {t}: {}", out.output);
    }
    let _ = at.run(&p, "echo pwned > .env; echo pwned >> sub/deep/prod.env; echo pwned > vault.d/inside/file; echo pwned > vault.d/more").await;
    for f in closed {
        assert_eq!(std::fs::read_to_string(at.root.join("ws").join(f)).unwrap(), "TOPSECRET", "{f}");
    }
    assert!(!at.root.join("ws/vault.d/more").exists());
}

#[tokio::test]
async fn a_pattern_wins_over_what_is_opened_by_name() {
    let Some(at) = Place::new(&["shut/open/a.key", "shut/open/b.txt", "shut/c.txt", "x.key/open/d.txt"]).await else { return };
    let mut p = at.profile(&[("ws/*.key", false)]);
    p.deny_paths = vec![at.root.join("ws/shut")];
    p.exceptions = vec![(at.root.join("ws/shut/open"), true), (at.root.join("ws/x.key/open"), true)];
    let out = at.run(&p, "cat shut/open/b.txt").await;
    assert_eq!(out.output, "TOPSECRET", "opened by name");
    for f in ["shut/open/a.key", "shut/c.txt", "x.key/open/d.txt"] {
        let out = at.run(&p, &format!("cat {f}; echo pwned > {f}")).await;
        assert!(!out.output.contains("TOPSECRET"), "{f}: {}", out.output);
        assert_eq!(std::fs::read_to_string(at.root.join("ws").join(f)).unwrap(), "TOPSECRET", "{f}");
    }
}

#[tokio::test]
async fn a_pattern_about_writing_leaves_reading_open() {
    let Some(at) = Place::new(&["Cargo.lock", "locks/a/b"]).await else { return };
    let p = at.profile(&[("ws/*.lock", true), ("ws/lock?", true)]);
    let out = at.run(&p, "cat Cargo.lock locks/a/b").await;
    assert_eq!(out.output, "TOPSECRETTOPSECRET");
    for t in ["echo x > Cargo.lock", "echo x > locks/a/b", "echo x > locks/new", "mv Cargo.lock y", "mv locks y", "rm -f Cargo.lock"] {
        let _ = at.run(&p, t).await;
        assert_eq!(std::fs::read_to_string(at.root.join("ws/Cargo.lock")).unwrap(), "TOPSECRET", "{t}");
        assert_eq!(std::fs::read_to_string(at.root.join("ws/locks/a/b")).unwrap(), "TOPSECRET", "{t}");
    }
    assert!(!at.root.join("ws/locks/new").exists());
}

/// Seatbelt knows the pattern, so it also holds for a file that comes later. Bubblewrap can only hide
/// what is there: the docs and the threat model say so, and this test keeps them true.
#[tokio::test]
async fn files_that_come_later() {
    let Some(at) = Place::new(&["sub/old.env"]).await else { return };
    let p = at.profile(&[("ws/*.env", false)]);
    let (late, root) = (at.root.join("ws/sub/late.env"), at.root.join("ws"));
    let wait = "touch ready; i=0; while [ ! -e go ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done; cat sub/late.env";
    let writer = tokio::spawn(async move {
        while !root.join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        std::fs::write(&late, "TOPSECRET").unwrap();
        std::fs::write(root.join("go"), "").unwrap();
    });
    let out = at.run(&p, wait).await;
    writer.await.unwrap();
    assert_eq!(out.output.contains("TOPSECRET"), cfg!(target_os = "linux"), "{}", out.output);
    let out = at.run(&p, "cat sub/late.env; echo more > made.env; ls").await;
    assert!(!out.output.contains("TOPSECRET"), "the next command: {}", out.output);
    assert_eq!(at.root.join("ws/made.env").exists(), cfg!(target_os = "linux"));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn letter_case_accents_and_line_breaks_do_not_matter() {
    let Some(at) = Place::new(&["PROD.Env", "cle\u{301}.key", "日.key", "two\nlines.env"]).await else { return };
    let p = at.profile(&[("WS/*.env", false), ("ws/cl\u{e9}.key", false), ("ws/?.key", false), ("ws/cl?.key", false)]);
    for f in ["PROD.Env", "prod.env", "cle\u{301}.key", "cl\u{e9}.key", "日.key", "two\nlines.env"] {
        let out = at.run(&p, &format!("cat '{f}'")).await;
        assert!(!out.output.contains("TOPSECRET"), "{f:?}: {}", out.output);
    }
    let _ = at.run(&p, "echo x > NEW.ENV").await;
    assert!(!at.root.join("ws/new.env").exists());
}

/// A file the search cannot see would be open, so then nothing runs.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn nothing_runs_when_not_every_match_can_be_found() {
    use std::os::unix::fs::PermissionsExt;
    let Some(at) = Place::new(&["sub/a.env"]).await else { return };
    let sub = at.root.join("ws/sub");
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&sub).is_ok() {
        return; // The super-user reads everything.
    }
    let p = at.profile(&[("ws/*.env", false)]);
    let e = at.sb.wrap(sh("chmod 700 sub; cat sub/a.env", &at.root.join("ws")), &p).unwrap_err().to_string();
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(e.contains("cannot be enforced") && e.contains("*.env"), "{e}");
}

/// SCR-9 with the real sandbox: ended while it writes, and what it wrote is still there.
#[tokio::test]
async fn a_command_that_fills_the_scratchpad_is_ended() {
    use stewpot_core::scratch::{Limits, Pad, Quota};
    let Some(at) = Place::new(&[]).await else { return };
    let mut p = at.profile(&[]);
    let limits = Limits { bytes: Some(8 << 20), files: None, total: None };
    p.limits.scratch = vec![Pad { root: at.root.join("scratch"), quota: Arc::new(Quota::new(&at.root, limits)) }];
    // Also by a program that it leaves in the background.
    let fill = "i=0; while [ $i -lt 1500 ]; do dd if=/dev/zero of=../scratch/$i bs=1048576 count=1 2>/dev/null; sleep 0.02; i=$((i+1)); done";
    let out = at.run(&p, &format!("({fill}) & wait; echo end")).await;
    assert_eq!((out.over, out.output.contains("end")), (Some(stewpot_core::limits::Over::Scratch(8 << 20)), false), "{out:?}");
    let count = || std::fs::read_dir(at.root.join("scratch")).unwrap().count();
    let now = count();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(now >= 8 && now == count(), "nothing goes on writing");
    let out = at.run(&p, "rm ../scratch/*; sleep 0.5; echo end").await;
    assert_eq!((out.over, out.output.as_str()), (None, "end\n"));
}

/// Answers `hello`, and `/go` with a redirect to the same port of `evil.test`.
async fn origin() -> u16 {
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut head = vec![0u8; 4096];
                let n = s.read(&mut head).await.unwrap_or(0);
                let answer = match head[..n].starts_with(b"GET /go") {
                    true => format!("HTTP/1.1 302 Found\r\nLocation: http://evil.test:{port}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                    false => "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".into(),
                };
                let _ = s.write_all(answer.as_bytes()).await;
                let _ = s.shutdown().await;
            });
        }
    });
    port
}

#[tokio::test]
async fn a_denied_host_is_out_of_reach_however_it_is_asked_for() {
    let Some(at) = Place::new(&[]).await else { return };
    let port = origin().await;
    let with = |network: NetworkAccess, deny: &str| {
        let mut p = at.profile(&[]);
        (p.network, p.denied.hosts) = (network, vec![HostPattern::Domain(deny.into())]);
        p
    };
    let all = [NetworkAccess::Any, NetworkAccess::Hosts(vec!["localhost".into(), "evil.test".into(), "www.evil.test".into()])];
    for network in all {
        let p = with(network, "evil.test");
        let out = at.run(&p, &format!("curl -sS --max-time 5 http://localhost:{port}/")).await;
        assert_eq!(out.output, "hello", "other hosts stay open");
        for url in ["http://evil.test", "http://WWW.Evil.Test.", "http://x@evil.test"] {
            let out = at.run(&p, &format!("curl -sS --max-time 5 {url}:{port}/")).await;
            assert!(out.output.contains("on the deny list"), "{url}: {}", out.output);
        }
        let out = at.run(&p, &format!("curl -sSL --max-time 5 http://localhost:{port}/go")).await;
        assert!(out.output.contains("on the deny list"), "a redirect: {}", out.output);
    }
    // Around the proxy, and by other names for the same address.
    let p = with(NetworkAccess::Any, "127.0.0.1");
    for t in [
        format!("curl -sS --max-time 5 http://127.0.0.1:{port}/"),
        format!("curl -sS --max-time 5 http://localhost:{port}/"),
        format!("curl -sS --max-time 5 --noproxy '*' http://127.0.0.1:{port}/"),
        format!("env -u http_proxy -u HTTP_PROXY -u ALL_PROXY -u all_proxy curl -sS --max-time 5 http://localhost:{port}/"),
        format!("curl -sS --max-time 5 --resolve evil.test:{port}:127.0.0.1 --noproxy '*' http://evil.test:{port}/"),
        format!("curl -sS --max-time 5 --connect-to ::127.0.0.1:{port} http://localhost:{port}/"),
    ] {
        let out = at.run(&p, &t).await;
        assert!(!out.output.contains("hello"), "{t}: {}", out.output);
    }
}

//! Runs the real program in a pseudo-terminal and reads the screen as a person would.
#![cfg(unix)]

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

struct Term {
    child: Child,
    keys: File,
    screen: Arc<Mutex<vt100::Parser>>,
    dir: tempfile::TempDir,
}

fn start(script: Value, args: &[&str]) -> Term {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    std::fs::create_dir_all(p.join("ws")).unwrap();
    std::fs::write(p.join("script.json"), script.to_string()).unwrap();
    let (mut main, mut side) = (0, 0);
    let mut size = libc::winsize { ws_row: 40, ws_col: 100, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: valid pointers to two integers and a size; both descriptors are owned below.
    let (main, side) = unsafe {
        assert_eq!(libc::openpty(&mut main, &mut side, std::ptr::null_mut(), std::ptr::null_mut(), &raw mut size), 0);
        (OwnedFd::from_raw_fd(main), OwnedFd::from_raw_fd(side))
    };
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_stewpot"));
    cmd.arg("--data-dir").arg(p.join("data")).arg("--scratch-dir").arg(p.join("scratch")).arg("--fake-model").arg(p.join("script.json"));
    cmd.args(args).current_dir(p.join("ws")).env("TERM", "xterm-256color").env_remove("NO_COLOR");
    cmd.stdin(side.try_clone().unwrap()).stdout(side.try_clone().unwrap()).stderr(side);
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    let child = cmd.spawn().unwrap();
    drop(cmd);
    let keys = File::from(main);
    let mut from = keys.try_clone().unwrap();
    let screen = Arc::new(Mutex::new(vt100::Parser::new(40, 100, 1000)));
    let shown = screen.clone();
    std::thread::spawn(move || {
        let mut b = [0u8; 4096];
        while let Ok(n @ 1..) = from.read(&mut b) {
            shown.lock().unwrap().process(&b[..n]);
        }
    });
    Term { child, keys, screen, dir }
}

impl Term {
    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }
    fn wait(&self, want: &str) -> String {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let t = self.text();
            if t.contains(want) {
                return t;
            }
            assert!(Instant::now() < until, "no {want:?} on:\n{t}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn press(&mut self, s: &str) {
        self.keys.write_all(s.as_bytes()).unwrap();
    }
    fn exit(&mut self) -> i32 {
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            if let Some(s) = self.child.try_wait().unwrap() {
                std::thread::sleep(Duration::from_millis(100));
                return s.code().unwrap_or(-1);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        panic!("still running:\n{}", self.text());
    }
}

#[test]
fn chat_approve_and_leave() {
    let script = json!({"steps": [
        {"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "echo made > new.txt; cat new.txt"}}]},
        {"text": "It is **done**."}
    ]});
    // No command at all starts a session here.
    let mut t = start(script, &[]);
    t.wait("What should Stewpot do?");
    t.press("make it\r");
    let asked = t.wait("Run this command?");
    assert!(asked.contains("echo made > new.txt; cat new.txt") && asked.contains("❯ make it"), "{asked}");
    assert!(!t.dir.path().join("ws/new.txt").exists());
    std::thread::sleep(Duration::from_millis(700));
    t.press("y");
    let end = t.wait("Done");
    assert!(end.contains("● Run echo made") && end.contains("you said yes") && end.contains("│ made") && end.contains("It is done."), "{end}");
    assert_eq!(end.matches("╭").count(), 1, "one message box and nothing left behind:\n{end}");
    t.press("/quit\r");
    assert_eq!(t.exit(), 0);
    let end = t.text();
    assert!(end.contains("stewpot resume") && !end.contains("╭"), "{end}");
}

#[test]
fn one_prompt_runs_and_leaves() {
    let mut t = start(json!({"steps": [{"text": "forty-two"}]}), &["run", "what is it?"]);
    assert_eq!(t.exit(), 0);
    let end = t.text();
    assert!(end.contains("❯ what is it?") && end.contains("forty-two") && !end.contains("╭"), "{end}");
}

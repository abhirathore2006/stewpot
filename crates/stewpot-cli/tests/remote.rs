//! Two real programs: a service, and a command line that uses it from "another computer", with a
//! relay between them that can break the link.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

/// Passes bytes on until told not to.
#[derive(Clone, Default)]
struct Relay {
    port: u16,
    target: Arc<Mutex<String>>,
    open: Arc<Mutex<Vec<TcpStream>>>,
    /// Take no new connections.
    refuse: Arc<AtomicBool>,
    /// Lose what the service says.
    deaf: Arc<AtomicBool>,
    /// Lose what the service says after this many pieces, of the next connection only. 0: nothing.
    lose_after: Arc<AtomicUsize>,
    lost: Arc<AtomicUsize>,
}

impl Relay {
    fn start() -> Relay {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let r = Relay { port: l.local_addr().unwrap().port(), ..Default::default() };
        let me = r.clone();
        std::thread::spawn(move || {
            for c in l.incoming().map_while(Result::ok) {
                let target = me.target.lock().unwrap().clone();
                if me.refuse.load(Ordering::SeqCst) {
                    continue;
                }
                let Ok(s) = TcpStream::connect(target) else { continue };
                me.open.lock().unwrap().extend([c.try_clone().unwrap(), s.try_clone().unwrap()]);
                me.pass(c.try_clone().unwrap(), s.try_clone().unwrap(), false);
                me.pass(s, c, true);
            }
        });
        r
    }
    fn pass(&self, mut from: TcpStream, mut to: TcpStream, answers: bool) {
        let deaf = self.deaf.clone();
        let mut left = answers.then_some(self.lose_after.clone()).map(|l| l.swap(0, Ordering::SeqCst)).filter(|n| *n > 0);
        let lost = self.lost.clone();
        std::thread::spawn(move || {
            let mut b = [0; 8192];
            while let Ok(n @ 1..) = from.read(&mut b) {
                match &mut left {
                    Some(0) => {
                        // The answer is gone, and so is the link.
                        lost.fetch_add(1, Ordering::SeqCst);
                        break;
                    }
                    Some(n) => *n -= 1,
                    None => {}
                }
                if !(answers && deaf.load(Ordering::SeqCst)) && to.write_all(&b[..n]).is_err() {
                    break;
                }
            }
            let _ = to.shutdown(Shutdown::Both);
        });
    }
    fn cut(&self) {
        for s in self.open.lock().unwrap().drain(..) {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Pot {
    dir: tempfile::TempDir,
    relay: Relay,
    /// Empty until the service has started once. It keeps its address: sign-ins belong to it.
    addr: String,
    service: Option<Running>,
}

fn bin(data: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
    c.env_remove("STEWPOT_REMOTE").arg("--data-dir").arg(data).arg("--scratch-dir").arg(data.with_extension("scratch"));
    c.stdin(Stdio::null());
    c
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn feed(mut c: Command, input: &str) -> Output {
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    // It may refuse before reading.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

impl Pot {
    fn new(script: Value) -> Pot {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ws")).unwrap();
        let mut p = Pot { dir, relay: Relay::start(), addr: String::new(), service: None };
        p.serve(script);
        p
    }
    fn ws(&self) -> PathBuf {
        self.dir.path().join("ws")
    }
    fn there(&self) -> Command {
        bin(&self.dir.path().join("there"))
    }
    fn here(&self) -> Command {
        bin(&self.dir.path().join("here"))
    }
    /// Start the service, killing the one before.
    fn serve(&mut self, script: Value) {
        self.service = None;
        let file = self.dir.path().join("script.json");
        std::fs::write(&file, script.to_string()).unwrap();
        // It prints the address people use, which is the relay's, so the real one is picked here.
        // Another test can take a free port before the service does; then the next one will do.
        let (addr, child, lines) = (0..10)
            .find_map(|_| {
                let first = self.addr.is_empty();
                let addr = if first { TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string() } else { self.addr.clone() };
                let mut c = self.there();
                c.arg("--fake-model").arg(&file).args(["service", "--web", &addr, "--web-url", &self.url()]);
                let mut child = Running(c.stderr(Stdio::piped()).spawn().unwrap());
                let mut lines = BufReader::new(child.0.stderr.take().unwrap()).lines().map(|l| l.unwrap());
                let mut said = vec![];
                let up = lines.by_ref().inspect(|l| said.push(l.clone())).any(|l| l.contains("service running"));
                assert!(up || first && said.iter().any(|l| l.contains("Address already in use")), "the service did not start: {said:?}");
                up.then_some((addr, child, lines))
            })
            .expect("a free port");
        std::thread::spawn(move || lines.for_each(drop));
        self.addr.clone_from(&addr);
        *self.relay.target.lock().unwrap() = addr;
        self.service = Some(child);
    }
    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.relay.port)
    }
    fn link(&self) -> String {
        let o = self.there().args(["web", "login"]).output().unwrap();
        assert!(o.status.success(), "{}", text(&o));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }
    fn connect(&self) {
        let mut c = self.here();
        c.args(["connect", "--name", "pot", "--folder"]).arg(self.ws());
        let o = feed(c, &self.link());
        assert!(o.status.success() && text(&o).contains("Connected to pot"), "{}", text(&o));
    }
    /// The credential on disk.
    fn secret(&self) -> String {
        let f = std::fs::read_to_string(self.dir.path().join("here/auth/remotes.json")).unwrap();
        serde_json::from_str::<Value>(&f).unwrap()["pot"]["credential"].as_str().unwrap().to_string()
    }
    fn events(&self, session: &str) -> Vec<Value> {
        let o = self.here().args(["--remote", "events", session]).output().unwrap();
        String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }
}

/// A command that is still running, line by line.
struct Live {
    child: Running,
    stdin: Option<ChildStdin>,
    out: Receiver<String>,
    seen: Vec<String>,
}

impl Live {
    fn start(mut c: Command) -> Live {
        let mut child = Running(c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap());
        let (tx, out) = std::sync::mpsc::channel();
        for r in [Box::new(child.0.stdout.take().unwrap()) as Box<dyn Read + Send>, Box::new(child.0.stderr.take().unwrap())] {
            let tx = tx.clone();
            std::thread::spawn(move || BufReader::new(r).lines().map_while(Result::ok).for_each(|l| _ = tx.send(l)));
        }
        Live { stdin: child.0.stdin.take(), child, out, seen: vec![] }
    }
    fn wait(&mut self, want: &str) {
        loop {
            match self.out.recv_timeout(Duration::from_secs(40)) {
                Ok(l) => self.seen.push(l),
                Err(e) => panic!("no {want:?} ({e}) in:\n{}", self.seen.join("\n")),
            }
            if self.seen.last().unwrap().contains(want) {
                return;
            }
        }
    }
    fn say(&mut self, s: &str) {
        writeln!(self.stdin.as_mut().unwrap(), "{s}").unwrap();
    }
    fn end(mut self) -> (bool, Vec<String>) {
        self.stdin = None;
        while let Ok(l) = self.out.recv_timeout(Duration::from_secs(40)) {
            self.seen.push(l);
        }
        (self.child.0.wait().unwrap().success(), self.seen)
    }
}

/// The stored events in `--json` output, checked to have no gap and no repeat.
fn stored(lines: &[String]) -> Vec<Value> {
    let all: Vec<Value> = lines.iter().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|e| e["ephemeral"] != true).collect();
    let seqs: Vec<u64> = all.iter().map(|e| e["seq"].as_u64().unwrap()).collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "{seqs:?}");
    all
}

fn count(events: &[Value], kind: &str) -> usize {
    events.iter().filter(|e| e["type"] == kind).count()
}

fn edit() -> Value {
    json!({"text": "", "tool_calls": [{"name": "core.edit", "input": {"path": "new.txt", "new_string": "made\n"}}]})
}

#[test]
fn signs_in_with_a_code_and_works_there_until_revoked() {
    let p = Pot::new(json!({"steps": [{"text": "first answer"}, {"text": "second answer"}]}));
    let link = p.link();
    // Never as an argument, where others could read it.
    let o = p.here().args(["connect", &link]).output().unwrap();
    assert!(!o.status.success() && text(&o).contains("leave the code out"), "{}", text(&o));
    p.connect();
    let secret = p.secret();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(p.dir.path().join("here/auth/remotes.json")).unwrap().permissions().mode();
        assert_eq!(m & 0o777, 0o600);
    }
    let mut said = String::new();
    let mut go = |args: &[&str]| {
        let o = p.here().args(["--log", "trace", "--remote=pot"]).args(args).output().unwrap();
        said += &text(&o);
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned(), text(&o))
    };
    let (ok, out, all) = go(&["run", "hello"]);
    assert!(ok && out.matches("first answer").count() == 1, "{all}");
    let (ok, out, all) = go(&["sessions"]);
    assert!(ok && out.lines().count() == 1, "{all}");
    let id = out.split_whitespace().next().unwrap().to_string();
    let (ok, out, all) = go(&["resume", "last", "and then?"]);
    assert!(ok && out.contains("second answer"), "{all}");
    assert_eq!(count(&p.events(&id), "turn.started"), 2);
    let (ok, _, all) = go(&["service"]);
    assert!(!ok && all.contains("works on the computer it runs on"), "{all}");
    let _ = go(&["connect", "--list"]);

    // The other computer signs this one out.
    let list = p.there().args(["web", "devices"]).output().unwrap();
    let device = text(&list).lines().find(|l| l.contains("Command line on")).unwrap().split_whitespace().next().unwrap().to_string();
    assert!(p.there().args(["web", "revoke", &device]).output().unwrap().status.success());
    let (ok, _, all) = go(&["sessions"]);
    assert!(!ok && all.contains("not signed in to pot any more"), "{all}");

    // And this one can sign in again, and leave by itself.
    p.connect();
    let new = p.secret();
    assert_ne!(new, secret);
    let o = p.here().args(["disconnect", "pot"]).output().unwrap();
    assert!(text(&o).contains("Signed out of pot"), "{}", text(&o));
    assert!(!text(&p.there().args(["web", "devices"]).output().unwrap()).contains("Command line on"));

    // The sign-in is nowhere but in its file, from which it is gone too.
    assert!(!said.contains(&secret) && !said.contains(&new));
    let mut dirs = vec![p.dir.path().to_path_buf()];
    while let Some(d) = dirs.pop() {
        for f in std::fs::read_dir(d).unwrap().map(|f| f.unwrap().path()) {
            if f.is_dir() {
                dirs.push(f);
            } else if let Ok(b) = std::fs::read(&f) {
                let t = String::from_utf8_lossy(&b);
                assert!(!t.contains(&secret) && !t.contains(&new), "{}", f.display());
            }
        }
    }
}

#[test]
fn a_lost_link_loses_and_repeats_nothing() {
    let p = Pot::new(json!({"steps": [edit(), {"text": "all done"}]}));
    p.connect();
    let mut c = p.here();
    c.args(["--remote", "run", "--json", "make it"]);
    let mut run = Live::start(c);
    run.wait("approval.requested");
    p.relay.refuse.store(true, Ordering::SeqCst);
    p.relay.cut();
    run.wait("lost");
    run.say("y");
    std::thread::sleep(Duration::from_millis(600));
    assert!(!p.ws().join("new.txt").exists(), "the answer waits for the link");
    p.relay.refuse.store(false, Ordering::SeqCst);
    let (ok, lines) = run.end();
    assert!(ok, "{}", lines.join("\n"));
    let events = stored(&lines);
    assert_eq!((count(&events, "turn.started"), count(&events, "approval.resolved"), count(&events, "tool.finished")), (1, 1, 1));
    assert_eq!(events.last().unwrap()["result"], "all done");
    assert_eq!(std::fs::read_to_string(p.ws().join("new.txt")).unwrap(), "made\n");
}

#[test]
fn a_message_whose_answer_was_lost_is_not_run_twice() {
    let p = Pot::new(json!({"steps": [{"text": "the only answer"}, {"text": "a second run"}]}));
    p.connect();
    let mut c = p.here();
    c.args(["--remote", "run", "--plain"]);
    let mut run = Live::start(c);
    // The session is there. The message is read from the pipe.
    run.wait("skipped:");
    // It arrives, but nothing comes back.
    p.relay.deaf.store(true, Ordering::SeqCst);
    run.say("once please");
    run.stdin = None;
    std::thread::sleep(Duration::from_millis(1000));
    p.relay.deaf.store(false, Ordering::SeqCst);
    p.relay.cut();
    let (ok, lines) = run.end();
    assert!(ok, "{}", lines.join("\n"));
    let all = lines.join("\n");
    assert!(all.matches("the only answer").count() == 1 && !all.contains("a second run"), "{all}");
    let o = p.here().args(["--remote", "sessions"]).output().unwrap();
    let list = String::from_utf8_lossy(&o.stdout).into_owned();
    assert_eq!(list.lines().count(), 1, "{list}");
    assert_eq!(count(&p.events(list.split_whitespace().next().unwrap()), "turn.started"), 1);
}

#[test]
fn a_change_whose_answer_was_lost_happens_once() {
    let p = Pot::new(json!({"steps": [{"text": "one"}, {"text": "two"}]}));
    p.connect();
    let go = |args: &[&str]| { let o = p.here().arg("--remote").args(args).output().unwrap(); assert!(o.status.success(), "{}", text(&o)); text(&o) };
    go(&["schedules", "add", "nightly", "say it", "--every", "9h"]);
    // The connection is made, in two pieces. What comes next is the answer.
    p.relay.lose_after.store(2, Ordering::SeqCst);
    let said = go(&["schedules", "run", "nightly"]);
    assert_eq!(p.relay.lost.load(Ordering::SeqCst), 1, "the answer was lost");
    let list = go(&["sessions"]);
    assert_eq!(list.lines().count(), 1, "one run: {list}");
    let session = list.split_whitespace().next().unwrap();
    assert!(said.contains(session), "{said}");
}

#[test]
fn a_restarted_service_goes_on_with_the_turn_and_its_question() {
    let mut p = Pot::new(json!({"steps": [edit()]}));
    p.connect();
    let mut c = p.here();
    c.args(["--remote", "run", "--json", "make it"]);
    let mut run = Live::start(c);
    run.wait("approval.requested");
    // Killed, not asked to stop.
    p.serve(json!({"steps": [{"text": "after the restart"}]}));
    run.wait("Connected to pot again");
    run.say("y");
    let (ok, lines) = run.end();
    assert!(ok, "{}", lines.join("\n"));
    let events = stored(&lines);
    assert_eq!(count(&events, "approval.resolved"), 1);
    assert_eq!(events.iter().filter(|e| e["type"] == "turn.started" && !e["idempotency_key"].is_null()).count(), 1);
    assert_eq!(events.last().unwrap()["result"], "after the restart");
    assert_eq!(std::fs::read_to_string(p.ws().join("new.txt")).unwrap(), "made\n");
}

#[test]
fn resume_joins_a_turn_that_is_still_running() {
    let p = Pot::new(json!({"steps": [edit(), {"text": "all done"}]}));
    p.connect();
    let mut c = p.here();
    c.args(["--remote", "run", "--json", "make it"]);
    let mut run = Live::start(c);
    run.wait("approval.requested");
    // The first computer is gone. Its turn is not.
    drop(run);
    let mut c = p.here();
    c.args(["--remote", "resume", "last", "--json"]);
    let mut run = Live::start(c);
    run.wait("approval.requested");
    run.say("y");
    let (ok, lines) = run.end();
    assert!(ok, "{}", lines.join("\n"));
    assert_eq!(stored(&lines).last().unwrap()["result"], "all done");
}

#[test]
fn only_safe_addresses() {
    let dir = tempfile::tempdir().unwrap();
    for url in ["http://pot.example.com", "ws://192.0.2.1:7341", "http://127.0.0.1.example.com"] {
        let mut c = bin(&dir.path().join("here"));
        c.args(["connect", url]);
        let o = feed(c, "some-code\n");
        assert!(!o.status.success() && text(&o).contains("is not encrypted"), "{url}: {}", text(&o));
    }
    assert!(!dir.path().join("here/auth/remotes.json").exists());
}

#[test]
fn certificates_are_checked() {
    let dir = tempfile::tempdir().unwrap();
    let (there, here) = (dir.path().join("there"), dir.path().join("here"));
    let k = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
    std::fs::write(&cert, k.cert.pem()).unwrap();
    std::fs::write(&key, k.key_pair.serialize_pem()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let token = bin(&there).args(["token", "issue", "--preset", "interactive"]).output().unwrap();
    let token = String::from_utf8_lossy(&token.stdout).trim().to_string();
    let mut c = bin(&there);
    c.args(["service", "--ws", "127.0.0.1:0", "--tls-cert"]).arg(&cert).arg("--tls-key").arg(&key);
    let mut child = Running(c.stderr(Stdio::piped()).spawn().unwrap());
    let mut lines = BufReader::new(child.0.stderr.take().unwrap()).lines().map(|l| l.unwrap());
    let line = lines.find(|l| l.starts_with("websocket on")).unwrap();
    let port: String = line.split("127.0.0.1:").nth(1).unwrap().chars().take_while(char::is_ascii_digit).collect();
    lines.find(|l| l.contains("service running")).unwrap();
    std::thread::spawn(move || lines.for_each(drop));

    let connect = |host: &str, ca: bool, token: &str| {
        let mut c = bin(&here);
        c.args(["connect", "--name", "pot", &format!("wss://{host}:{port}")]);
        if ca {
            c.arg("--ca").arg(&cert);
        }
        let o = feed(c, &format!("{token}\n"));
        (o.status.success(), text(&o))
    };
    let (ok, said) = connect("localhost", false, &token);
    assert!(!ok && said.contains("safe connection"), "nobody vouches for it: {said}");
    let (ok, said) = connect("127.0.0.1", true, &token);
    assert!(!ok && said.contains("safe connection"), "it is for another name: {said}");
    let (ok, said) = connect("localhost", true, "stp_wrong");
    assert!(!ok && said.contains("not signed in"), "{said}");
    let (ok, said) = connect("localhost", true, &token);
    assert!(ok && !said.contains(&token), "{said}");
    let o = bin(&here).args(["--remote", "sessions"]).output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let id = String::from_utf8_lossy(&bin(&there).args(["token", "list"]).output().unwrap().stdout).split_whitespace().next().unwrap().to_string();
    assert!(bin(&there).args(["token", "revoke", &id]).output().unwrap().status.success());
    let o = bin(&here).args(["--remote", "sessions"]).output().unwrap();
    assert!(!o.status.success() && text(&o).contains("not signed in"), "{}", text(&o));
}

#[test]
fn schedules_and_requests_of_the_other_computer() {
    let p = Pot::new(json!({"steps": [edit(), {"text": "all done"}]}));
    p.connect();
    let go = |args: &[&str]| { let o = p.here().arg("--remote").args(args).output().unwrap(); (o.status.success(), text(&o)) };
    let (ok, t) = go(&["schedules", "add", "nightly", "make it", "--every", "9h"]);
    assert!(ok && t.contains(p.ws().to_str().unwrap()), "{t}");
    let (ok, t) = go(&["schedules", "pause", "nightly"]);
    assert!(ok && t.contains("nightly: paused since"), "{t}");
    assert!(go(&["schedules", "list"]).1.contains("every 9h; paused since"));
    let (ok, t) = go(&["schedules", "resume", "nightly"]);
    assert!(ok && t.contains("nightly: next "), "{t}");
    let (ok, t) = go(&["schedules", "run", "nightly"]);
    assert!(ok, "{t}");
    let asked = (0..100).find_map(|_| {
        std::thread::sleep(Duration::from_millis(50));
        Some(go(&["approvals"]).1).filter(|t| t.contains("schedule:nightly wants to use core.edit"))
    });
    let asked = asked.expect("a request");
    let id = asked.split_whitespace().next().unwrap();
    let (ok, t) = go(&["approvals", "answer", id]);
    assert!(!ok && t.contains("needs you at a terminal"), "{t}");
    assert!(go(&["schedules", "remove", "nightly"]).0 && go(&["schedules", "list"]).1.contains("no schedules"));
}

/// Attempts that were started there go on without this program, and are looked at and stopped from here.
/// DIC-1, DIC-9: the settings of the service count, and the longest recording gets there.
#[cfg(unix)]
#[test]
fn speech_becomes_text_there() {
    use std::os::unix::fs::PermissionsExt;
    let p = Pot::new(json!({"steps": []}));
    let whisper = p.dir.path().canonicalize().unwrap().join("whisper");
    std::fs::write(&whisper, "#!/bin/sh\nwc -c < \"$1\"\n").unwrap();
    std::fs::set_permissions(&whisper, std::fs::Permissions::from_mode(0o755)).unwrap();
    p.connect();
    let say = |args: &[&str]| text(&p.here().args(["--remote", "dictation"]).args(args).output().unwrap());
    assert!(say(&[]).contains("dictation is not set up"), "{}", say(&[]));
    std::fs::write(p.dir.path().join("there/config.toml"), format!("[dictation]\ncommand = {:?}\nargs = [\"{{file}}\"]\n", whisper.display().to_string())).unwrap();
    assert!(say(&[]).contains("becomes text there with whisper"), "{}", say(&[]));
    let samples: Vec<u8> = (0..16_000 * 299).flat_map(|i: i32| ((i % 200 - 100) as i16 * 90).to_le_bytes()).collect();
    let file = p.dir.path().join("long.wav");
    std::fs::write(&file, stewpot_core::dictation::sound::wav(16_000, &samples)).unwrap();
    let said = say(&["test", &file.display().to_string()]);
    assert_eq!(said.trim(), (samples.len() + 44).to_string());
}

#[test]
fn attempts_go_on_there() {
    let p = Pot::new(json!({"steps": [{"text": "one of them is done"}, {"text": "one of them is done"}]}));
    p.connect();
    let say = |args: &[&str]| {
        let o = p.here().args(["--remote", "attempts"]).args(args).output().unwrap();
        assert!(o.status.success(), "{}", text(&o));
        text(&o)
    };
    let out = say(&["do it", "--model", "fake/a", "--model", "fake/b", "--detach"]);
    assert!(out.contains("They work now") && !out.contains("is done"), "{out}");
    let mut out = String::new();
    for _ in 0..100 {
        out = say(&["show", "last"]);
        // The answer is there a moment before the turn is over.
        if out.contains("1  fake/a  is done") && out.contains("2  fake/b  is done") {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(out.contains("1  fake/a  is done") && out.contains("2  fake/b  is done") && out.matches("one of them is done").count() == 2, "{out}");
    assert!(say(&["stop", "last", "2"]).contains("attempt 2 does not work now"));
}

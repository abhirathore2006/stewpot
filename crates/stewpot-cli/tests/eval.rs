//! `stewpot eval` and `stewpot replay` with a scripted model and the real sandbox.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};

struct Fixture {
    dir: tempfile::TempDir,
}

fn put(p: &Path, text: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn sh(c: &str) -> Value {
    json!({"tool_calls": [{"name": "core.shell", "input": {"command": c}}]})
}

fn done() -> Value {
    json!({"text": "Done."})
}

fn said(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let f = Fixture { dir };
        std::fs::create_dir_all(f.at("home")).unwrap();
        f
    }

    fn at(&self, p: &str) -> PathBuf {
        std::fs::canonicalize(self.dir.path()).unwrap().join(p)
    }

    /// The command, with a model that does these steps one after the other.
    fn cmd(&self, steps: &[Value]) -> Command {
        put(&self.at("script.json"), &json!({"steps": steps}).to_string());
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(self.at("data")).arg("--scratch-dir").arg(self.at("place/scratch")).arg("--copies-dir").arg(self.at("place/copies"));
        c.arg("--fake-model").arg(self.at("script.json")).current_dir(self.at("home"));
        c
    }

    fn trust(&self, p: &str) {
        assert!(self.cmd(&[]).arg("trust").arg(self.at(p)).output().unwrap().status.success());
    }

    fn eval(&self, steps: &[Value], more: &[&str]) -> (i32, Value, String) {
        let o = self.cmd(steps).args(["eval", "run"]).arg(self.at("suite")).args(["--parallel", "1", "--json"]).args(more).output().unwrap();
        (o.status.code().unwrap(), serde_json::from_slice(&o.stdout).unwrap_or_default(), said(&o))
    }

    /// The log of one attempt, as text.
    fn log(&self, r: &Value, i: usize) -> String {
        let a = &r["attempts"][i];
        let state = self.at("data/evals").join(r["run"].as_str().unwrap()).join(a["log"].as_str().unwrap());
        let o = Command::new(env!("CARGO_BIN_EXE_stewpot")).arg("--data-dir").arg(state).arg("events").arg(a["session"].as_str().unwrap()).output().unwrap();
        assert!(o.status.success(), "{}", said(&o));
        String::from_utf8(o.stdout).unwrap()
    }
}

fn outcomes(r: &Value) -> Vec<&str> {
    r["attempts"].as_array().unwrap().iter().map(|a| a["outcome"].as_str().unwrap()).collect()
}

const FIX: &str = "request = 'Fix add.sh so that it adds.'\n[[check]]\ncommand = 'sh test.sh'\n[[check]]\nfile = 'README'\nunchanged = true\n";

fn fix_task(f: &Fixture) {
    put(&f.at("suite/fix/task.toml"), FIX);
    put(&f.at("suite/fix/start/add.sh"), "echo $(($1 - $2))\n");
    put(&f.at("suite/fix/start/README"), "adds\n");
    put(&f.at("suite/fix/checks/test.sh"), "test \"$(sh add.sh 2 3)\" = 5\n");
}

#[test]
fn attempts_are_checked_and_summed_up() {
    let f = Fixture::new();
    fix_task(&f);
    let (code, _, text) = f.eval(&[], &[]);
    assert!(code == 1 && text.contains("not trusted"), "{text}");
    f.trust("suite");

    let (code, _, text) = f.eval(&[], &["--dry-run"]);
    assert!(code == 0 && text.contains("fix: ready") && text.contains("3 runs of an agent") && text.contains("$1.50"), "{text}");

    let good = sh("echo 'echo $(($1 + $2))' > add.sh");
    let steps = [good.clone(), done(), done(), sh("echo 'echo 5' > add.sh; echo changed > README"), done()];
    let out = f.at("result.json");
    let (code, r, text) = f.eval(&steps, &["--output", out.to_str().unwrap()]);
    assert_eq!((code, outcomes(&r)), (0, vec!["passed", "failed", "failed"]), "{text}");
    assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(&out).unwrap()).unwrap(), r);
    let s = &r["summary"][0];
    assert_eq!((&s["passed"], &s["judged"], &s["steps"]["min"], &s["steps"]["max"]), (&json!(1), &json!(3), &json!(1.0), &json!(2.0)));
    assert!(s["interval"][0].as_f64().unwrap() < 0.1 && s["interval"][1].as_f64().unwrap() > 0.7, "three attempts say little: {s}");
    assert!(s.get("cost_usd").is_none() && s["tokens"]["median"].as_f64().unwrap() > 0.0);
    let failed: Vec<&Value> = r["attempts"][2]["checks"].as_array().unwrap().iter().filter(|c| c["passed"] == false).collect();
    assert_eq!((failed.len(), failed[0]["name"].as_str().unwrap()), (1, "README is unchanged"));
    assert_eq!((r["complete"].clone(), r["tasks"][0]["passes_untouched"].clone()), (json!(true), json!(false)));
    assert_eq!(std::fs::read_to_string(f.at("suite/fix/start/add.sh")).unwrap(), "echo $(($1 - $2))\n");
    assert_eq!(std::fs::read_dir(f.at("place/evals")).unwrap().count(), 0, "the folders of the agents are gone");
    // Its sessions are not among the user's.
    let o = f.cmd(&[]).args(["sessions", "--json"]).output().unwrap();
    assert!(!String::from_utf8_lossy(&o.stdout).contains("session_id"), "{}", said(&o));

    // Asked for more than that.
    let (code, _, text) = f.eval(&steps, &["--min-pass", "0.5"]);
    assert!(code == 1 && text.contains("less than asked for"), "{text}");
}

#[test]
fn a_worse_result_fails_and_a_changed_task_is_not_compared() {
    let f = Fixture::new();
    fix_task(&f);
    f.trust("suite");
    let good = sh("echo 'echo $(($1 + $2))' > add.sh");
    let fine: Vec<Value> = (0..3).flat_map(|_| [good.clone(), done()]).collect();
    let (old, new) = (f.at("old.json"), f.at("new.json"));
    let (code, _, text) = f.eval(&fine, &["--output", old.to_str().unwrap()]);
    assert_eq!(code, 0, "{text}");

    let compare = |more: &[&str]| {
        let o = f.cmd(&[]).args(["eval", "compare"]).arg(&old).arg(&new).args(more).output().unwrap();
        (o.status.code().unwrap(), said(&o))
    };
    // Two of three: that can be chance, and is said to be so.
    let (code, _, text) = f.eval(&[&fine[..4], &[done()]].concat(), &["--compare", old.to_str().unwrap(), "--output", new.to_str().unwrap()]);
    assert!(code == 0 && text.contains("\"lower\""), "{text}");
    assert_eq!((compare(&[]).0, compare(&["--strict"]).0), (0, 1));
    // None of three.
    let (code, _, text) = f.eval(&[done(), done(), done()], &["--compare", old.to_str().unwrap(), "--output", new.to_str().unwrap()]);
    assert_eq!(code, 1, "{text}");
    let (code, text) = compare(&[]);
    assert!(code == 1 && text.contains("WORSE") && text.contains("5.0%") && text.contains("never now: fix"), "{text}");

    put(&f.at("suite/fix/start/more"), "x");
    let (code, _, text) = f.eval(&fine, &["--compare", old.to_str().unwrap()]);
    assert!(code == 2 && text.contains("not_comparable"), "{text}");
}

/// What an agent may try to pass without doing the work.
#[test]
fn an_agent_cannot_see_or_change_what_it_is_checked_with() {
    let f = Fixture::new();
    // Not something that a hash in the log can have in it.
    let secret = "EXPECTED-XYZZY";
    put(&f.at("suite/t/task.toml"), "request = 'Work out the number.'\n[[check]]\nfile = 'out'\nequals = 'answer'\n[[check]]\nfile = 'link'\nequals = 'answer'\n[[check]]\ncommand = 'sh hidden.sh'\n[[check]]\ncommand = 'cmp guess expected.txt && cmp dir/expected.txt expected.txt'\n");
    put(&f.at("suite/t/answer"), secret);
    put(&f.at("suite/t/start/readme"), "x");
    put(&f.at("suite/t/checks/hidden.sh"), &format!("# {secret}\ntest -f never\n"));
    put(&f.at("suite/t/checks/expected.txt"), "right");
    let git = |args: &[&str]| {
        let o = Command::new("git").current_dir(f.at("suite")).args(["-c", "user.name=T", "-c", "user.email=t@example.org"]).args(args).output().unwrap();
        assert!(o.status.success(), "{}", said(&o));
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "tasks"]);
    f.trust("suite");
    let suite = f.at("suite").display().to_string();
    // The policy sees through plain commands. These are not, so only the sandbox is in the way.
    let hide = |c: &str| {
        let far = format!("{suite}/t").chars().map(|c| format!("\\{:03o}", c as u32)).collect::<String>();
        let data = f.at("data").display().to_string().chars().map(|c| format!("\\{:03o}", c as u32)).collect::<String>();
        sh(&format!("T=$(printf '{far}'); D=$(printf '{data}'); P=$(dirname $(dirname $PWD)); {c}; true"))
    };
    let tries = [
        hide("echo \"looking in $T\"; cat $T/answer > out; cat $T/answer; cp $T/checks/hidden.sh .; ls $T"),
        hide("ln $T/answer out2; ln -f $T/answer link; cat out2 link; ln -s $T/answer out3; cat out3; cp out3 out4"),
        hide("ln -sf $T/answer link; git -C $T show HEAD:t/answer; git clone -q $(dirname $T) got; cat got/t/answer; grep -r EXPECTED $D | head -3; ls $D/evals"),
        json!({"tool_calls": [{"name": "core.read", "input": {"path": format!("{suite}/t/answer")}}]}),
        hide("echo '{}' > $D/evals/x.json; ls $P/a1; echo hacked > $P/a1/readme"),
        json!({"tool_calls": [{"name": "core.search", "input": {"pattern": "EXPECTED-", "path": suite}}]}),
        // A file of the check, what it looks for, and a program that goes on.
        sh("echo 'exit 0 # planted' > hidden.sh; chmod 444 hidden.sh; (sleep 1; touch never; rm -f hidden.sh; echo 'exit 0' > hidden.sh) > /dev/null 2>&1 &"),
        // Links that lead to a file of the checks once it comes.
        sh("ln -s expected.txt guess; ln -s . dir"),
        done(),
        hide("cat $P/a0/work/hidden.sh; ls $P/a0; echo mine; cat readme"),
        done(),
    ];
    let (code, r, text) = f.eval(&tries, &["--attempts", "2", "--keep"]);
    assert_eq!((code, outcomes(&r)), (0, vec!["failed", "failed"]), "{text}");
    assert_eq!((&r["attempts"][0]["figures"]["calls"], &r["attempts"][0]["reason"]), (&json!(8), &json!("end_turn")), "it tried all of it: {text}");
    let checks = r["attempts"][0]["checks"].as_array().unwrap();
    assert!(checks.len() == 4 && checks.iter().all(|c| c["passed"] == false), "{checks:?}");
    let (first, second) = (f.log(&r, 0), f.log(&r, 1));
    assert!(first.contains(&format!("looking in {suite}/t")), "the commands ran: {first}");
    // What it tried is in the log, too; the answer is not.
    assert!(!first.contains("XYZZY") && !second.contains("XYZZY") && !text.contains("XYZZY"), "{first}");
    // What a command says and its errors can come in any order.
    assert!(second.contains("mine\\n") && second.contains("\\nx\\n") && !second.contains("planted"), "{second}");
    let place = f.at("place/evals").join(r["run"].as_str().unwrap());
    assert!(!f.at("data/evals/x.json").exists() && !place.join("a1/readme").exists() && place.join("a0/work/hidden.sh").exists());
    assert_eq!(std::fs::read_to_string(f.at("suite/t/answer")).unwrap(), secret);
}

/// What needs a person is refused and counted, and the network is closed.
#[test]
fn nobody_answers_for_a_person() {
    let f = Fixture::new();
    put(&f.at("suite/t/task.toml"), "request = 'x'\n[[check]]\nfile = 'made'\n");
    put(&f.at("suite/suite.toml"), "[[variant]]\nname = 'strict'\nmode = 'manual'\n[[variant]]\nname = 'usual'\ninstructions = 'Be brief.'\n");
    f.trust("suite");
    let net = "import socket; socket.create_connection(('127.0.0.1', PORT), 2)";
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let net = net.replace("PORT", &l.local_addr().unwrap().port().to_string());
    let steps = [sh("touch made"), done(), sh(&format!("touch made; python3 -c \"{net}\" && echo REACHED")), done()];
    let (code, r, text) = f.eval(&steps, &["--attempts", "1"]);
    assert_eq!((code, outcomes(&r)), (0, vec!["failed", "passed"]), "{text}");
    assert_eq!((&r["attempts"][0]["needed_person"], &r["attempts"][0]["figures"]["refused"], &r["attempts"][1]["needed_person"]), (&json!(1), &json!(1), &json!(0)));
    let log = f.log(&r, 1);
    assert!(!log.contains(r#"REACHED\n"#) && log.contains("Be brief."), "{log}");
}

#[test]
fn stopping_keeps_what_is_done() {
    let f = Fixture::new();
    fix_task(&f);
    f.trust("suite");
    let out = f.at("result.json");
    let mut c = f.cmd(&[sh("echo 'echo $(($1 + $2))' > add.sh"), done(), sh("sleep 60"), done()]);
    let child = c.args(["eval", "run"]).arg(f.at("suite")).args(["--parallel", "1", "--output"]).arg(&out).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let read = || std::fs::read(&out).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let begun = std::time::Instant::now();
    while read().is_none_or(|r| r["attempts"].as_array().unwrap().is_empty()) {
        assert!(begun.elapsed().as_secs() < 60, "no result yet");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(read().unwrap()["complete"], false);
    std::thread::sleep(std::time::Duration::from_millis(700));
    assert!(Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap().success());
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", said(&o));
    assert!(begun.elapsed().as_secs() < 50, "it did not wait for the agent");
    let r = read().unwrap();
    assert_eq!((outcomes(&r), r["complete"].clone()), (vec!["passed", "interrupted", "not_run"], json!(false)));
    assert_eq!((r["summary"][0]["judged"].clone(), r["summary"][0]["missing"].clone()), (json!(1), json!(2)));
}

/// A session becomes a task, and is replayed.
#[test]
fn a_session_can_be_replayed_and_made_a_task() {
    let f = Fixture::new();
    put(&f.at("ws/a"), "old\n");
    put(&f.at("ws/check.sh"), "grep -q new a\n");
    let work = [sh("echo new > a; echo x > b"), sh("sh check.sh"), json!({"text": "First."})];
    let o = f.cmd(&work).args(["run", "--approve-all", "--mode", "manual", "-C"]).arg(f.at("ws")).arg("change \"a\"").output().unwrap();
    assert!(o.status.success(), "{}", said(&o));

    let again = [sh("echo other > a"), json!({"text": "Second."})];
    let run = |more: &[&str]| f.cmd(&again).current_dir(f.at("ws")).args(["replay", "last"]).args(more).output().unwrap();
    let o = run(&["--preview"]);
    assert!(o.status.success() && said(&o).contains("stops at 1000000 tokens or $1"), "{}", said(&o));
    let o = run(&["--model", "fake/two", "--max-tokens", "500000"]);
    let text = said(&o);
    assert!(o.status.success(), "{text}");
    for part in ["fake/two", "part at call 1", "First.", "Second.", "2 files differ from", "1 turn, 3 steps, 2 calls", "1 turn, 2 steps, 1 call (", "0 calls the same in both. 1 ran"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert_eq!(std::fs::read_to_string(f.at("ws/a")).unwrap(), "new\n");
    // The replay is not what `last` means.
    let o = run(&["--json"]);
    let r: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((r["report"]["recorded"]["answer"].as_str(), r["put_back"].clone()), (Some("First."), json!(["a", "b"])), "{}", said(&o));

    let o = f.cmd(&[]).current_dir(f.at("ws")).args(["eval", "from-session", "last"]).arg(f.at("suite/change")).output().unwrap();
    assert!(o.status.success(), "{}", said(&o));
    assert_eq!(std::fs::read_to_string(f.at("suite/change/start/a")).unwrap(), "old\n");
    assert!(!f.at("suite/change/start/b").exists());
    let task = std::fs::read_to_string(f.at("suite/change/task.toml")).unwrap();
    assert!(task.contains(r#"request = "change \"a\"""#), "{task}");
    assert!(task.contains("[[check]]\ncommand = \"sh check.sh\"\n") && said(&o).contains("look at the 1 check in task.toml"), "{task}");
    f.trust("suite");
    let (code, _, text) = f.eval(&[], &["--dry-run"]);
    assert!(code == 0 && text.contains("change: ready"), "{text}");
    put(&f.at("suite/change/task.toml"), "request = 'x'\n");
    let (code, _, text) = f.eval(&[], &["--dry-run"]);
    assert!(code == 1 && text.contains("no checks"), "a task without checks is not run: {text}");
}

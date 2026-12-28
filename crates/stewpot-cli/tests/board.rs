//! `stewpot board`: what it says and what it changes (WBD-1, WBD-4, WBD-11).

use std::process::{Command, Stdio};

#[test]
fn a_board_on_the_command_line() {
    let dir = tempfile::tempdir().unwrap();
    let at = |p: &str| dir.path().join(p);
    for d in ["data", "ws/src", "other"] {
        std::fs::create_dir_all(at(d)).unwrap();
    }
    let run = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(at("data")).arg("--scratch-dir").arg(at("scratch")).arg("board");
        let o = c.args(args).current_dir(at("ws")).stdin(Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let good = |args: &[&str]| {
        let (ok, out) = run(args);
        assert!(ok, "{args:?}: {out}");
        out
    };
    let says_little = "It says very little";
    assert!(good(&["--all"]).contains("no tasks"));
    let out = good(&["add", "Round the total", "--details", "To two decimals.", "--file", "src", "--max-cost", "1.5"]);
    assert!(out.contains("added t1") && !out.contains(says_little), "{out}");
    let out = good(&["add", "\u{1b}[31mTests", "--after", "t1", "--idea"]);
    assert!(out.contains("added t2") && out.contains(says_little), "{out}");
    good(&["add", "First", "--details", "x"]);
    good(&["queue", "t3", "--before", "t1"]);

    let out = good(&[]);
    assert!(out.starts_with("Picking up is off.") && !out.contains('\u{1b}'), "{out}");
    let place = |what: &str| out.find(what).unwrap_or_else(|| panic!("{what} in {out}"));
    assert!(place("Queue 2") < place("First") && place("First") < place("Round the total") && place("Round the total") < place("Ideas 1"), "{out}");
    // No service runs here, and that is why nothing starts.
    assert!(good(&["on"]).contains("no service runs"));
    let out = good(&["set", "--slots", "3", "--day-cost", "4", "--task-cost", "2"]);
    assert!(out.contains("3 at once, 3 to review, manual mode") && out.contains("a task: 5.0M tokens or $2.00") && out.contains("or $4.00"), "{out}");
    // What was not named stays.
    assert!(good(&["set", "--task-tokens", "1000"]).contains("or $2.00"));
    let info: serde_json::Value = serde_json::from_str(&good(&["--json"])).unwrap();
    assert_eq!((&info["on"], &info["slots"], &info["tasks"][1]["id"]), (&true.into(), &3.into(), &"t3".into()), "{info}");

    assert!(good(&["ideas", "t3"]).contains("t3 is in Ideas") && good(&["done", "t1"]).contains("t1 is in Done"));
    good(&["remove", "t3"]);
    assert!(good(&["--all"]).contains("0 queued, 1 ideas"));
    assert!(good(&["--workspace", at("other").to_str().unwrap()]).lines().count() == 1, "that of another project");
    assert!(good(&["off"]).contains("Picking up is off"));
    let (ok, out) = run(&["queue", "t9"]);
    assert!(!ok && out.contains("t9"), "{out}");
}

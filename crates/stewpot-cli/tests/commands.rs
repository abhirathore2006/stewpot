//! `--command`: a command made of a prompt, started by a script (PLG-13).

use std::process::Command;

#[test]
fn a_script_starts_a_command() {
    let dir = tempfile::tempdir().unwrap();
    let at = |p: &str| dir.path().join(p);
    for d in ["data/commands", "ws"] {
        std::fs::create_dir_all(at(d)).unwrap();
    }
    std::fs::write(at("data/commands/release.md"), "---\ndescription: Makes a release\n---\nRelease $1 now.\n").unwrap();
    std::fs::write(at("script.json"), r#"{"steps": [{"text": "one"}, {"text": "two"}]}"#).unwrap();
    let run = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(at("data")).arg("--scratch-dir").arg(at("scratch")).arg("--fake-model").arg(at("script.json"));
        let o = c.args(args).current_dir(at("ws")).stdin(std::process::Stdio::null()).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    };
    let texts = |out: &str| -> Vec<String> {
        let all = out.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok());
        all.filter(|e| e["type"] == "turn.started" || e["type"] == "input.added").map(|e| e["text"].as_str().unwrap().into()).collect()
    };
    let new = ["run", "--json", "--acknowledge-no-sandbox"];
    let (ok, out) = run(&[&new[..], &["--command", "release", "1.4"]].concat());
    assert!(ok, "{out}");
    assert_eq!(texts(&out), ["/release 1.4", "[The user's own text for /release]\nRelease 1.4 now."]);
    // Also with nothing after the name, and in a session that is there.
    let (ok, out) = run(&["resume", "--json", "--command", "release"]);
    assert!(ok, "{out}");
    assert_eq!(texts(&out), ["/release", "[The user's own text for /release]\nRelease  now."]);
    // As plain text it is a message: a script may pass on what others wrote.
    let (ok, out) = run(&[&new[..], &["/release 1.4"]].concat());
    assert!(ok && texts(&out) == ["/release 1.4"], "{out}");
    let (ok, out) = run(&[&new[..], &["--command", "none"]].concat());
    assert!(!ok && out.contains("no such command"), "{out}");
}

//! An allow rule covers a call only when it covers everything the call does.

use stewpot_policy::*;

fn shell(cmds: &[&[&str]]) -> Action {
    Action {
        call_id: "c".into(),
        tool: "core.shell".into(),
        pipelines: cmds.iter().map(|c| vec![c.iter().map(|s| s.to_string()).collect()]).collect(),
        reads: vec![],
        writes: vec![],
        hosts: vec![],
        mcp: None,
        effect: Effect::Mutating,
    }
}

fn allows(rules: Vec<Matcher>, a: &Action) -> bool {
    let mut l = AllowList::new();
    for m in rules {
        l.add(Rule::new("r", Layer::User, m)).unwrap();
    }
    l.first_match(a).is_some()
}

fn cmd(p: &str) -> Matcher {
    Matcher::Command { program: p.into(), args: vec![] }
}

#[test]
fn every_command_needs_a_rule() {
    let both = shell(&[&["git", "status"], &["rm", "-rf", "x"]]);
    assert!(allows(vec![cmd("git")], &shell(&[&["git", "status"], &["git", "log"]])));
    assert!(!allows(vec![cmd("git")], &both));
    assert!(allows(vec![cmd("git"), cmd("rm")], &both));
    assert!(allows(vec![Matcher::Tool("core.shell".into())], &both));
    // A path rule does not allow running commands.
    let mut a = shell(&[&["rm", "/ws/a"]]);
    a.writes = vec!["/ws/a".into()];
    assert!(!allows(vec![Matcher::Write(PathPattern::Under("/ws".into()))], &a));
}

#[test]
fn every_path_needs_a_rule() {
    let mut a = shell(&[]);
    assert!(!allows(vec![Matcher::Path(PathPattern::Under("/ws".into()))], &a));
    a.reads = vec!["/ws/a".into()];
    a.writes = vec!["/ws/b".into()];
    assert!(allows(vec![Matcher::Path(PathPattern::Under("/ws".into()))], &a));
    assert!(!allows(vec![Matcher::Read(PathPattern::Under("/ws".into()))], &a));
    a.writes.push("/etc/x".into());
    assert!(!allows(vec![Matcher::Path(PathPattern::Under("/ws".into()))], &a));
}

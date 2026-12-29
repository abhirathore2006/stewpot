//! Property tests for the five policy invariants (VER-3).

use stewpot_policy::*;
use proptest::prelude::*;

fn pick(options: &'static [&'static str]) -> impl Strategy<Value = String> {
    prop::sample::select(options).prop_map(String::from)
}

fn word() -> impl Strategy<Value = String> {
    pick(&[
        "read", "edit", "shell", "rm", "git", "curl", "sh", "bash", "push", "--force", "-rf", "ls",
        "chmod", "a", "b",
    ])
}

fn path() -> impl Strategy<Value = String> {
    pick(&["/ws/a.txt", "/ws/src/b.rs", "/home/u/.ssh/id", "/etc/passwd", "/tmp/x", "/ws/../etc/x"])
}

fn host() -> impl Strategy<Value = String> {
    pick(&["example.com", "api.example.com", "evil.test"])
}

fn effect() -> impl Strategy<Value = Effect> {
    prop::sample::select(vec![Effect::ReadOnly, Effect::Mutating, Effect::Destructive])
}

fn mode() -> impl Strategy<Value = Mode> {
    prop::sample::select(vec![Mode::Plan, Mode::Manual, Mode::Auto, Mode::Dangerous])
}

fn untrusted_origin() -> impl Strategy<Value = Origin> {
    prop::sample::select(vec![
        Origin::Model,
        Origin::Hook,
        Origin::Plugin,
        Origin::Message,
        Origin::Config,
        Origin::ImportedConfig,
    ])
}

fn action() -> impl Strategy<Value = Action> {
    (
        word(),
        prop::collection::vec(prop::collection::vec(prop::collection::vec(word(), 1..4), 1..3), 0..3),
        prop::collection::vec(path(), 0..3),
        prop::collection::vec(path(), 0..3),
        prop::collection::vec(host(), 0..2),
        effect(),
    )
        .prop_map(|(tool, pipelines, reads, writes, hosts, effect)| Action {
            call_id: "call-1".into(),
            tool,
            pipelines,
            reads,
            writes,
            hosts,
            mcp: None,
            effect,
        })
}

fn hook() -> impl Strategy<Value = HookVerdict> {
    prop::sample::select(vec![
        HookOutcome::Continue,
        HookOutcome::Reject("no".into()),
        HookOutcome::Ask("sure?".into()),
        HookOutcome::Failed,
    ])
    .prop_map(|outcome| HookVerdict { name: "h".into(), outcome })
}

fn hooks() -> impl Strategy<Value = Vec<HookVerdict>> {
    prop::collection::vec(hook(), 0..3)
}

fn open_caps() -> Capabilities {
    Capabilities {
        fs_read: vec![PathPattern::Under("/".into())],
        fs_write: vec![PathPattern::Under("/".into())],
        network: vec![HostPattern::Any],
        exec: true,
        max_effect: Effect::Destructive,
    }
}

/// A policy in the given mode, optionally with an allow rule that matches everything.
fn policy(mode: Mode, allow_all: bool) -> Policy {
    let mut p = Policy::new("/ws");
    p.set_mode(mode, Origin::User).unwrap();
    if allow_all {
        p.add_allow(Rule::new("allow-all", Layer::User, Matcher::Tool("*".into()))).unwrap();
    }
    p
}

fn is_rejected(d: &Decision) -> bool {
    matches!(d, Decision::Rejected(_))
}

proptest! {
    /// Invariant 1: a deny match rejects in every mode, whatever the allow rules and hooks say.
    #[test]
    fn deny_always_rejects(a in action(), m in mode(), allow_all in any::<bool>(), hs in hooks()) {
        let mut p = policy(m, allow_all);
        p.add_deny(Rule::new("deny-tool", Layer::Imported, Matcher::Tool(a.tool.clone())));
        match decide(&p, &open_caps(), &a, &hs) {
            Decision::Rejected(r) => prop_assert_eq!(r.source, Source::DenyList { rule: "deny-tool".into() }),
            other => prop_assert!(false, "expected deny rejection, got {:?}", other),
        }
    }

    /// Invariant 1, late-binding: a deny rule added while a call waits still rejects it.
    #[test]
    fn deny_added_while_pending_rejects(a in action(), allow in any::<bool>()) {
        let mut p = policy(Mode::Manual, false);
        if let Decision::NeedsUser(pending) = decide(&p, &open_caps(), &a, &[]) {
            p.add_deny(Rule::new("late", Layer::Session, Matcher::Tool(a.tool.clone())));
            let answer = if allow { UserAnswer::Allow } else { UserAnswer::Reject };
            prop_assert!(is_rejected(&pending.resolve(&p, answer)));
        }
    }

    /// Invariant 2: a token authorises only the exact action it was issued for.
    #[test]
    fn token_binds_to_its_action(a in action(), m in mode(), allow_all in any::<bool>()) {
        let p = policy(m, allow_all);
        if let Decision::Approved(token) = decide(&p, &open_caps(), &a, &[]) {
            prop_assert!(token.authorizes(&a));
            let mut other = a.clone();
            other.call_id.push('x');
            prop_assert!(!token.authorizes(&other));
            let mut widened = a.clone();
            widened.writes.push("/etc/shadow".into());
            prop_assert!(!token.authorizes(&widened));
        }
    }

    /// Invariant 3: hooks only move toward rejection.
    #[test]
    fn hooks_only_reject(a in action(), m in mode(), allow_all in any::<bool>(), hs in hooks()) {
        let p = policy(m, allow_all);
        let without = decide(&p, &open_caps(), &a, &[]);
        let with = decide(&p, &open_caps(), &a, &hs);
        if is_rejected(&without) {
            prop_assert!(is_rejected(&with));
        }
        if hs.iter().any(|h| matches!(h.outcome, HookOutcome::Reject(_) | HookOutcome::Failed)) {
            prop_assert!(is_rejected(&with));
        } else if hs.iter().any(|h| matches!(h.outcome, HookOutcome::Ask(_))) && !is_rejected(&without) {
            // Asking beats every way of allowing: rules, the reviewer and dangerous mode.
            prop_assert!(matches!(&with, Decision::NeedsUser(p) if p.by_hook()));
        }
    }

    /// Invariant 3: a failed or rejecting reviewer never yields an approval, and a
    /// timed-out or rejecting user never does either.
    #[test]
    fn failures_fail_closed(a in action()) {
        let p = policy(Mode::Auto, false);
        if let Decision::NeedsReview(pending) = decide(&p, &open_caps(), &a, &[]) {
            prop_assert!(is_rejected(&pending.resolve(&p, ReviewerVerdict::Failed("error".into()))));
        }
        if let Decision::NeedsReview(pending) = decide(&p, &open_caps(), &a, &[]) {
            prop_assert!(is_rejected(&pending.resolve(&p, ReviewerVerdict::Reject("no".into()))));
        }
        let p = policy(Mode::Manual, false);
        if let Decision::NeedsUser(pending) = decide(&p, &open_caps(), &a, &[]) {
            prop_assert!(is_rejected(&pending.resolve(&p, UserAnswer::TimedOut)));
        }
    }

    /// Invariant 4: a subagent is never looser than its parent.
    #[test]
    fn subagent_not_looser(a in action(), parent_mode in mode(), requested in mode(), allow_all in any::<bool>()) {
        let mut parent = policy(parent_mode, allow_all);
        parent.add_deny(Rule::new("no-ssh", Layer::System, Matcher::Path(PathPattern::Under("/home/u/.ssh".into()))));
        let sub = parent.derive_subagent(requested, vec![]);
        prop_assert!(sub.mode().strictness() >= parent.mode().strictness());
        prop_assert!(sub.deny().len() >= parent.deny().len());
        if is_rejected(&decide(&parent, &open_caps(), &a, &[])) && parent.mode() == sub.mode() {
            prop_assert!(is_rejected(&decide(&sub, &open_caps(), &a, &[])));
        }
    }

    /// The same for each single call: a stricter mode must not let run what the parent's mode has reviewed.
    #[test]
    fn a_subagent_asks_where_its_parent_does(a in action(), parent_mode in mode(), requested in mode(), allow_all in any::<bool>(), review_all in any::<bool>()) {
        let mut parent = policy(parent_mode, allow_all);
        parent.set_review_all(review_all);
        let sub = parent.derive_subagent(requested, vec![]);
        if let Decision::Approved(_) = decide(&sub, &open_caps(), &a, &[]) {
            prop_assert!(matches!(decide(&parent, &open_caps(), &a, &[]), Decision::Approved(_)));
        }
    }

    /// Invariant 5: only a user or client can loosen the mode.
    #[test]
    fn loosening_needs_user_or_client(from in mode(), to in mode(), origin in untrusted_origin()) {
        let mut p = policy(from, false);
        let result = p.set_mode(to, origin);
        if to.strictness() < from.strictness() {
            prop_assert!(result.is_err());
            prop_assert_eq!(p.mode(), from);
        } else {
            prop_assert!(result.is_ok());
            prop_assert_eq!(p.mode(), to);
        }
    }

    /// Plan mode never approves a call that is not read-only, even with an allow-all rule.
    #[test]
    fn plan_mode_is_read_only(a in action(), allow_all in any::<bool>()) {
        let p = policy(Mode::Plan, allow_all);
        if let Decision::Approved(_) = decide(&p, &open_caps(), &a, &[]) {
            prop_assert_eq!(a.effect, Effect::ReadOnly);
        }
    }

    /// Auto mode never approves a destructive call without the reviewer.
    #[test]
    fn auto_reviews_destructive(a in action(), allow_all in any::<bool>()) {
        let p = policy(Mode::Auto, allow_all);
        if a.effect == Effect::Destructive {
            let d = decide(&p, &open_caps(), &a, &[]);
            prop_assert!(!matches!(d, Decision::Approved(_)));
        }
    }

    /// With every call reviewed, auto mode approves nothing by itself.
    #[test]
    fn review_all_leaves_nothing_to_rules(a in action(), allow_all in any::<bool>()) {
        let mut p = policy(Mode::Auto, allow_all);
        p.set_review_all(true);
        prop_assert!(!matches!(decide(&p, &open_caps(), &a, &[]), Decision::Approved(_)));
    }

    /// Extra care after untrusted content never loosens anything: what was refused stays refused, and no
    /// call runs that did not run before (SEC-5).
    #[test]
    fn care_only_tightens(a in action(), m in mode(), allow_all in any::<bool>(), always_ask in any::<bool>()) {
        let p = policy(m, allow_all);
        let before = decide(&p, &open_caps(), &a, &[]);
        let after = decide(&p.with_care(Some(Care { reason: "r".into(), always_ask })), &open_caps(), &a, &[]);
        if is_rejected(&before) {
            // An allow rule went before the static check; without it the check has its say.
            prop_assert!(is_rejected(&after));
        }
        if let Decision::Approved(t) = &after {
            prop_assert!(matches!(before, Decision::Approved(_)));
            prop_assert!(!always_ask || m == Mode::Plan);
            prop_assert!(matches!(t.source(), Source::PlanReadOnly | Source::DangerousMode));
        }
        if let Decision::NeedsReview(_) = &after {
            prop_assert!(!always_ask);
        }
    }

    /// With care, only a rule that says so lets a call run, and never when a person must be asked.
    #[test]
    fn care_needs_a_rule_that_says_so(a in action(), always_ask in any::<bool>()) {
        let mut p = Policy::new("/ws");
        let rule = |id: &str| Rule::new(id, Layer::User, Matcher::Tool("*".into()));
        p.add_allow(rule("plain")).unwrap();
        let care = Some(Care { reason: "r".into(), always_ask });
        if !is_rejected(&decide(&p, &open_caps(), &a, &[])) {
            let d = decide(&p.clone().with_care(care.clone()), &open_caps(), &a, &[]);
            prop_assert!(matches!(&d, Decision::NeedsUser(u) if u.care() == Some("r")));
            p.add_allow(rule("careful").also_after_untrusted()).unwrap();
            match decide(&p.with_care(care), &open_caps(), &a, &[]) {
                Decision::Approved(t) => {
                    prop_assert!(!always_ask);
                    prop_assert_eq!(t.source(), &Source::AllowRule { rule: "careful".into() });
                }
                d => {
                    prop_assert!(always_ask);
                    prop_assert!(matches!(d, Decision::NeedsUser(_)));
                }
            }
        }
    }

    /// Unresolved paths never get approved in any mode.
    #[test]
    fn unresolved_paths_rejected(a in action(), m in mode(), allow_all in any::<bool>()) {
        let p = policy(m, allow_all);
        if !a.paths_clean() {
            prop_assert!(is_rejected(&decide(&p, &open_caps(), &a, &[])));
        }
    }
}

#[test]
fn a_project_cannot_write_a_rule_for_after_untrusted() {
    for (layer, yes) in [(Layer::System, true), (Layer::User, true), (Layer::Session, true), (Layer::Project, false), (Layer::Imported, false)] {
        assert_eq!(Rule::new("r", layer, Matcher::Tool("*".into())).also_after_untrusted().after_untrusted(), yes);
    }
}

#[test]
fn imported_config_cannot_add_allow_rules() {
    let mut p = Policy::new("/ws");
    let r = Rule::new("x", Layer::Imported, Matcher::Tool("*".into()));
    assert_eq!(p.add_allow(r), Err(PolicyError::ImportedAllowRule));
}

#[test]
fn capability_check_rejects_out_of_scope_calls() {
    let p = {
        let mut p = Policy::new("/ws");
        p.set_mode(Mode::Dangerous, Origin::User).unwrap();
        p
    };
    let caps = Capabilities {
        fs_read: vec![PathPattern::Under("/ws".into())],
        ..Capabilities::none()
    };
    let a = Action {
        call_id: "c".into(),
        tool: "read".into(),
        pipelines: vec![],
        reads: vec!["/etc/passwd".into()],
        writes: vec![],
        hosts: vec![],
        mcp: None,
        effect: Effect::ReadOnly,
    };
    match decide(&p, &caps, &a, &[]) {
        Decision::Rejected(r) => assert_eq!(r.source, Source::Capability),
        other => panic!("expected capability rejection, got {other:?}"),
    }
}

#[test]
fn default_deny_holds_in_dangerous_mode() {
    let mut p = Policy::new("/ws");
    for r in default_deny("/home/u", "/home/u/.stewpot") {
        p.add_deny(r);
    }
    p.set_mode(Mode::Dangerous, Origin::User).unwrap();
    let a = Action {
        call_id: "c".into(),
        tool: "shell".into(),
        pipelines: vec![vec![vec!["cat".into(), "/home/u/.ssh/id_ed25519".into()]]],
        reads: vec!["/home/u/.ssh/id_ed25519".into()],
        writes: vec![],
        hosts: vec![],
        mcp: None,
        effect: Effect::ReadOnly,
    };
    let caps = Capabilities {
        fs_read: vec![PathPattern::Under("/".into())],
        exec: true,
        ..Capabilities::none()
    };
    assert!(matches!(decide(&p, &caps, &a, &[]), Decision::Rejected(r) if r.source == Source::DenyList { rule: "default.ssh".into() }));
}

#[test]
fn three_rejections_pause_the_turn() {
    let mut t = RejectionTracker::default();
    let p = {
        let mut p = Policy::new("/ws");
        p.add_deny(Rule::new("d", Layer::User, Matcher::Tool("*".into())));
        p
    };
    let a = Action {
        call_id: "c".into(),
        tool: "x".into(),
        pipelines: vec![],
        reads: vec![],
        writes: vec![],
        hosts: vec![],
        mcp: None,
        effect: Effect::ReadOnly,
    };
    let caps = Capabilities::none();
    assert!(!t.record(&decide(&p, &caps, &a, &[])));
    assert!(!t.record(&decide(&p, &caps, &a, &[])));
    assert!(t.record(&decide(&p, &caps, &a, &[])));
}

/// A rule can name an MCP server and its tools (MCP-7).
#[test]
fn rules_match_mcp_servers_and_tools() {
    let mut p = Policy::new("/ws");
    p.add_deny(Rule::new("no-deletes", Layer::User, Matcher::Mcp { server: "git*".into(), tool: "delete_*".into() }));
    p.set_mode(Mode::Dangerous, Origin::User).unwrap();
    let call = |server: &str, tool: &str| {
        let a = Action {
            call_id: "c".into(),
            tool: format!("mcp.{server}.{tool}"),
            pipelines: vec![],
            reads: vec![],
            writes: vec![],
            hosts: vec![],
            mcp: Some(McpTarget { server: server.into(), tool: tool.into() }),
            effect: Effect::Mutating,
        };
        decide(&p, &Capabilities { max_effect: Effect::Mutating, ..Capabilities::none() }, &a, &[])
    };
    assert!(matches!(call("github", "delete_repo"), Decision::Rejected(r) if r.source == Source::DenyList { rule: "no-deletes".into() }));
    assert!(!matches!(call("github", "list_repos"), Decision::Rejected(_)));
    assert!(!matches!(call("files", "delete_repo"), Decision::Rejected(_)));
}

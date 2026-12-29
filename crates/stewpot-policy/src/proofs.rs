//! Proofs of the rules everything else stands on (VER-5), for `cargo kani`. A normal build leaves them out.
//!
//! A test tries examples; these hold for every combination of facts, modes and answers. What they do not cover is how the
//! facts are found, such as whether a rule matches a path: that has property tests and fuzzing.

use crate::model::{Effect, Mode, Origin};
use crate::pipeline::Policy;
use crate::settle::{after, settle, After, Care, Facts, Hooks, Modes, Said, Step};

fn any_mode() -> Mode {
    match kani::any::<u8>() % 4 {
        0 => Mode::Plan,
        1 => Mode::Manual,
        2 => Mode::Auto,
        _ => Mode::Dangerous,
    }
}

fn any_modes() -> Modes {
    let mut m = Modes::default();
    for one in [Mode::Plan, Mode::Manual, Mode::Auto, Mode::Dangerous] {
        if kani::any() {
            m.add(one);
        }
    }
    m
}

fn any_hooks() -> Hooks {
    match kani::any::<u8>() % 3 {
        0 => Hooks::Nothing,
        1 => Hooks::Ask,
        _ => Hooks::Refuse,
    }
}

fn any_care() -> Care {
    match kani::any::<u8>() % 3 {
        0 => Care::None,
        1 => Care::Some,
        _ => Care::Person,
    }
}

fn any_facts() -> Facts {
    let effect = match kani::any::<u8>() % 3 {
        0 => Effect::ReadOnly,
        1 => Effect::Mutating,
        _ => Effect::Destructive,
    };
    Facts {
        denied: kani::any(),
        clean: kani::any(),
        fits: kani::any(),
        hooks: any_hooks(),
        allowed: kani::any(),
        danger: kani::any(),
        effect,
        review_all: kani::any(),
        care: any_care(),
    }
}

fn any_said() -> Said {
    match kani::any::<u8>() % 3 {
        0 => Said::Yes,
        1 => Said::No,
        _ => Said::Unsure,
    }
}

/// A deny-list match rejects in every mode, and also after a yes.
#[kani::proof]
fn a_deny_rule_rejects_whatever_else_is_said() {
    let f = Facts { denied: true, ..any_facts() };
    assert!(settle(f, any_mode(), any_modes()) == Step::Denied);
    assert!(after(true, any_said()) == After::Denied);
}

/// A call runs only when everything before the mode let it through, and one that waited only after a clear yes. That
/// nothing else can make a token is for the compiler to hold.
#[kani::proof]
fn a_call_runs_only_when_every_step_let_it() {
    let f = any_facts();
    if settle(f, any_mode(), any_modes()).weight() < 3 {
        assert!(!f.denied && f.clean && f.fits && f.hooks != Hooks::Refuse);
    }
    let (denied, said) = (kani::any(), any_said());
    assert!((after(denied, said) == After::Runs) == (!denied && said == Said::Yes));
}

/// What a hook says moves a decision only toward rejection.
#[kani::proof]
fn a_hook_only_makes_it_stricter() {
    let (f, mode, above) = (any_facts(), any_mode(), any_modes());
    let without = settle(Facts { hooks: Hooks::Nothing, ..f }, mode, above);
    assert!(settle(f, mode, above).weight() >= without.weight());
}

/// What a subagent may do, the session above it may too, whatever mode it asked for.
#[kani::proof]
fn a_subagent_is_never_looser() {
    let (f, parent, above) = (any_facts(), any_mode(), any_modes());
    let mut held = above;
    held.add(parent);
    // It may have more deny rules, and what it is asked about can differ in nothing else.
    let sub = Facts { denied: f.denied || kani::any(), ..f };
    assert!(settle(sub, any_mode(), held).weight() >= settle(f, parent, above).weight());
}

/// Only the user or a client of theirs switches to a less strict mode.
#[kani::proof]
fn a_looser_mode_comes_from_the_user() {
    let origin = match kani::any::<u8>() % 8 {
        0 => Origin::User,
        1 => Origin::Client,
        2 => Origin::Model,
        3 => Origin::Hook,
        4 => Origin::Plugin,
        5 => Origin::Message,
        6 => Origin::Config,
        _ => Origin::ImportedConfig,
    };
    let mut p = Policy::new(String::new());
    let (from, to) = (any_mode(), any_mode());
    let _ = p.set_mode(from, Origin::User);
    let _ = p.set_mode(to, origin);
    assert!(p.mode().strictness() >= from.strictness() || matches!(origin, Origin::User | Origin::Client));
}

/// Extra care after untrusted content only makes it stricter.
#[kani::proof]
fn care_only_makes_it_stricter() {
    let (f, mode, above) = (any_facts(), any_mode(), any_modes());
    // Fewer rules count then, never more.
    let careful = Facts { allowed: f.allowed && kani::any::<bool>(), ..f };
    let before = settle(Facts { care: Care::None, ..f }, mode, above);
    kani::assume(f.care != Care::Person || !careful.allowed);
    assert!(settle(careful, mode, above).weight() >= before.weight());
    // Where a person has to decide, nothing else does. Plan mode only reads.
    assert!(f.care != Care::Person || mode == Mode::Plan || settle(careful, mode, above).weight() >= 2);
}

/// Plan mode changes nothing, and auto mode leaves nothing destructive unseen.
#[kani::proof]
fn modes_keep_their_promise() {
    let (f, above) = (any_facts(), any_modes());
    assert!(f.effect == Effect::ReadOnly || settle(f, Mode::Plan, above).weight() == 3);
    assert!(f.effect != Effect::Destructive || settle(f, Mode::Auto, above).weight() > 0);
}

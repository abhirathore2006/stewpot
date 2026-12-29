//! The decision itself, on facts without texts, so that it can be proved for every case (VER-5, see `proofs.rs`).
//!
//! [`crate::decide`] finds the facts and says the outcome in words. Nothing here allocates or can fail.

use crate::model::{Effect, Mode};

/// What the hooks said, all together. The last ones win.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Hooks {
    Nothing,
    Ask,
    /// One refused, or failed.
    Refuse,
}

/// Everything a decision depends on, besides the mode.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Facts {
    /// A deny rule matches.
    pub denied: bool,
    /// Every path is resolved.
    pub clean: bool,
    /// The call is within what the tool declared.
    pub fits: bool,
    pub hooks: Hooks,
    /// An allow rule matches that counts for this call.
    pub allowed: bool,
    /// The static check of auto mode fires.
    pub danger: bool,
    pub effect: Effect,
    /// Auto mode sends every call to the reviewer.
    pub review_all: bool,
    pub care: Care,
}

/// Untrusted content is in the context, and the call is risky.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Care {
    None,
    /// The reviewer or a rule for that case may still decide.
    Some,
    /// A person decides in every mode.
    Person,
}

/// Modes, as a set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Modes([bool; 4]);

impl Modes {
    pub fn add(&mut self, m: Mode) {
        self.0[m.strictness() as usize] = true;
    }

    fn has(self, m: Mode) -> bool {
        self.0[m.strictness() as usize]
    }
}

/// How a call ends in one run of the pipeline, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Denied,
    NotClean,
    DoesNotFit,
    HookRefused,
    PlanMode,
    StaticCheck,
    HookAsks,
    AskUser,
    Review,
    PlanReadOnly,
    AllowRule,
    ReadOnlyAuto,
    Dangerous,
}

impl Step {
    /// How far it is from letting the call run, which only 0 does.
    pub fn weight(self) -> u8 {
        match self {
            Step::PlanReadOnly | Step::AllowRule | Step::ReadOnlyAuto | Step::Dangerous => 0,
            Step::Review => 1,
            Step::AskUser | Step::HookAsks => 2,
            Step::Denied | Step::NotClean | Step::DoesNotFit | Step::HookRefused | Step::PlanMode | Step::StaticCheck => 3,
        }
    }
}

/// The pipeline: deny list, capability check, hooks, allow rules, mode. `above` are modes of the sessions above this one,
/// which hold too (SUB-2).
pub(crate) fn settle(f: Facts, mode: Mode, above: Modes) -> Step {
    if f.denied {
        return Step::Denied;
    }
    // What is not resolved fails closed.
    if !f.clean {
        return Step::NotClean;
    }
    if !f.fits {
        return Step::DoesNotFit;
    }
    if f.hooks == Hooks::Refuse {
        return Step::HookRefused;
    }
    // A stricter mode does not ask in every case where a less strict one does: in manual mode an allow rule lets a
    // destructive call run, which auto mode has reviewed. So each has its say.
    let mut step = in_mode(f, mode);
    for m in [Mode::Dangerous, Mode::Auto, Mode::Manual, Mode::Plan] {
        if above.has(m) && in_mode(f, m).weight() > step.weight() {
            step = in_mode(f, m);
        }
    }
    if f.hooks == Hooks::Ask && step.weight() < 3 {
        return Step::HookAsks;
    }
    step
}

fn in_mode(f: Facts, mode: Mode) -> Step {
    match mode {
        Mode::Plan if f.effect == Effect::ReadOnly => Step::PlanReadOnly,
        Mode::Plan => Step::PlanMode,
        Mode::Manual if f.allowed => Step::AllowRule,
        Mode::Manual => Step::AskUser,
        // Destructive calls are always reviewed, even when an allow rule matches (POL-15).
        Mode::Auto if f.allowed && f.effect != Effect::Destructive && !f.review_all => Step::AllowRule,
        Mode::Auto if f.danger => Step::StaticCheck,
        Mode::Auto if f.care == Care::Person => Step::AskUser,
        Mode::Auto if f.effect == Effect::ReadOnly && !f.review_all && f.care == Care::None => Step::ReadOnlyAuto,
        Mode::Auto => Step::Review,
        Mode::Dangerous if f.care == Care::Person => Step::AskUser,
        Mode::Dangerous => Step::Dangerous,
    }
}

/// What a person or the reviewer said about a call that waited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Said {
    Yes,
    No,
    /// Only the reviewer can say this. Then the user is asked.
    Unsure,
}

/// Where that leads. The deny list is looked at again, in case it grew meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum After {
    Denied,
    Runs,
    Refused,
    AskUser,
}

pub(crate) fn after(denied: bool, said: Said) -> After {
    match said {
        _ if denied => After::Denied,
        Said::Yes => After::Runs,
        Said::No => After::Refused,
        Said::Unsure => After::AskUser,
    }
}

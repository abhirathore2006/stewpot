//! Policy engine for Stewpot.
//!
//! This crate decides whether a proposed tool call may run. It is pure: no I/O,
//! no async, no `unsafe`, no runtime dependencies (requirements VER-1, VER-2).
//! The host resolves paths, parses commands, runs hooks and calls the reviewer
//! model, then hands the results here.
//!
//! Invariants this crate is built to uphold (VER-3 in the requirements doc):
//! 1. A deny-list match rejects in every mode.
//! 2. No [`ApprovalToken`] exists without a pipeline run for that exact action.
//! 3. Hook and reviewer output can move a decision only toward rejection.
//! 4. A subagent's policy is never looser than its parent's.
//! 5. A switch to a less strict mode has a user or client origin.
//! 6. Extra care after untrusted content ([`Care`]) can move a decision only toward asking.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod danger;
mod model;
pub mod network;
mod pattern;
mod pipeline;
#[cfg(kani)]
mod proofs;
mod settle;

pub use danger::{default_deny, static_danger};
pub use model::{
    Action, AllowList, Capabilities, DenyList, Effect, Layer, Matcher, McpTarget, Mode, Origin,
    PolicyError, Rule,
};
pub use pattern::{glob_match, is_clean_abs, is_under, HostPattern, PathPattern};
pub use pipeline::{
    decide, ApprovalToken, Care, Decision, HookOutcome, HookVerdict, PendingReview, PendingUser, Policy,
    Rejection, RejectionTracker, ReviewerVerdict, Source, UserAnswer,
};

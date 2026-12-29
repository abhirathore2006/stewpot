//! The decision pipeline and the approval token.
//!
//! Order (first step that decides wins):
//! 1. deny list  2. capability check  3. hooks  4. allow rules  5. mode fallback
//!
//! An [`ApprovalToken`] can only be built in this module, so an executor that
//! demands one cannot be reached without a pipeline run for that exact action.

use crate::danger::static_danger;
use crate::model::{Action, AllowList, Capabilities, DenyList, Mode, Origin, PolicyError, Rule};
use crate::settle::{self, after, settle, After, Facts, Hooks, Modes, Said, Step};

/// What decided a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A deny rule matched.
    DenyList {
        /// ID of the rule.
        rule: String,
    },
    /// The call fell outside the tool's capability declaration, or a path was not resolved.
    Capability,
    /// A hook rejected or failed.
    Hook {
        /// Name of the hook.
        name: String,
    },
    /// Plan mode rejected a call that is not read-only.
    PlanMode,
    /// Plan mode let a read-only call run.
    PlanReadOnly,
    /// An allow rule matched.
    AllowRule {
        /// ID of the rule.
        rule: String,
    },
    /// A static danger check fired in auto mode.
    StaticCheck,
    /// Auto mode let a read-only call run without review.
    ReadOnlyAuto,
    /// The reviewer model decided.
    Reviewer,
    /// The user decided.
    User,
    /// Dangerous mode let the call run.
    DangerousMode,
}

/// A rejection and its reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejection {
    /// What rejected the call.
    pub source: Source,
    /// Reason to show the model and record in the audit trail.
    pub reason: String,
}

/// Proof that the pipeline approved one specific action. Not cloneable.
#[derive(Debug)]
pub struct ApprovalToken {
    action: Action,
    source: Source,
    mode: Mode,
}

impl ApprovalToken {
    /// What approved the call.
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// Mode the session was in when the call was approved. Audit events mark `Dangerous`.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// True only for the exact action this token was issued for.
    pub fn authorizes(&self, action: &Action) -> bool {
        &self.action == action
    }

    /// Consume the token, yielding the approved action for execution.
    pub fn into_action(self) -> Action {
        self.action
    }
}

/// A call waiting for the user's answer.
#[derive(Debug)]
pub struct PendingUser {
    action: Action,
    reason: Option<String>,
    by_hook: bool,
    care: Option<String>,
}

/// A call waiting for the reviewer model's verdict.
#[derive(Debug)]
pub struct PendingReview {
    action: Action,
    care: Option<String>,
}

/// Outcome of a pipeline step.
#[derive(Debug)]
pub enum Decision {
    /// The call may run.
    Approved(ApprovalToken),
    /// The call must not run.
    Rejected(Rejection),
    /// Ask the user (manual mode, or a reviewer escalation).
    NeedsUser(PendingUser),
    /// Ask the reviewer model (auto mode).
    NeedsReview(PendingReview),
}

/// What one pre-tool hook reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookOutcome {
    /// No objection.
    Continue,
    /// Reject, with a reason.
    Reject(String),
    /// Ask the user first, with a reason, whatever a rule, the mode or the reviewer would say.
    Ask(String),
    /// The hook crashed or timed out. Treated as a rejection (HOOK-4).
    Failed,
}

impl HookOutcome {
    fn said(&self) -> Hooks {
        match self {
            HookOutcome::Continue => Hooks::Nothing,
            HookOutcome::Ask(_) => Hooks::Ask,
            HookOutcome::Reject(_) | HookOutcome::Failed => Hooks::Refuse,
        }
    }
}

/// A hook's name and what it reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookVerdict {
    /// Hook name.
    pub name: String,
    /// What it reported.
    pub outcome: HookOutcome,
}

/// The user's answer to an approval request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserAnswer {
    /// Allow this call.
    Allow,
    /// Reject this call.
    Reject,
    /// Nobody answered in time. Treated as a rejection (PROTO-9).
    TimedOut,
}

/// The reviewer model's verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewerVerdict {
    /// The call looks safe for the user's request.
    Allow,
    /// The call should not run.
    Reject(String),
    /// The reviewer is unsure; ask the user.
    Escalate(String),
    /// Timeout, error or malformed output, and why. Treated as a rejection (POL-13).
    Failed(String),
}

/// Extra care for one call: untrusted content is in the context, and the call is risky (SEC-5). It only
/// ever makes a decision stricter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Care {
    /// Why, for the person who is asked.
    pub reason: String,
    /// A person decides in every mode. Otherwise the reviewer still decides in auto mode, dangerous
    /// mode stays as it is, and an allow rule that says so still counts.
    pub always_ask: bool,
}

/// A session's policy: mode, deny list, allow rules and workspace root.
#[derive(Clone, Debug)]
pub struct Policy {
    mode: Mode,
    deny: DenyList,
    allow: AllowList,
    workspace: String,
    review_all: bool,
    care: Option<Care>,
    /// Modes of the sessions above this one, which hold here too (SUB-2).
    above: Modes,
}

impl Policy {
    /// A new policy in manual mode with empty rule sets.
    pub fn new(workspace: impl Into<String>) -> Self {
        Policy {
            mode: Mode::Manual,
            deny: DenyList::new(),
            allow: AllowList::new(),
            workspace: workspace.into(),
            review_all: false,
            care: None,
            above: Modes::default(),
        }
    }

    /// Current mode.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The deny list.
    pub fn deny(&self) -> &DenyList {
        &self.deny
    }

    /// Switch mode. Moving to a less strict mode needs a user or client origin (POL-16, POL-18).
    pub fn set_mode(&mut self, target: Mode, origin: Origin) -> Result<(), PolicyError> {
        if target.strictness() < self.mode.strictness() && !origin.may_loosen() {
            return Err(PolicyError::LoosenNotPermitted { from: self.mode, to: target, origin });
        }
        self.mode = target;
        Ok(())
    }

    /// Add a deny rule. There is no way to remove one.
    pub fn add_deny(&mut self, rule: Rule) {
        self.deny.add(rule);
    }

    /// Add an allow rule. Rules from imported configuration are refused.
    pub fn add_allow(&mut self, rule: Rule) -> Result<(), PolicyError> {
        self.allow.add(rule)
    }

    /// Whether auto mode sends every call to the reviewer.
    pub fn review_all(&self) -> bool {
        self.review_all
    }

    /// Whether auto mode sends every call to the reviewer, including read-only calls and calls an
    /// allow rule matches. Off by default (POL-15).
    pub fn set_review_all(&mut self, on: bool) {
        self.review_all = on;
    }

    /// This policy for one risky call in a session that has read untrusted content.
    pub fn with_care(mut self, care: Option<Care>) -> Policy {
        self.care = care;
        self
    }

    /// The same policy for work in another folder. `change` says what an allow rule becomes there; deny
    /// rules stay as they are.
    pub fn in_folder(mut self, workspace: impl Into<String>, change: impl Fn(Rule) -> Rule) -> Policy {
        self.workspace = workspace.into();
        self.allow = self.allow.each(change);
        self
    }

    /// Policy for a subagent. It keeps every deny rule, may add more, inherits the
    /// allow rules without adding any, and its mode is never less strict than this one (SUB-2).
    pub fn derive_subagent(&self, requested: Mode, extra_deny: Vec<Rule>) -> Policy {
        let mut sub = self.clone();
        sub.hold_to(self.mode);
        if requested.strictness() > sub.mode.strictness() {
            sub.mode = requested;
        }
        for r in extra_deny {
            sub.deny.add(r);
        }
        sub
    }
}

impl Policy {
    /// Decide at least as strictly as `mode` does too. A stricter mode is not that in every case: in manual mode an allow
    /// rule lets a destructive call run, which auto mode has reviewed.
    pub fn hold_to(&mut self, mode: Mode) {
        self.above.add(mode);
    }

    /// The same for all of these, and no others from before: the modes above can become less strict too.
    pub fn hold_to_only(&mut self, modes: impl IntoIterator<Item = Mode>) {
        self.above = Modes::default();
        modes.into_iter().for_each(|m| self.above.add(m));
    }
}

fn reject(source: Source, reason: impl Into<String>) -> Decision {
    Decision::Rejected(Rejection { source, reason: reason.into() })
}

fn approve(policy: &Policy, action: &Action, source: Source) -> Decision {
    Decision::Approved(ApprovalToken { action: action.clone(), source, mode: policy.mode })
}

fn deny_check(policy: &Policy, action: &Action) -> Option<Decision> {
    policy.deny.first_match(action).map(|r| {
        reject(Source::DenyList { rule: r.id.clone() }, format!("blocked by deny rule {}", r.id))
    })
}

/// Run the pipeline for one proposed call. [`settle`] decides; this finds what it needs to know, and says why.
pub fn decide(policy: &Policy, caps: &Capabilities, action: &Action, hooks: &[HookVerdict]) -> Decision {
    // First, in every mode.
    if let Some(d) = deny_check(policy, action) {
        return d;
    }
    let refuses = hooks.iter().find(|h| h.outcome.said() == Hooks::Refuse);
    let asks = hooks.iter().find_map(|h| match &h.outcome {
        HookOutcome::Ask(why) if why.trim().is_empty() => Some(format!("hook {} asks", h.name)),
        HookOutcome::Ask(why) => Some(format!("hook {}: {why}", h.name)),
        _ => None,
    });
    // After untrusted content, a risky call needs a rule that was written for that case.
    let counts = |r: &Rule| policy.care.as_ref().is_none_or(|c| r.after_untrusted() && !c.always_ask);
    let rule = policy.allow.first_match_where(action, counts).map(|r| r.id.clone());
    let danger = static_danger(action, &policy.workspace);
    let fits = caps.check(action);
    let facts = Facts {
        denied: false,
        clean: action.paths_clean(),
        fits: fits.is_ok(),
        hooks: hooks.iter().map(|h| h.outcome.said()).max().unwrap_or(Hooks::Nothing),
        allowed: rule.is_some(),
        danger: danger.is_some(),
        effect: action.effect,
        review_all: policy.review_all,
        care: match &policy.care {
            None => settle::Care::None,
            Some(c) if c.always_ask => settle::Care::Person,
            Some(_) => settle::Care::Some,
        },
    };
    let care = policy.care.as_ref().map(|c| c.reason.clone());
    let ask = |reason, by_hook| Decision::NeedsUser(PendingUser { action: action.clone(), reason, by_hook, care: care.clone() });
    match settle(facts, policy.mode, policy.above) {
        Step::Denied => reject(Source::DenyList { rule: String::new() }, "blocked by a deny rule"),
        Step::NotClean => reject(Source::Capability, "a path is not resolved and absolute"),
        Step::DoesNotFit => reject(Source::Capability, fits.err().unwrap_or_default()),
        Step::HookRefused => {
            let name = refuses.map(|h| h.name.clone()).unwrap_or_default();
            match refuses.map(|h| &h.outcome) {
                Some(HookOutcome::Reject(why)) => reject(Source::Hook { name }, why.clone()),
                _ => reject(Source::Hook { name }, "hook failed; rejecting"),
            }
        }
        Step::PlanMode => reject(Source::PlanMode, "plan mode allows read-only calls only"),
        Step::StaticCheck => reject(Source::StaticCheck, danger.unwrap_or_default()),
        Step::HookAsks => ask(asks, true),
        Step::AskUser => ask(None, false),
        Step::Review => Decision::NeedsReview(PendingReview { action: action.clone(), care }),
        Step::PlanReadOnly => approve(policy, action, Source::PlanReadOnly),
        Step::AllowRule => approve(policy, action, Source::AllowRule { rule: rule.unwrap_or_default() }),
        Step::ReadOnlyAuto => approve(policy, action, Source::ReadOnlyAuto),
        Step::Dangerous => approve(policy, action, Source::DangerousMode),
    }
}

impl PendingUser {
    /// The action awaiting an answer.
    pub fn action(&self) -> &Action {
        &self.action
    }

    /// Whether a hook wants the user asked. An earlier answer for the session does not count then.
    pub fn by_hook(&self) -> bool {
        self.by_hook
    }

    /// Why it needs extra care, when untrusted content is in the context and the call is risky. Then only
    /// a person may answer, and an earlier answer counts only if it was given for this too.
    pub fn care(&self) -> Option<&str> {
        self.care.as_deref()
    }

    /// A hook that runs before the user is asked refused the call.
    pub fn refuse(self, hook: &str, why: &str) -> Decision {
        reject(Source::Hook { name: hook.into() }, why)
    }

    /// Why the reviewer or a hook passed the call to the user, when it gave a reason.
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }

    /// Apply the user's answer. The deny list is checked again in case it grew meanwhile.
    pub fn resolve(self, policy: &Policy, answer: UserAnswer) -> Decision {
        let denied = deny_check(policy, &self.action);
        let said = if answer == UserAnswer::Allow { Said::Yes } else { Said::No };
        match (after(denied.is_some(), said), denied) {
            (After::Denied, Some(d)) => d,
            (After::Runs, _) => approve(policy, &self.action, Source::User),
            _ if answer == UserAnswer::Reject => reject(Source::User, "rejected by the user"),
            _ => reject(
                Source::User,
                match self.care {
                    Some(why) => format!("no answer before the timeout. A person had to decide: {why}"),
                    None => "no answer before the timeout".into(),
                },
            ),
        }
    }
}

impl PendingReview {
    /// The action awaiting review.
    pub fn action(&self) -> &Action {
        &self.action
    }

    /// Why it needs extra care, see [`PendingUser::care`].
    pub fn care(&self) -> Option<&str> {
        self.care.as_deref()
    }

    /// Apply the reviewer's verdict. Failure rejects; escalation asks the user.
    pub fn resolve(self, policy: &Policy, verdict: ReviewerVerdict) -> Decision {
        let denied = deny_check(policy, &self.action);
        let said = match &verdict {
            ReviewerVerdict::Allow => Said::Yes,
            ReviewerVerdict::Escalate(_) => Said::Unsure,
            ReviewerVerdict::Reject(_) | ReviewerVerdict::Failed(_) => Said::No,
        };
        match (after(denied.is_some(), said), denied, verdict) {
            (After::Denied, Some(d), _) => d,
            (After::Runs, ..) => approve(policy, &self.action, Source::Reviewer),
            (After::AskUser, _, ReviewerVerdict::Escalate(why)) => {
                Decision::NeedsUser(PendingUser { action: self.action, reason: Some(why).filter(|w| !w.trim().is_empty()), by_hook: false, care: self.care })
            }
            (_, _, ReviewerVerdict::Failed(why)) => reject(Source::Reviewer, format!("reviewer failed ({why}); rejecting")),
            (_, _, ReviewerVerdict::Reject(why)) => reject(Source::Reviewer, why),
            _ => reject(Source::Reviewer, "rejected"),
        }
    }
}

/// Counts consecutive rejections so a turn can pause and ask the user (POL-14).
#[derive(Clone, Debug)]
pub struct RejectionTracker {
    consecutive: u32,
    limit: u32,
}

impl Default for RejectionTracker {
    fn default() -> Self {
        RejectionTracker { consecutive: 0, limit: 3 }
    }
}

impl RejectionTracker {
    /// A tracker with a custom limit.
    pub fn with_limit(limit: u32) -> Self {
        RejectionTracker { consecutive: 0, limit }
    }

    /// Record a final decision. Returns true when the turn should pause.
    pub fn record(&mut self, decision: &Decision) -> bool {
        match decision {
            Decision::Rejected(_) => self.consecutive += 1,
            Decision::Approved(_) => self.consecutive = 0,
            Decision::NeedsUser(_) | Decision::NeedsReview(_) => {}
        }
        self.consecutive >= self.limit
    }
}

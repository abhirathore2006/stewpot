//! Data model: actions, effects, modes, rules and capability declarations.

use crate::pattern::{glob_match, is_clean_abs, HostPattern, PathPattern};

/// What a tool call does to the world, from least to most severe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Effect {
    /// Reads only.
    ReadOnly,
    /// Changes state in a recoverable way.
    Mutating,
    /// Changes state in a way that may not be recoverable.
    Destructive,
}

/// Permission mode of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Read-only tools run; mutating calls are rejected.
    Plan,
    /// Unmatched calls ask the user.
    Manual,
    /// Unmatched calls go to the reviewer model.
    Auto,
    /// Unmatched calls run. The deny list still applies.
    Dangerous,
}

impl Mode {
    /// Higher is stricter. Used to decide whether a mode switch loosens policy.
    pub fn strictness(self) -> u8 {
        match self {
            Mode::Plan => 3,
            Mode::Manual => 2,
            Mode::Auto => 1,
            Mode::Dangerous => 0,
        }
    }
}

/// Who is asking for a change to policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The human user.
    User,
    /// An authenticated client holding the mode scope.
    Client,
    /// The model.
    Model,
    /// A hook.
    Hook,
    /// A plugin.
    Plugin,
    /// A message from another session or agent.
    Message,
    /// The harness's own configuration files.
    Config,
    /// Configuration imported from another harness.
    ImportedConfig,
}

impl Origin {
    /// Only a user or client may move policy to a less strict state (POL-18).
    pub fn may_loosen(self) -> bool {
        matches!(self, Origin::User | Origin::Client)
    }
}

/// Configuration layer a rule came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    /// Administrator level.
    System,
    /// The user's own config.
    User,
    /// The project's config.
    Project,
    /// Added during the session.
    Session,
    /// Imported from another harness's files.
    Imported,
}

/// An MCP server and tool pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpTarget {
    /// Server name.
    pub server: String,
    /// Tool name on that server.
    pub tool: String,
}

/// A proposed tool call, with every resource it will touch already resolved by the host.
///
/// `pipelines` holds each shell pipeline as its stages, and each stage as an argv.
/// Nested shells (`bash -c "..."`) must be parsed by the host and added as further pipelines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    /// Unique ID of this call.
    pub call_id: String,
    /// Namespaced tool name.
    pub tool: String,
    /// Parsed commands: pipelines of stages of argv.
    pub pipelines: Vec<Vec<Vec<String>>>,
    /// Resolved absolute paths that will be read.
    pub reads: Vec<String>,
    /// Resolved absolute paths that will be written.
    pub writes: Vec<String>,
    /// Hosts that will be contacted.
    pub hosts: Vec<String>,
    /// MCP target, when the call goes to an MCP server.
    pub mcp: Option<McpTarget>,
    /// Declared effect of this call.
    pub effect: Effect,
}

impl Action {
    /// Every argv in the action, across all pipelines.
    pub fn commands(&self) -> impl Iterator<Item = &Vec<String>> {
        self.pipelines.iter().flatten()
    }

    /// True when every path is absolute and free of `.`/`..` segments.
    pub fn paths_clean(&self) -> bool {
        self.reads.iter().chain(self.writes.iter()).all(|p| is_clean_abs(p))
    }
}

/// File name of a program path: `/usr/bin/rm` gives `rm`.
pub(crate) fn program_name(argv0: &str) -> &str {
    argv0.rsplit('/').next().unwrap_or(argv0)
}

/// One condition a rule tests against an action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Matcher {
    /// Tool name glob.
    Tool(String),
    /// A command whose program matches `program` (full path or file name) and whose
    /// arguments contain a match for every glob in `args`.
    Command {
        /// Glob over the program.
        program: String,
        /// Globs that must each match at least one argument.
        args: Vec<String>,
    },
    /// A path that is read.
    Read(PathPattern),
    /// A path that is written.
    Write(PathPattern),
    /// A path that is read or written.
    Path(PathPattern),
    /// A host that is contacted.
    Host(HostPattern),
    /// An MCP server and tool, both globs.
    Mcp {
        /// Glob over the server name.
        server: String,
        /// Glob over the tool name.
        tool: String,
    },
}

impl Matcher {
    /// Whether this is a command rule that matches `argv`.
    fn matches_command(&self, argv: &[String]) -> bool {
        let (Matcher::Command { program, args }, Some(prog)) = (self, argv.first()) else { return false };
        (glob_match(program, prog) || glob_match(program, program_name(prog)))
            && args.iter().all(|g| argv.iter().skip(1).any(|arg| glob_match(g, arg)))
    }

    /// Whether the action triggers this matcher, for a rule that denies: one part of it is enough.
    pub fn matches(&self, a: &Action) -> bool {
        match self {
            Matcher::Tool(g) => glob_match(g, &a.tool),
            Matcher::Command { .. } => a.commands().any(|argv| self.matches_command(argv)),
            Matcher::Read(p) => a.reads.iter().any(|x| p.closes(x)),
            Matcher::Write(p) => a.writes.iter().any(|x| p.closes(x)),
            Matcher::Path(p) => a.reads.iter().chain(a.writes.iter()).any(|x| p.closes(x)),
            Matcher::Host(h) => a.hosts.iter().any(|x| h.matches(x)),
            Matcher::Mcp { server, tool } => a
                .mcp
                .as_ref()
                .is_some_and(|m| glob_match(server, &m.server) && glob_match(tool, &m.tool)),
        }
    }
}

/// A named rule from one configuration layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    /// Stable identifier, reported in decisions and the audit trail.
    pub id: String,
    /// Layer the rule came from.
    pub layer: Layer,
    /// Condition.
    pub matcher: Matcher,
    /// For an allow rule: it also counts for a risky call after untrusted content was read (SEC-5).
    /// Only the user's side may say so, see [`Rule::also_after_untrusted`].
    after_untrusted: bool,
}

impl Rule {
    /// Build a rule.
    pub fn new(id: impl Into<String>, layer: Layer, matcher: Matcher) -> Self {
        Rule { id: id.into(), layer, matcher, after_untrusted: false }
    }

    /// Let an allow rule count for risky calls after untrusted content was read. Rules of a project or of
    /// imported configuration cannot say this, and stay as they are.
    pub fn also_after_untrusted(mut self) -> Self {
        self.after_untrusted = matches!(self.layer, Layer::System | Layer::User | Layer::Session);
        self
    }

    /// Whether it counts for risky calls after untrusted content was read.
    pub fn after_untrusted(&self) -> bool {
        self.after_untrusted
    }
}

/// The deny list. Rules can be added and never removed (POL-6).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DenyList {
    rules: Vec<Rule>,
}

impl DenyList {
    /// An empty deny list.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a rule. Any layer may add a deny rule, including imported config.
    pub fn add(&mut self, rule: Rule) {
        self.rules.push(rule);
    }

    /// First rule the action matches, if any.
    pub fn first_match(&self, a: &Action) -> Option<&Rule> {
        self.rules.iter().find(|r| r.matcher.matches(a))
    }

    /// Number of rules.
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// True when there are no rules.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

/// Errors from changing policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyError {
    /// Imported configuration tried to add an allow rule (XH-10).
    ImportedAllowRule,
    /// A switch to a less strict mode did not come from a user or client (POL-18).
    LoosenNotPermitted {
        /// Current mode.
        from: Mode,
        /// Requested mode.
        to: Mode,
        /// Who asked.
        origin: Origin,
    },
}

/// Allow rules. Imported configuration cannot add to them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AllowList {
    rules: Vec<Rule>,
}

impl AllowList {
    /// An empty allow list.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a rule, refusing rules from imported configuration.
    pub fn add(&mut self, rule: Rule) -> Result<(), PolicyError> {
        if rule.layer == Layer::Imported {
            return Err(PolicyError::ImportedAllowRule);
        }
        self.rules.push(rule);
        Ok(())
    }

    /// The list with every rule changed.
    pub(crate) fn each(self, change: impl Fn(Rule) -> Rule) -> Self {
        AllowList { rules: self.rules.into_iter().map(change).collect() }
    }

    /// A rule that allows the action, if the rules cover everything it does.
    ///
    /// A deny rule fires when any part of an action matches; an allow rule must not. A
    /// tool or MCP rule covers the whole call. Otherwise, a call that runs commands
    /// needs a command rule for each one, and any other call needs a rule for every
    /// path and host it touches. So allowing `git` does not allow `git status; rm x`.
    pub fn first_match(&self, a: &Action) -> Option<&Rule> {
        self.first_match_where(a, |_| true)
    }

    /// [`Self::first_match`], as if the list held only the rules for which `counts` is true.
    pub(crate) fn first_match_where(&self, a: &Action, counts: impl Fn(&Rule) -> bool) -> Option<&Rule> {
        let whole = |r: &&Rule| counts(r) && matches!(r.matcher, Matcher::Tool(_) | Matcher::Mcp { .. }) && r.matcher.matches(a);
        if let Some(r) = self.rules.iter().find(whole) {
            return Some(r);
        }
        if a.mcp.is_some() {
            return None;
        }
        let find = |f: &dyn Fn(&Matcher) -> bool| self.rules.iter().find(|r| counts(r) && f(&r.matcher));
        let mut parts: Vec<Option<&Rule>> = vec![];
        if a.pipelines.is_empty() {
            for x in &a.reads {
                parts.push(find(&|m| matches!(m, Matcher::Read(p) | Matcher::Path(p) if p.matches(x))));
            }
            for x in &a.writes {
                parts.push(find(&|m| matches!(m, Matcher::Write(p) | Matcher::Path(p) if p.matches(x))));
            }
            for x in &a.hosts {
                parts.push(find(&|m| matches!(m, Matcher::Host(h) if h.matches(x))));
            }
        } else {
            for argv in a.commands() {
                parts.push(find(&|m| m.matches_command(argv)));
            }
        }
        let covering: Option<Vec<&Rule>> = parts.into_iter().collect();
        covering?.first().copied()
    }
}

/// What a tool declared it may do. A call outside this is rejected (TOOL-5, POL step 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Paths the tool may read.
    pub fs_read: Vec<PathPattern>,
    /// Paths the tool may write.
    pub fs_write: Vec<PathPattern>,
    /// Hosts the tool may contact.
    pub network: Vec<HostPattern>,
    /// Whether the tool may start processes.
    pub exec: bool,
    /// Most severe effect the tool may have.
    pub max_effect: Effect,
}

impl Capabilities {
    /// A declaration that permits nothing.
    pub fn none() -> Self {
        Capabilities {
            fs_read: vec![],
            fs_write: vec![],
            network: vec![],
            exec: false,
            max_effect: Effect::ReadOnly,
        }
    }

    /// Check that the action stays inside this declaration.
    pub fn check(&self, a: &Action) -> Result<(), String> {
        if a.effect > self.max_effect {
            return Err(format!("effect {:?} exceeds declared {:?}", a.effect, self.max_effect));
        }
        if !self.exec && a.commands().next().is_some() {
            return Err("tool did not declare process execution".into());
        }
        if let Some(p) = a.reads.iter().find(|p| !self.fs_read.iter().any(|s| s.matches(p))) {
            return Err(format!("read outside declared scope: {p}"));
        }
        if let Some(p) = a.writes.iter().find(|p| !self.fs_write.iter().any(|s| s.matches(p))) {
            return Err(format!("write outside declared scope: {p}"));
        }
        if let Some(h) = a.hosts.iter().find(|h| !self.network.iter().any(|s| s.matches(h))) {
            return Err(format!("host outside declared scope: {h}"));
        }
        Ok(())
    }
}

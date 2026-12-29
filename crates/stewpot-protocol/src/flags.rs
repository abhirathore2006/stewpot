//! The feature-flag registry (FLG-1, FLG-2).
//!
//! Every new capability ships behind a named flag with a declared stage. Security
//! controls are never flags (FLG-5): authentication, the deny list, the policy
//! pipeline, sandbox enforcement and redaction have no switch.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Release stage of a flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FlagStage {
    /// Off by default. Project and imported config cannot turn it on (FLG-4).
    Experimental,
    /// Tested in both states in CI (FLG-10).
    Beta,
    /// On; the flag is removed within two releases.
    Stable,
    /// Going away.
    Deprecated,
}

/// A flag definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FlagDef {
    /// Name, namespaced with dots.
    pub name: String,
    /// What it controls.
    pub description: String,
    /// Stage.
    pub stage: FlagStage,
    /// Default value.
    pub default: bool,
    /// Owner.
    pub owner: String,
    /// Release by which the flag should be removed.
    pub remove_by: String,
}

/// A flag's resolved value in a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FlagState {
    /// Name.
    pub name: String,
    /// Resolved value.
    pub enabled: bool,
    /// Stage.
    pub stage: FlagStage,
    /// True when an administrator locked it.
    #[serde(default)]
    pub locked: bool,
}

fn def(name: &str, description: &str, stage: FlagStage, default: bool) -> FlagDef {
    FlagDef {
        name: name.into(),
        description: description.into(),
        stage,
        default,
        owner: "core".into(),
        remove_by: "1.0".into(),
    }
}

/// Every flag this build knows. A flag is listed only once the code it controls exists, so a
/// session never reports a capability it lacks. Experimental flags default to off (FLG-2).
pub fn registry() -> Vec<FlagDef> {
    use FlagStage::*;
    vec![
        def("context.compaction", "Compact the context when it passes the threshold", Beta, true),
        def("tools.parallel", "Run parallel-safe tool calls concurrently", Beta, true),
        def("tools.code_mode", "Let the model write scripts that call tools", Experimental, false),
        def("tools.search", "Show large tool catalogues on demand through a search tool", Experimental, false),
        def("mcp.client", "Connect to MCP servers", Beta, true),
        def("mcp.shared_instances", "Share one instance of a global MCP server across sessions", Beta, true),
        def("mcp.pages", "Show the pages that MCP servers bring for the results of their tools", Beta, true),
        def("skills", "Discover and load Agent Skills", Beta, true),
        def("memory", "Cross-session memory store and tools", Beta, true),
        def("import.cross_harness", "Read configuration and skills written for other harnesses", Beta, true),
        def("subagents", "Sessions of their own that the agent starts for parts of the work", Beta, true),
        def("artifacts", "Files agents keep with versions, that the user can publish", Beta, true),
        def("messaging", "Cross-session messaging", Beta, true),
        def("timers", "Agent timers", Beta, true),
        def("schedules", "Schedules in service mode", Beta, true),
        def("checkpoints", "Snapshot files before edits and allow rewind", Beta, true),
        def("lsp", "Use the language servers of the configuration: errors after a change, and a tool to look things up", Beta, true),
        def("checks", "Run the project's own checks before the agent is done", Beta, true),
        def("setup", "Prepare new copies of a project with the commands the configuration names", Beta, true),
        def("adapters.acp", "ACP server adapter", Experimental, false),
        def("adapters.a2a", "A2A adapter", Experimental, false),
        def("adapters.ag_ui", "AG-UI event adapter", Experimental, false),
        def("adapters.mcp", "Stewpot as an MCP server", Experimental, false),
    ]
}

/// The flag that a method belongs to (FLG-8). While it is off, the method is not among those that `initialize` names, and
/// calls are refused. What the user has from before stays within reach: the list of schedules, and pausing or deleting one.
pub fn of_method(name: &str) -> Option<&'static str> {
    Some(match name {
        "mcp/page" | "mcp/page_call" => "mcp.pages",
        "schedule/create" | "schedule/update" | "schedule/preview" | "schedule/resume" | "schedule/run" => "schedules",
        _ => return None,
    })
}

/// The flag that a type of event belongs to (FLG-8). A session in which it is off writes none. Events are not here that can come
/// with the flag off too, such as `checks.finished` for a check that the administrator locked.
pub fn of_event(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "checkpoint.created" => "checkpoints",
        "context.compacted" => "context.compaction",
        "skill.loaded" => "skills",
        "subagent.started" => "subagents",
        "timer.set" | "timer.fired" => "timers",
        _ => return None,
    })
}

/// Where a flag value came from. Lower layers are listed first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FlagSource {
    /// System config.
    System,
    /// User config.
    User,
    /// Imported config: may only turn flags off.
    Imported,
    /// Project config: may only turn flags off (FLG-4), also one that the user turned on.
    Project,
    /// Environment variable.
    Env,
    /// CLI option.
    Cli,
    /// SDK session option.
    Session,
}

/// A request to set a flag.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FlagSetting {
    /// Flag name.
    pub name: String,
    /// Requested value.
    pub enabled: bool,
    /// Where it came from.
    pub source: FlagSource,
}

/// How the names of flags of plugins begin: `plugin.NAME.FLAG` (FLG-13).
pub const PLUGIN: &str = "plugin.";

/// The environment variable that sets flags, such as `skills=off, tools.search`.
pub const ENV: &str = "STEWPOT_FLAGS";

/// Read what [`ENV`] holds: names with `on` or `off`, and a name alone is on.
pub fn from_env(text: &str) -> Result<Vec<FlagSetting>, String> {
    let known = registry();
    let one = |t: &str| {
        let (name, value) = t.split_once('=').map_or((t, "on"), |(n, v)| (n.trim(), v.trim()));
        let enabled = match value {
            "on" | "true" | "1" => true,
            "off" | "false" | "0" => false,
            v => return Err(format!("{ENV}: {name} can be on or off, not {v:?}")),
        };
        // Which plugins there are is not known here. A session reports those that none has.
        if !known.iter().any(|d| d.name == name) && !name.starts_with(PLUGIN) {
            return Err(format!("{ENV}: there is no feature {name:?}"));
        }
        Ok(FlagSetting { name: name.into(), enabled, source: FlagSource::Env })
    };
    text.split(',').map(str::trim).filter(|t| !t.is_empty()).map(one).collect()
}

/// Resolve flag values. `locked` names flags an administrator pinned to their
/// system value. Unknown names are returned in the second list (FLG-7).
pub fn resolve(settings: &[FlagSetting], locked: &[String]) -> (Vec<FlagState>, Vec<String>) {
    resolve_in(&registry(), settings, locked)
}

/// The same with other flags than those of this build, such as those of plugins (FLG-13).
pub fn resolve_in(reg: &[FlagDef], settings: &[FlagSetting], locked: &[String]) -> (Vec<FlagState>, Vec<String>) {
    let mut unknown = vec![];
    for s in settings {
        if !reg.iter().any(|d| d.name == s.name) && !unknown.contains(&s.name) {
            unknown.push(s.name.clone());
        }
    }
    let states = reg
        .iter()
        .map(|d| {
            let is_locked = locked.contains(&d.name);
            let mut value = d.default;
            let mut ordered: Vec<&FlagSetting> = settings.iter().filter(|s| s.name == d.name).collect();
            ordered.sort_by_key(|s| s.source);
            for s in ordered {
                if is_locked && s.source != FlagSource::System {
                    continue;
                }
                let weak = matches!(s.source, FlagSource::Project | FlagSource::Imported);
                if weak && s.enabled {
                    // Project and imported config may turn flags off, never on.
                    continue;
                }
                value = s.enabled;
            }
            FlagState { name: d.name.clone(), enabled: value, stage: d.stage, locked: is_locked }
        })
        .collect();
    (states, unknown)
}

/// Give a session the values that were recorded for it (FLG-7). Flags that are newer than the record keep the value in
/// `states`, and so do locked ones: what an administrator locked holds for old sessions too. The recorded flags that no
/// longer exist are returned.
pub fn as_recorded(states: &mut [FlagState], recorded: &[FlagState]) -> Vec<FlagState> {
    let mut gone = vec![];
    for was in recorded {
        match states.iter_mut().find(|s| s.name == was.name) {
            Some(s) if s.locked => {}
            Some(s) => s.enabled = was.enabled,
            None => gone.push(was.clone()),
        }
    }
    gone
}

/// Look up a resolved flag.
pub fn is_on(states: &[FlagState], name: &str) -> bool {
    states.iter().any(|s| s.name == name && s.enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(name: &str, enabled: bool, source: FlagSource) -> FlagSetting {
        FlagSetting { name: name.into(), enabled, source }
    }

    #[test]
    fn experimental_defaults_off() {
        for d in registry() {
            if d.stage == FlagStage::Experimental {
                assert!(!d.default, "{} must default off", d.name);
            }
        }
    }

    #[test]
    fn project_cannot_enable_experimental() {
        let (s, _) = resolve(&[set("adapters.acp", true, FlagSource::Project)], &[]);
        assert!(!is_on(&s, "adapters.acp"));
        let (s, _) = resolve(&[set("adapters.acp", true, FlagSource::User)], &[]);
        assert!(is_on(&s, "adapters.acp"));
    }

    #[test]
    fn the_environment_goes_before_files_and_after_options() {
        let env = from_env(" skills=off, tools.search ,, lsp = 0").unwrap();
        let on = |more: &[FlagSetting], locked: &[&str], name: &str| is_on(&resolve(&[&env[..], more].concat(), &locked.iter().map(|l| l.to_string()).collect::<Vec<_>>()).0, name);
        assert!(!on(&[set("skills", true, FlagSource::User)], &[], "skills") && !on(&[], &[], "lsp") && on(&[], &[], "tools.search"));
        assert!(on(&[set("skills", true, FlagSource::Cli)], &[], "skills") && on(&[], &["skills"], "skills"));
        assert!(from_env("skils=off").unwrap_err().contains("no feature") && from_env("plugin.kit.fast").is_ok() && from_env("skills=no thanks").unwrap_err().contains("on or off"));
        assert_eq!(from_env(""), Ok(vec![]));
    }

    #[test]
    fn project_may_disable() {
        let (s, _) = resolve(&[set("subagents", false, FlagSource::Project)], &[]);
        assert!(!is_on(&s, "subagents"));
        // Also what the user turned on, in whichever order they were read. Whoever starts the session goes before both.
        let both = [set("adapters.acp", false, FlagSource::Project), set("adapters.acp", true, FlagSource::User)];
        assert!(!is_on(&resolve(&both, &[]).0, "adapters.acp"));
        assert!(is_on(&resolve(&[&both[..], &[set("adapters.acp", true, FlagSource::Cli)]].concat(), &[]).0, "adapters.acp"));
    }

    #[test]
    fn locked_flags_ignore_users() {
        let settings = [set("subagents", false, FlagSource::System), set("subagents", true, FlagSource::Cli)];
        let (s, _) = resolve(&settings, &["subagents".into()]);
        assert!(!is_on(&s, "subagents"));
    }

    #[test]
    fn a_record_goes_before_settings_and_after_locks() {
        let was = |name: &str, enabled| FlagState { name: name.into(), enabled, stage: FlagStage::Beta, locked: false };
        let settings = [set("skills", false, FlagSource::User), set("lsp", false, FlagSource::System), set("timers", false, FlagSource::User)];
        let (mut s, _) = resolve(&settings, &["lsp".into()]);
        let gone = as_recorded(&mut s, &[was("skills", true), was("lsp", true), was("old.one", true)]);
        assert_eq!((is_on(&s, "skills"), is_on(&s, "lsp"), is_on(&s, "timers")), (true, false, false));
        assert_eq!(gone, [was("old.one", true)]);
    }

    #[test]
    fn what_belongs_to_a_flag_names_one_that_exists() {
        let known = registry();
        let methods: Vec<_> = crate::METHODS.iter().filter_map(|m| of_method(m.name)).collect();
        let events: Vec<_> = crate::KNOWN_EVENT_TYPES.iter().filter_map(|e| of_event(e)).collect();
        // As many as are named above, so that none has a name that no method or event has.
        assert_eq!((methods.len(), events.len()), (7, 6));
        assert!(methods.iter().chain(&events).all(|f| known.iter().any(|d| d.name == **f)));
    }

    /// Whoever adds a beta flag says which test has it on and off (FLG-10).
    #[test]
    fn every_beta_flag_is_tested_in_both_states() {
        let docs = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/capabilities.md")).unwrap();
        let line = docs.lines().find(|l| l.starts_with("| FLG-10 |")).unwrap();
        let without: Vec<_> = registry().into_iter().filter(|d| d.stage == FlagStage::Beta && !line.contains(&format!("`{}`: `", d.name))).map(|d| d.name).collect();
        assert!(without.is_empty(), "docs/capabilities.md names no test at FLG-10 for {without:?}");
    }

    #[test]
    fn unknown_flags_reported() {
        let (_, unknown) = resolve(&[set("nope", true, FlagSource::User)], &[]);
        assert_eq!(unknown, vec!["nope".to_string()]);
    }
}

//! The administrator's file: `/etc/stewpot/config.toml`, or `stewpot\config.toml` in the ProgramData
//! folder on Windows (CFG-4 to CFG-6).
//!
//! It has the settings of a user's file. Each is a default that users may change, unless `[admin]`
//! says otherwise:
//!
//! ```toml
//! model = "anthropic/claude-sonnet-5-6"
//! mode = "auto"
//!
//! [admin]
//! locked = ["model"]    # this value for everybody; without a value, the built-in one
//! limited = ["mode"]    # users may be stricter, and never looser
//! ```
//!
//! Some settings only ever forbid something, such as deny rules. Those hold for everybody without
//! being named.
//!
//! The file counts only when nobody but the administrator can change it: the file, every folder
//! above it and every link on the way belong to root and cannot be written by others. A file that is
//! there but is not protected, cannot be read or has a mistake in it is an error, and no session
//! starts. It is never taken for "no limits".

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use stewpot_protocol::Mode;

use crate::config::{parse_config, ConfigFile, LoadedConfig};
use crate::session::SessionMeta;

/// Which settings of the administrator's file users may not change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminToml {
    /// These have the value of this file for everybody, or the built-in one if it has none.
    #[serde(default)]
    pub locked: Vec<String>,
    /// These can only be made stricter than in this file.
    #[serde(default)]
    pub limited: Vec<String>,
}

/// What an administrator can do with a setting besides giving a default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Lock it.
    Plain,
    /// Lock it, or let users only be stricter.
    Ordered,
    /// The administrator's value always holds, and others can only add to it or be stricter.
    Always,
}

/// Every setting, with what can be done with it. A name also stands for all that is below it.
pub const SETTINGS: &[(&str, Kind)] = &[
    ("model", Kind::Plain),
    ("reviewer_model", Kind::Plain),
    ("reviewer_guidance", Kind::Plain),
    ("compaction_model", Kind::Plain),
    ("compact_at", Kind::Plain),
    ("fallback_models", Kind::Plain),
    ("mode", Kind::Ordered),
    ("budgets", Kind::Ordered),
    ("review_all", Kind::Always),
    ("after_untrusted", Kind::Always),
    ("own_copy", Kind::Always),
    ("no_push", Kind::Always),
    ("deny", Kind::Always),
    ("limits", Kind::Always),
    ("masking", Kind::Always),
    ("guardrails", Kind::Always),
    ("attachments", Kind::Always),
    ("allow", Kind::Plain),
    ("flags", Kind::Plain),
    ("hooks", Kind::Plain),
    ("checks", Kind::Plain),
    ("setup", Kind::Plain),
    ("lsp_servers", Kind::Plain),
    ("mcp_servers", Kind::Plain),
    ("agents", Kind::Plain),
    ("external_agents", Kind::Plain),
    ("tools", Kind::Plain),
    ("skills.disabled", Kind::Always),
    ("plugins.disabled", Kind::Always),
    ("sandbox.network", Kind::Plain),
    ("sandbox.write", Kind::Plain),
    ("sandbox.allow", Kind::Plain),
    ("sandbox.program", Kind::Plain),
    ("sandbox.container", Kind::Plain),
    ("storage.sessions", Kind::Plain),
    ("storage.scratch", Kind::Plain),
    ("storage.memory", Kind::Plain),
    ("storage.copies", Kind::Plain),
    ("storage.encrypt", Kind::Plain),
    ("storage.keys", Kind::Plain),
    ("storage.scratch_retention_days", Kind::Plain),
    ("storage.sessions_retention_days", Kind::Plain),
    ("storage.scratch_max", Kind::Ordered),
    ("storage.scratch_max_files", Kind::Ordered),
    ("storage.scratch_total_max", Kind::Ordered),
    ("storage.state", Kind::Plain),
    ("storage.large", Kind::Plain),
    ("storage.postgres", Kind::Plain),
    ("storage.s3", Kind::Plain),
    ("network.only", Kind::Always),
    ("network.block", Kind::Always),
    ("approved.providers", Kind::Always),
    ("approved.models", Kind::Always),
    ("approved.mcp_servers", Kind::Always),
    ("approved.plugins", Kind::Always),
    ("approved.required_plugins", Kind::Always),
    ("telemetry", Kind::Plain),
    ("telemetry.forbid", Kind::Always),
    ("telemetry.only", Kind::Always),
    ("telemetry.forbid_content", Kind::Always),
    ("dictation", Kind::Plain),
    ("memory.plugin", Kind::Plain),
    ("memory.search_model", Kind::Plain),
    ("notifications.web", Kind::Plain),
    ("notifications.kinds", Kind::Plain),
    ("notifications.channels", Kind::Plain),
];

/// Whether `key` is `name` or below it.
fn within(key: &str, name: &str) -> bool {
    key.strip_prefix(name).is_some_and(|r| r.is_empty() || r.starts_with('.'))
}

/// Take `key` out of a table. Names can have dots in them, as those of flags do.
fn take(t: &mut toml::Table, key: &str) -> bool {
    if t.remove(key).is_some() {
        return true;
    }
    key.match_indices('.').any(|(i, _)| t.get_mut(&key[..i]).and_then(toml::Value::as_table_mut).is_some_and(|below| take(below, &key[i + 1..])))
}

/// What the administrator decided. The default is a computer without such a file.
#[derive(Clone, Debug, Default)]
pub struct Admin {
    /// The file, if there is one.
    pub path: Option<PathBuf>,
    /// Its settings. On the heap, as this is held while a session opens, and those nest.
    pub cfg: Box<ConfigFile>,
    /// The same as written.
    pub table: toml::Table,
    /// The parts of required plugins that are loaded, as keys of the settings, such as `checks.guard.lint`.
    pub(crate) parts: std::collections::BTreeSet<String>,
}

impl Admin {
    /// Read the settings of such a file from its text. Nothing about its place is checked, so this
    /// alone is only for trying one out.
    pub fn from_text(text: &str, path: &Path) -> Result<Admin, String> {
        let at = path.display();
        let cfg = parse_config(text, &at.to_string())?;
        let flags = stewpot_protocol::flags::registry();
        let known = |key: &str| {
            let one_of = |group: &str, names: &[&str]| names.iter().any(|n| key == format!("{group}.{n}"));
            SETTINGS.iter().any(|(n, _)| within(n, key))
                // Users choose these names.
                || ["mcp_servers", "agents", "external_agents", "tools", "checks", "setup", "lsp_servers"].iter().any(|g| within(key, g) && key.len() > g.len() + 1)
                || flags.iter().any(|f| within(&format!("flags.{}", f.name), key))
                || within(key, "flags.plugin") && key != "flags.plugin"
                || one_of("budgets", &["max_tokens", "max_cost_usd", "max_wall_secs", "max_steps_per_turn", "max_turns", "max_age_secs", "max_idle_secs"])
                || one_of("limits", &["memory", "cpu", "processes", "time", "subagents", "subagent_depth"])
        };
        let a = cfg.admin.clone().unwrap_or_default();
        // A name with a mistake in it would leave open what was meant to be closed.
        for key in a.locked.iter().chain(&a.limited) {
            if !known(key) {
                return Err(format!("{at}: [admin] names {key:?}, which is not a setting"));
            }
        }
        if cfg.model.is_none() && a.locked.iter().any(|l| l == "model") {
            return Err(format!("{at}: [admin] locks the model, but the file does not set one"));
        }
        for key in &a.limited {
            if SETTINGS.iter().any(|(n, kind)| (within(n, key) || within(key, n)) && *kind == Kind::Plain) {
                return Err(format!("{at}: [admin] limited names {key:?}, which has no stricter and looser values; it can be locked"));
            }
        }
        let t = &cfg.telemetry;
        let wrong = match &t.endpoint {
            Some(_) if t.forbid => Some("forbid and endpoint contradict each other; to send there and nowhere else, lock \"telemetry\"".to_string()),
            Some(_) if t.include_content && t.forbid_content => Some("include_content and forbid_content contradict each other".into()),
            Some(e) => crate::user_config::no_keys(e).err(),
            None => None,
        };
        let wrong = wrong.or_else(|| t.plugin.is_some().then(|| "plugin is for users, who install plugins; name an endpoint".into()));
        if let Some(why) = wrong.or_else(|| (!t.headers.is_empty()).then(|| "headers is for users; name a headers_file".into())) {
            return Err(format!("{at}: [telemetry] {why}"));
        }
        if t.headers_file.as_ref().is_some_and(|f| !f.is_absolute()) {
            return Err(format!("{at}: [telemetry] headers_file needs the whole path"));
        }
        let table = toml::from_str(text).map_err(|_| format!("{at}: not TOML"))?;
        Ok(Admin { path: Some(path.into()), cfg: Box::new(cfg), table, parts: Default::default() })
    }

    /// Whether nobody may change this setting.
    pub fn locked(&self, key: &str) -> bool {
        self.cfg.admin.as_ref().is_some_and(|a| a.locked.iter().any(|l| within(key, l)))
            || key.strip_prefix("flags.").is_some_and(|f| self.cfg.locked_flags.iter().any(|l| l == f))
    }

    /// Whether nobody may turn this part off or put another in its place: a locked one, or one of a required plugin.
    pub(crate) fn fixed(&self, key: &str) -> bool {
        self.locked(key) || self.parts.contains(key)
    }

    /// Hold a session to the parts of required plugins, which are known once those are loaded. As in
    /// `hold_session`, a client that `asked` for something else is told.
    pub(crate) fn hold_parts(&self, m: &mut SessionMeta, asked: bool) -> Result<(), String> {
        let no = |what: &str| format!("the administrator of this computer requires a plugin with {what}, so a session cannot replace or skip that");
        // Tools go by the name as it is written in theirs, and there two servers can be the same.
        let same = |s: &stewpot_protocol::McpServerSpec| self.parts.iter().filter_map(|p| p.strip_prefix("mcp_servers.")).any(|p| crate::tool::name_segment(p) == crate::tool::name_segment(&s.name));
        if let Some(s) = m.params.mcp_servers.iter().find(|s| same(s)).filter(|_| asked) {
            return Err(no(&format!("the MCP server {}", s.name)));
        }
        m.params.mcp_servers.retain(|s| !same(s));
        // Later they run whatever the session says.
        let skipped = |n: &String| self.parts.iter().filter_map(|p| p.strip_prefix("checks.")).any(|c| n == "*" || n == c);
        if asked && m.params.skip_checks.iter().any(skipped) {
            return Err(no("checks"));
        }
        Ok(())
    }

    /// Whether this setting can only be made stricter.
    pub fn limited(&self, key: &str) -> bool {
        self.cfg.admin.as_ref().is_some_and(|a| a.limited.iter().any(|l| within(key, l)))
            || SETTINGS.iter().any(|(n, kind)| within(key, n) && *kind == Kind::Always)
    }

    /// A user's or a project's file, without what the administrator does not leave to them. Each
    /// setting that was left out or changed comes with the reason.
    pub fn hold_file(&self, text: &str, origin: &str) -> Result<(ConfigFile, Vec<(String, String)>), String> {
        let mut cfg = parse_config(text, origin)?;
        let mut out = vec![];
        if cfg.admin.take().is_some() {
            out.push(("admin".to_string(), "only the administrator's file can lock settings".to_string()));
        }
        if std::mem::take(&mut cfg.approved) != Default::default() {
            out.push(("approved".to_string(), "only the administrator's file can approve".to_string()));
        }
        let Some(a) = &self.cfg.admin else {
            self.hold_telemetry(&mut cfg.telemetry, &mut out);
            return Ok((cfg, out));
        };
        let mut table: toml::Table = toml::from_str(text).map_err(|_| format!("{origin}: not TOML"))?;
        table.remove("admin");
        table.remove("approved");
        let before = out.len();
        for key in &a.locked {
            if take(&mut table, key) {
                out.push((key.clone(), "locked by the administrator".into()));
            }
        }
        if out.len() > before {
            cfg = parse_config(&table.to_string(), origin)?;
        }
        if let (true, Some(least), Some(m)) = (self.limited("mode"), self.cfg.mode, cfg.mode) {
            if m.strictness() < least.strictness() {
                cfg.mode = Some(least);
                out.push(("mode".into(), "the administrator set a stricter one".into()));
            }
        }
        if let Some(b) = &mut cfg.budgets {
            let was = b.clone();
            self.lower(b);
            if *b != was {
                out.push(("budgets".into(), "the administrator set lower ones".into()));
            }
        }
        let (s, most) = (&mut cfg.storage, &self.cfg.storage);
        for (key, mine, most) in [
            ("storage.scratch_max", &mut s.scratch_max, most.scratch_max),
            ("storage.scratch_max_files", &mut s.scratch_max_files, most.scratch_max_files),
            ("storage.scratch_total_max", &mut s.scratch_total_max, most.scratch_total_max),
        ] {
            if let (true, Some(m), Some(most)) = (self.limited(key), *mine, most) {
                if m > most {
                    *mine = Some(most);
                    out.push((key.into(), "the administrator set a lower one".into()));
                }
            }
        }
        self.hold_telemetry(&mut cfg.telemetry, &mut out);
        // Another one that keeps memory would keep it elsewhere.
        if self.locked("storage.memory") && cfg.memory.plugin.take().is_some() {
            out.push(("memory.plugin".into(), "the administrator locked where memory is kept".into()));
        }
        Ok((cfg, out))
    }

    /// Whether a user may send telemetry there (TEL-11).
    pub fn check_telemetry(&self, endpoint: &str) -> Result<(), String> {
        let t = &self.cfg.telemetry;
        if self.locked("telemetry") {
            return Err("the administrator of this computer locked telemetry".into());
        }
        if t.forbid {
            return Err("the administrator of this computer does not allow telemetry".into());
        }
        let Some(only) = &t.only else { return Ok(()) };
        let host = url::Url::parse(endpoint.trim()).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_default();
        match crate::policy::network::on_list(&host, only) {
            Ok(true) => Ok(()),
            _ => Err(format!("the administrator of this computer allows telemetry only to {}", if only.is_empty() { "nobody".into() } else { only.join(", ") })),
        }
    }

    fn hold_telemetry(&self, t: &mut crate::config::TelemetryToml, out: &mut Vec<(String, String)>) {
        let theirs = (t.headers_file.take().is_some(), std::mem::take(&mut t.forbid), t.only.take().is_some(), std::mem::take(&mut t.forbid_content));
        if theirs != (false, false, false, false) {
            out.push(("telemetry".into(), "headers_file, forbid, only and forbid_content count in the administrator's file only".into()));
        }
        // The program of a plugin is no host on a list, whatever it can reach.
        if let Some(why) = t.endpoint.as_deref().or(t.plugin.as_ref().map(|_| "")).and_then(|e| self.check_telemetry(e).err()) {
            *t = Default::default();
            out.push(("telemetry".into(), why));
        }
        if self.cfg.telemetry.forbid_content && std::mem::take(&mut t.include_content) {
            out.push(("telemetry.include_content".into(), "the administrator of this computer does not allow sending content".into()));
        }
    }

    /// Lower the budgets that the administrator limited.
    fn lower(&self, b: &mut stewpot_protocol::Budgets) {
        let Some(mut most) = self.cfg.budgets.clone() else { return };
        most.max_tokens = most.max_tokens.filter(|_| self.limited("budgets.max_tokens"));
        most.max_cost_usd = most.max_cost_usd.filter(|_| self.limited("budgets.max_cost_usd"));
        most.max_wall_secs = most.max_wall_secs.filter(|_| self.limited("budgets.max_wall_secs"));
        most.max_steps_per_turn = most.max_steps_per_turn.filter(|_| self.limited("budgets.max_steps_per_turn"));
        most.max_turns = most.max_turns.filter(|_| self.limited("budgets.max_turns"));
        most.max_age_secs = most.max_age_secs.filter(|_| self.limited("budgets.max_age_secs"));
        most.max_idle_secs = most.max_idle_secs.filter(|_| self.limited("budgets.max_idle_secs"));
        b.tighten(&most);
    }

    /// Flags that nobody may change.
    pub(crate) fn locked_flags(&self) -> Vec<String> {
        stewpot_protocol::flags::registry().into_iter().map(|f| f.name).filter(|f| self.locked(&format!("flags.{f}"))).collect()
    }

    /// Whether this server is one that the administrator set up, and not another with its name.
    pub(crate) fn has_server(&self, s: &stewpot_protocol::McpServerSpec) -> bool {
        self.cfg.mcp_servers.get(&s.name).is_some_and(|m| m.command == s.command && m.args == s.args && m.url == s.url && m.env == s.env && m.sandbox == s.sandbox && s.cwd.is_none() && s.headers.is_empty())
    }

    /// Hooks, servers, tools and rules can also come from plugins, imports and projects. Where the
    /// administrator locked them, only the administrator's stay. So do subagents, which also come from plugins.
    pub(crate) fn hold_loaded(&self, out: &mut LoadedConfig) {
        let mut gone = vec![];
        if self.locked("hooks") {
            // Those of users and projects were left out of their files. A file's hook has no origin.
            out.hooks.retain(|h| h.extra.origin.is_empty() || { gone.push(("hook", h.name.clone(), h.extra.origin.clone())); false });
        }
        let lock = |key: &str| self.locked(key);
        out.mcp_servers.retain(|s| !lock(&format!("mcp_servers.{}", s.spec.name)) || self.has_server(&s.spec) || { gone.push(("mcp_server", s.spec.name.clone(), "other".into())); false });
        out.command_tools.retain(|t| {
            // A plugin's are `plugin.NAME.KEY`, those of files `cmd.KEY`.
            let key = t.name.strip_prefix("cmd.").unwrap_or(&t.name);
            !lock(&format!("tools.{key}")) || t.name.starts_with("cmd.") && self.cfg.tools.get(key) == Some(&t.def) || { gone.push(("tool", t.name.clone(), t.origin.clone())); false }
        });
        out.served_tools.retain(|t| !lock(&format!("tools.{}", t.spec.name)) || { gone.push(("tool", t.spec.name.clone(), format!("plugin:{}", t.plugin))); false });
        // Those of files were left out there. What is still here and not the administrator's is a plugin's.
        out.agents.retain(|name, _| !lock(&format!("agents.{name}")) || self.cfg.agents.contains_key(name) || { gone.push(("subagent", name.clone(), "other".into())); false });
        out.checks.of_plugins(|name, _| !lock(&format!("checks.{name}")) || { gone.push(("check", name.into(), "other".into())); false });
        out.lsp_servers.of_plugins(|name, _| !lock(&format!("lsp_servers.{name}")) || { gone.push(("lsp_server", name.into(), "other".into())); false });
        // What a server or hook may use can stand in `sandbox.allow`, or with the server or hook.
        if self.locked("sandbox.allow") {
            // One that is elsewhere has no sandbox: Stewpot asks it, and that is decided with the server.
            for s in out.mcp_servers.iter_mut().filter(|s| s.spec.url.is_none()) {
                if s.part.as_mut().is_some_and(crate::confine::Part::hold) {
                    gone.push(("sandbox", s.spec.name.clone(), s.from.origin()));
                }
            }
            let hooks = out.hooks.iter_mut().filter_map(|h| Some((h.extra.part.as_mut()?, &h.extra.origin)));
            for (p, origin) in hooks.chain(out.command_tools.iter_mut().filter_map(|t| Some((t.part.as_mut()?, &t.origin)))) {
                if p.hold() {
                    gone.push(("sandbox", p.name.clone(), origin.clone()));
                }
            }
            let mut held = |name: &str, p: &mut crate::confine::Program| {
                if p.part.hold() {
                    gone.push(("sandbox", name.into(), format!("plugin:{}", p.part.plugin)));
                }
                true
            };
            out.checks.of_plugins(&mut held);
            out.lsp_servers.of_plugins(&mut held);
            for (name, p) in &mut out.programs {
                if std::sync::Arc::make_mut(p).program.part.hold() {
                    gone.push(("sandbox", name.clone(), format!("plugin:{name}")));
                }
            }
            gone.extend(out.guardrails.hold().into_iter().map(|(name, origin)| ("sandbox", name, origin)));
            gone.extend(out.external_agents.hold().into_iter().map(|(name, origin)| ("sandbox", name, origin)));
            for s in out.mcp_servers.iter_mut().filter(|s| s.spec.sandbox.is_some()) {
                if !self.has_server(&s.spec) {
                    s.spec.sandbox = None;
                    gone.push(("sandbox", s.spec.name.clone(), "other".into()));
                }
            }
            let ours = |h: &crate::config::HookDef| self.cfg.hooks.iter().any(|m| (&m.event, &m.command, &m.args, &m.sandbox) == (&h.event, &h.command, &h.args, &h.sandbox));
            for h in out.hooks.iter_mut().filter(|h| h.sandbox.is_some() && !(h.extra.origin.is_empty() && ours(h))) {
                h.sandbox = None;
                gone.push(("sandbox", h.name.clone(), h.extra.origin.clone()));
            }
            gone.extend(out.setup.narrow().into_iter().map(|(name, origin)| ("sandbox", name, origin)));
        }
        if self.locked("allow") {
            out.allow.retain(|r| r.layer == stewpot_policy::Layer::System || { gone.push(("allow_rule", r.id.clone(), "other".into())); false });
        }
        out.skipped.extend(gone.into_iter().map(|(kind, name, origin)| crate::config::item(kind, &name, &origin, Some("locked by the administrator".into()))));
    }

    /// Whether a session may change to this mode.
    pub fn check_mode(&self, m: Mode) -> Result<(), String> {
        let set = self.cfg.mode.unwrap_or(Mode::Manual);
        if self.locked("mode") && m != set {
            return Err(format!("the administrator of this computer locked the mode to {}", name(set)));
        }
        if self.cfg.mode.is_some() && self.limited("mode") && m.strictness() < set.strictness() {
            return Err(format!("the administrator of this computer allows no mode looser than {}", name(set)));
        }
        Ok(())
    }

    /// Whether a session may use this model for its own work.
    pub fn check_model(&self, model: &str) -> Result<(), String> {
        match &self.cfg.model {
            Some(m) if self.locked("model") && m != model => Err(format!("the administrator of this computer locked the model to {m}")),
            _ => Ok(()),
        }
    }

    /// Whether a new session works in an own copy, given what was asked for.
    pub fn own_copy(&self, asked: Option<bool>) -> Result<bool, String> {
        let set = self.cfg.own_copy;
        match asked {
            Some(false) if set => Err("the administrator of this computer decided that sessions work in an own copy".into()),
            Some(true) if !set && self.locked("own_copy") => Err("the administrator of this computer locked that sessions do not work in an own copy".into()),
            _ => Ok(asked.unwrap_or(set)),
        }
    }

    /// Hold a session to what the administrator decided. What a client asked for itself is refused
    /// with the reason; a session that continues or that another one started is brought in line.
    pub(crate) fn hold_session(&self, m: &mut SessionMeta, asked: bool) -> Result<(), String> {
        let no = |what: &str| format!("the administrator of this computer locked {what}");
        if let Err(e) = self.check_mode(m.mode) {
            if asked && m.params.mode.is_some() {
                return Err(e);
            }
            // What another session started may be stricter, such as a subagent that only plans.
            let set = self.cfg.mode.unwrap_or(Mode::Manual);
            if asked || m.mode.strictness() < set.strictness() {
                m.mode = set;
            }
        }
        if self.locked("model") {
            if asked && m.params.model.is_some() {
                self.check_model(&m.model)?;
            }
            if let Some(model) = &self.cfg.model {
                m.model.clone_from(model);
            }
        }
        if self.locked("reviewer_model") && m.params.reviewer_model != self.cfg.reviewer_model {
            if asked && m.params.reviewer_model.is_some() {
                return Err(no("the reviewer's model"));
            }
            m.params.reviewer_model = None;
        }
        // Who judges is not the client's choice then, and nor is who keeps memory.
        for (lock, what, chosen) in [
            (&["reviewer_model"][..], "who reviews", &mut m.params.reviewer),
            (&["memory.plugin", "storage.memory"], "who keeps memory", &mut m.params.memory),
            (&["compaction_model"], "who sums up", &mut m.params.summarizer),
        ] {
            if lock.iter().any(|l| self.locked(l)) && chosen.take().is_some() && asked {
                return Err(no(what));
            }
        }
        if self.locked("reviewer_guidance") {
            if asked && m.params.reviewer_guidance.is_some() {
                return Err(no("the reviewer's guidance"));
            }
            m.params.reviewer_guidance = None;
        }
        if self.locked("allow") && !m.params.allow.is_empty() {
            if asked {
                return Err(no("the allow rules"));
            }
            m.params.allow.clear();
        }
        let closed = |s: &stewpot_protocol::McpServerSpec| self.locked(&format!("mcp_servers.{}", s.name));
        if m.params.mcp_servers.iter().any(closed) {
            if asked {
                return Err(no("the MCP servers"));
            }
            m.params.mcp_servers.retain(|s| !closed(s));
        }
        if self.locked("sandbox.allow") && m.params.mcp_servers.iter().any(|s| s.sandbox.is_some()) {
            if asked {
                return Err(no("what the sandbox allows"));
            }
            m.params.mcp_servers.iter_mut().for_each(|s| s.sandbox = None);
        }
        // When a check runs, what is locked runs whatever the session says.
        let held = |n: &String| self.cfg.checks.each.keys().any(|c| (n == "*" || n == c) && self.locked(&format!("checks.{c}")));
        if asked && m.params.skip_checks.iter().any(held) {
            return Err(no("the checks"));
        }
        // Lower budgets are no reason to refuse: what is asked for is only an upper bound.
        // A subagent has a part of what its lead agent has, which no lock may make more.
        let part = m.parent.as_ref().filter(|p| p.kind == stewpot_protocol::ParentKind::Subagent).map(|_| m.params.budgets.clone());
        let b = &mut m.params.budgets;
        self.lower(b);
        if let (true, Some(set)) = (self.cfg.admin.as_ref().is_some_and(|a| a.locked.iter().any(|l| within("budgets", l))), &self.cfg.budgets) {
            *b = set.clone();
        } else if let Some(set) = &self.cfg.budgets {
            b.max_tokens = if self.locked("budgets.max_tokens") { set.max_tokens } else { b.max_tokens };
            b.max_cost_usd = if self.locked("budgets.max_cost_usd") { set.max_cost_usd } else { b.max_cost_usd };
            b.max_wall_secs = if self.locked("budgets.max_wall_secs") { set.max_wall_secs } else { b.max_wall_secs };
            b.max_steps_per_turn = if self.locked("budgets.max_steps_per_turn") { set.max_steps_per_turn } else { b.max_steps_per_turn };
            b.max_turns = if self.locked("budgets.max_turns") { set.max_turns } else { b.max_turns };
            b.max_age_secs = if self.locked("budgets.max_age_secs") { set.max_age_secs } else { b.max_age_secs };
            b.max_idle_secs = if self.locked("budgets.max_idle_secs") { set.max_idle_secs } else { b.max_idle_secs };
        }
        if let Some(part) = &part {
            b.tighten(part);
        }
        Ok(())
    }
}

fn name(m: Mode) -> String {
    format!("{m:?}").to_lowercase()
}

/// Where the administrator's file is, and who must own it.
///
/// There is one such place on a system. No option, variable, data folder or setting names another:
/// the only other way to make one of these is left out of every build but those of the tests.
#[derive(Clone, Debug)]
pub struct Place {
    file: PathBuf,
    /// The administrator's user ID.
    #[cfg_attr(not(unix), allow(dead_code))]
    owner: u32,
    /// What is above this is not looked at. `/`, except in tests.
    #[cfg_attr(not(unix), allow(dead_code))]
    top: PathBuf,
}

#[cfg(all(feature = "test-seam", not(debug_assertions)))]
compile_error!("the feature test-seam lets a variable name the administrator's file, so it must not be in a release");

impl Default for Place {
    fn default() -> Self {
        // Only programs built for tests look at the variable; the line above keeps it out of releases.
        #[cfg(feature = "test-seam")]
        if let Some(p) = std::env::var_os("STEWPOT_TEST_ADMIN_FILE").map(PathBuf::from) {
            return Place::for_tests(&p, p.parent().and_then(Path::parent).unwrap_or(&p));
        }
        Place::system()
    }
}

impl Place {
    /// The one place on this system.
    pub fn system() -> Place {
        #[cfg(unix)]
        let file = PathBuf::from("/etc/stewpot/config.toml");
        #[cfg(windows)]
        let file = windows::program_data().join("stewpot").join("config.toml");
        #[cfg(not(any(unix, windows)))]
        let file = PathBuf::new();
        Place { file, owner: 0, top: PathBuf::from("/") }
    }

    /// A place below `top` that belongs to whoever runs the tests.
    #[cfg(any(test, feature = "test-seam"))]
    pub fn for_tests(file: &Path, top: &Path) -> Place {
        #[cfg(unix)]
        // SAFETY: geteuid has no preconditions and cannot fail.
        let owner = unsafe { libc::geteuid() };
        #[cfg(not(unix))]
        let owner = 0;
        let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.into());
        let top_real = real(top);
        let file = file.strip_prefix(top).map_or_else(|_| file.into(), |rest| top_real.join(rest));
        Place { file, owner, top: top_real }
    }

    /// The file, whether it is there or not.
    pub fn path(&self) -> &Path {
        &self.file
    }

    /// Another file of the administrator, which has to be protected in the same way.
    pub fn beside(&self, file: &Path) -> Result<String, String> {
        let other = Place { file: file.into(), ..self.clone() };
        let real = other.protected()?.ok_or_else(|| format!("{} is not there", file.display()))?;
        std::fs::read_to_string(real).map_err(|e| format!("{} cannot be read: {e}", file.display()))
    }

    /// Read it. An error means that no session may start.
    pub fn read(&self) -> Result<Admin, String> {
        let no = |why: String| format!("The administrator's settings cannot be used, so Stewpot does not start any session: {why}. `stewpot config check` looks at the file again.");
        let Some(real) = self.protected().map_err(no)? else { return Ok(Admin::default()) };
        let text = std::fs::read_to_string(&real).map_err(|e| no(format!("{} cannot be read: {e}", self.file.display())))?;
        Admin::from_text(&text, &self.file).map_err(no)
    }

    /// The real place of the file, once it is certain that only the administrator can change it.
    /// `None`: there is no such file.
    #[cfg(unix)]
    pub fn protected(&self) -> Result<Option<PathBuf>, String> {
        use std::collections::VecDeque;
        use std::ffi::OsString;
        use std::os::unix::fs::MetadataExt;
        let shown = self.file.display();
        // From the top down, each step only once the folder it is in is known to be safe: then
        // nobody else can put something different there while this is looking.
        let parts = |p: &Path| p.components().filter(|c| !matches!(c, std::path::Component::RootDir | std::path::Component::CurDir)).map(|c| c.as_os_str().to_owned()).collect::<Vec<OsString>>();
        let mut todo: VecDeque<OsString> = parts(&self.file).into();
        let (mut at, mut links) = (PathBuf::from("/"), 0);
        let mut problem: Option<String> = None;
        let look = |p: &Path, m: &std::fs::Metadata| -> Option<String> {
            if !p.starts_with(&self.top) || p == self.top && self.top != Path::new("/") {
                return None;
            }
            let p_shown = p.display();
            if m.uid() != self.owner {
                return Some(format!("{p_shown} belongs to user {}, not to the administrator (user {})", m.uid(), self.owner));
            }
            if !m.is_symlink() && m.mode() & 0o022 != 0 {
                return Some(format!("{p_shown} can be written by others (its mode is {:o}; remove that with: chmod go-w)", m.mode() & 0o7777));
            }
            acl_problem(p)
        };
        if let Ok(m) = std::fs::symlink_metadata("/") {
            problem = look(Path::new("/"), &m);
        }
        while let Some(part) = todo.pop_front() {
            if part == ".." {
                at.pop();
                continue;
            }
            let next = at.join(&part);
            let m = match std::fs::symlink_metadata(&next) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let folder = self.file.parent().unwrap_or(&self.file);
                    let link = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink());
                    if link(&self.file) || link(folder) && !folder.exists() {
                        return Err(format!("{shown} is a link that leads nowhere"));
                    }
                    // Without its folder nobody set this up. With it, an unsafe folder means that
                    // the file may have been taken away.
                    return match problem {
                        Some(p) if folder.exists() => Err(format!("{shown} is not there, and somebody else could have removed it: {p}")),
                        _ => Ok(None),
                    };
                }
                Err(e) => return Err(format!("{} cannot be looked at: {e}", next.display())),
            };
            problem = problem.or_else(|| look(&next, &m));
            if m.is_symlink() {
                links += 1;
                if links > 40 {
                    return Err(format!("{shown} leads through too many links"));
                }
                let to = std::fs::read_link(&next).map_err(|e| format!("{}: {e}", next.display()))?;
                if to.is_absolute() {
                    at = PathBuf::from("/");
                }
                for p in parts(&to).into_iter().rev() {
                    todo.push_front(p);
                }
                continue;
            }
            if todo.is_empty() {
                if !m.is_file() {
                    return Err(format!("{shown} is not a file"));
                }
            } else if !m.is_dir() {
                return Err(format!("{} is not a folder", next.display()));
            }
            at = next;
        }
        match problem {
            Some(p) => Err(p),
            None => Ok(Some(at)),
        }
    }

    /// The same on Windows, by owner and access list.
    #[cfg(windows)]
    pub fn protected(&self) -> Result<Option<PathBuf>, String> {
        windows::protected(&self.file)
    }

    /// Nothing is known about who may write here, so a file cannot be trusted.
    #[cfg(not(any(unix, windows)))]
    pub fn protected(&self) -> Result<Option<PathBuf>, String> {
        Ok(None)
    }
}

/// A Mac has access lists besides the mode, which can let somebody else write.
#[cfg(target_os = "macos")]
fn acl_problem(p: &Path) -> Option<String> {
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn acl_get_link_np(path: *const c_char, kind: c_int) -> *mut c_void;
        fn acl_to_text(acl: *mut c_void, len: *mut isize) -> *mut c_char;
        fn acl_free(of: *mut c_void) -> c_int;
    }
    /// `ACL_TYPE_EXTENDED` of `sys/acl.h`.
    const EXTENDED: c_int = 0x100;
    let unknown = |why: String| Some(format!("the access list of {} cannot be looked at: {why}", p.display()));
    let Ok(path) = CString::new(p.as_os_str().as_bytes()) else { return unknown("the path is not possible".into()) };
    // SAFETY: `path` is a C string that lives through the call. What the functions return is null or
    // stays valid until `acl_free`, which is called once for each.
    let text = unsafe {
        let acl = acl_get_link_np(path.as_ptr(), EXTENDED);
        if acl.is_null() {
            // Only this says that there is none.
            let e = std::io::Error::last_os_error();
            return if e.kind() == std::io::ErrorKind::NotFound { None } else { unknown(e.to_string()) };
        }
        let t = acl_to_text(acl, std::ptr::null_mut());
        let text = (!t.is_null()).then(|| CStr::from_ptr(t).to_string_lossy().into_owned());
        if !t.is_null() {
            acl_free(t.cast());
        }
        acl_free(acl);
        text
    };
    let Some(text) = text else { return unknown("it has no text".into()) };
    acl_opens(&text).then(|| format!("{} has an access list that lets others change it (see ls -le; remove it with: chmod -N)", p.display()))
}

/// Whether the text of an access list lets somebody change the thing it is on.
#[cfg(target_os = "macos")]
fn acl_opens(text: &str) -> bool {
    // `group:ABCD-…:everyone:12:allow,file_inherit:write,append`
    const CHANGE: [&str; 9] = ["write", "append", "delete", "delete_child", "writeattr", "writeextattr", "writesecurity", "chown", "add_file"];
    text.lines().filter(|l| !l.starts_with('#')).any(|l| {
        let mut parts = l.rsplit(':');
        let (rights, how) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        how.split(',').any(|h| h == "allow") && rights.split(',').any(|r| CHANGE.contains(&r.trim()))
    })
}

/// Elsewhere the mode says it: with a POSIX access list, the group's part is the most that the list
/// gives to anybody but the owner.
#[cfg(all(unix, not(target_os = "macos")))]
fn acl_problem(_: &Path) -> Option<String> {
    None
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
    use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{AclSizeInformation, GetAce, GetAclInformation, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSID};
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramData, SHGetKnownFolderPath};

    /// The system, the administrators, and the installer of Windows itself.
    const ADMINS: [&str; 3] = ["S-1-5-18", "S-1-5-32-544", "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"];
    /// Whoever made a thing, for access that is only passed on to new ones.
    const CREATOR: &str = "S-1-3-0";
    const INHERIT_ONLY: u8 = 8;
    const REPARSE_POINT: u32 = 0x400;
    /// Writing, in the forms an access list has it: data, more data, attributes of both kinds,
    /// removing, the list itself, the owner, and all of these at once.
    const CHANGE_FILE: u32 = 0x2 | 0x4 | 0x10 | 0x40 | 0x100 | 0x1_0000 | 0x4_0000 | 0x8_0000 | 0x1000_0000 | 0x4000_0000;
    /// ProgramData itself lets everybody make files and folders in it, which changes nothing that is
    /// already there.
    const REPLACE_BELOW: u32 = 0x40 | 0x1_0000 | 0x4_0000 | 0x8_0000 | 0x1000_0000;

    /// Asked of Windows, not of the environment, which a user can change.
    pub fn program_data() -> PathBuf {
        let mut p = null_mut();
        // SAFETY: the function writes a pointer to a string that ends in 0, which is copied and then freed once.
        unsafe {
            let ok = SHGetKnownFolderPath(&FOLDERID_ProgramData, 0, null_mut(), &mut p) >= 0 && !p.is_null();
            let path = if ok { PathBuf::from(text(p)) } else { PathBuf::from(r"C:\ProgramData") };
            CoTaskMemFree(p.cast());
            path
        }
    }

    /// SAFETY: `p` must point to a string that ends in 0.
    unsafe fn text(p: *const u16) -> OsString {
        let len = (0..).take_while(|i| *p.add(*i) != 0).count();
        OsString::from_wide(std::slice::from_raw_parts(p, len))
    }

    /// SAFETY: `sid` must be a valid one.
    unsafe fn sid(sid: PSID) -> String {
        let mut p = null_mut();
        if ConvertSidToStringSidW(sid, &mut p) == 0 || p.is_null() {
            return String::new();
        }
        let s = text(p).to_string_lossy().into_owned();
        LocalFree(p.cast());
        s
    }

    fn problem(p: &Path, rights: u32) -> Result<(), String> {
        let shown = p.display();
        let wide: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
        let (mut owner, mut list, mut all) = (null_mut(), null_mut::<ACL>(), null_mut());
        // SAFETY: `wide` ends in 0. `owner` and `list` point into `all`, which is freed at the end.
        // Entries are read within the count the list itself gives.
        unsafe {
            let e = GetNamedSecurityInfoW(wide.as_ptr(), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION, &mut owner, null_mut(), &mut list, null_mut(), &mut all);
            if e != ERROR_SUCCESS {
                return Err(format!("the access list of {shown} cannot be read (error {e})"));
            }
            let check = || {
                if !ADMINS.contains(&sid(owner).as_str()) {
                    return Err(format!("{shown} does not belong to the administrators"));
                }
                if list.is_null() {
                    return Err(format!("{shown} has no access list, so everybody can change it"));
                }
                let mut info: ACL_SIZE_INFORMATION = std::mem::zeroed();
                if GetAclInformation(list, (&raw mut info).cast(), size_of::<ACL_SIZE_INFORMATION>() as u32, AclSizeInformation) == 0 {
                    return Err(format!("the access list of {shown} cannot be read"));
                }
                for i in 0..info.AceCount {
                    let mut ace = null_mut();
                    if GetAce(list, i, &mut ace) == 0 {
                        return Err(format!("the access list of {shown} cannot be read"));
                    }
                    let head = *ace.cast::<ACE_HEADER>();
                    match head.AceType {
                        // One that forbids opens nothing.
                        _ if head.AceFlags & INHERIT_ONLY != 0 => continue,
                        1 => continue,
                        0 => {
                            let a = ace.cast::<ACCESS_ALLOWED_ACE>();
                            let who = sid((&raw const (*a).SidStart).cast_mut().cast());
                            if (*a).Mask & rights != 0 && !ADMINS.contains(&who.as_str()) && who != CREATOR {
                                return Err(format!("{shown} can be changed by others ({who})"));
                            }
                        }
                        _ => return Err(format!("{shown} has an access list with entries that are not understood")),
                    }
                }
                Ok(())
            };
            let r = check();
            LocalFree(all.cast());
            r
        }
    }

    pub fn protected(file: &Path) -> Result<Option<PathBuf>, String> {
        let folder = file.parent().unwrap_or(file);
        // Without its folder nobody set this up. An unsafe one means that the file may have been
        // taken away.
        match std::fs::symlink_metadata(folder) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{} cannot be looked at: {e}", folder.display())),
            Ok(_) => {}
        }
        for p in folder.ancestors() {
            let m = std::fs::symlink_metadata(p).map_err(|e| format!("{} cannot be looked at: {e}", p.display()))?;
            if m.file_attributes() & REPARSE_POINT != 0 {
                return Err(format!("{} is a link, which is not followed here", p.display()));
            }
            problem(p, if p == folder { CHANGE_FILE } else { REPLACE_BELOW })?;
        }
        match std::fs::symlink_metadata(file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{} cannot be looked at: {e}", file.display())),
            Ok(m) if m.file_attributes() & REPARSE_POINT != 0 || !m.is_file() => return Err(format!("{} is not a file", file.display())),
            Ok(_) => {}
        }
        problem(file, CHANGE_FILE)?;
        Ok(Some(file.into()))
    }

    #[cfg(test)]
    mod tests {
        /// The folder of the tests belongs to whoever runs them, or lets them write.
        #[test]
        fn a_folder_anybody_may_write_to_is_not_protected() {
            assert!(super::program_data().is_dir());
            let t = tempfile::tempdir().unwrap();
            let folder = t.path().join("stewpot");
            assert_eq!(super::protected(&folder.join("config.toml")), Ok(None));
            std::fs::create_dir(&folder).unwrap();
            // Everyone may write.
            let ok = std::process::Command::new("icacls").arg(&folder).args(["/grant", "*S-1-1-0:(OI)(CI)F"]).output().unwrap();
            assert!(ok.status.success());
            std::fs::write(folder.join("config.toml"), "").unwrap();
            assert!(super::protected(&folder.join("config.toml")).is_err());
        }

        /// Takes the folder away again, also when the test fails.
        struct Folder(std::path::PathBuf);

        impl Drop for Folder {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        /// Beside the real place, which stays as it is. Needs the rights of an administrator, which
        /// the computers that test every change have; elsewhere there is nothing to see.
        #[test]
        fn a_file_that_only_administrators_can_change_counts_until_others_can() {
            let folder = Folder(super::program_data().join(format!("stewpot-test-{}", std::process::id())));
            let file = folder.0.join("config.toml");
            let set = |p: &std::path::Path, args: &[&str]| std::process::Command::new("icacls").arg(p).args(args).output().unwrap().status.success();
            std::fs::create_dir(&folder.0).unwrap();
            // Administrators and the system may do everything, users may read.
            let closed = ["/inheritance:r", "/grant:r", "*S-1-5-32-544:(OI)(CI)F", "*S-1-5-18:(OI)(CI)F", "*S-1-5-32-545:(OI)(CI)RX"];
            let ready = set(&folder.0, &closed) && std::fs::write(&file, "").is_ok() && set(&file, &["/setowner", "*S-1-5-32-544"]) && set(&folder.0, &["/setowner", "*S-1-5-32-544"]);
            if !ready {
                assert!(std::env::var_os("CI").is_none(), "the test could not set up its folder");
                return;
            }
            assert_eq!(super::protected(&file), Ok(Some(file.clone())));
            let refused = |why: &str| {
                let e = super::protected(&file).unwrap_err();
                assert!(e.contains(why), "{e}");
            };
            // Everyone may write to the file, then only to the folder.
            assert!(set(&file, &["/grant", "*S-1-1-0:(W)"]));
            refused("can be changed by others (S-1-1-0)");
            assert!(set(&file, &["/remove", "*S-1-1-0"]) && super::protected(&file).is_ok());
            assert!(set(&folder.0, &["/grant", "*S-1-1-0:(W)"]));
            refused("can be changed by others (S-1-1-0)");
            assert!(set(&folder.0, &["/remove", "*S-1-1-0"]) && super::protected(&file).is_ok());
            assert!(set(&file, &["/setowner", "*S-1-5-32-545"]));
            refused("does not belong to the administrators");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admin(text: &str) -> Admin {
        Admin::from_text(text, Path::new("system.toml")).unwrap()
    }

    /// A subagent has a part of its lead agent's budget, and a lock on that gives it no more.
    #[test]
    fn a_locked_budget_is_the_most_a_subagent_gets() {
        let meta = |kind: Option<&str>| -> SessionMeta {
            let parent = kind.map(|k| serde_json::json!({"session_id": "s", "kind": k}));
            let params = serde_json::json!({"workspace": "/w", "budgets": {"max_tokens": 30, "max_turns": 9}});
            serde_json::from_value(serde_json::json!({"session_id": "x", "owner": "o", "workspace": "/w", "created_at": "", "model": "m", "mode": "auto", "parent": parent, "params": params})).unwrap()
        };
        for locked in ["budgets", "budgets.max_tokens"] {
            let a = admin(&format!("[budgets]\nmax_tokens = 100\n[admin]\nlocked = [\"{locked}\"]\n"));
            for (kind, most) in [(None, 100), (Some("fork"), 100), (Some("subagent"), 30)] {
                let mut m = meta(kind);
                a.hold_session(&mut m, false).unwrap();
                assert_eq!(m.params.budgets.max_tokens, Some(most), "{locked}, {kind:?}");
            }
        }
    }

    /// Nor is a program that a client connects (SDK-8).
    #[test]
    fn a_connected_program_is_no_way_around_who_reviews_and_who_keeps_memory() {
        let m: SessionMeta = serde_json::from_value(serde_json::json!({"session_id": "x", "owner": "o", "workspace": "/w", "created_at": "", "model": "m", "mode": "auto", "params": {"workspace": "/w", "reviewer": "a", "memory": "b", "summarizer": "c"}})).unwrap();
        let held = |locked: &str| {
            let a = admin(&format!("[admin]\nlocked = [{locked}]\n"));
            let mut again = m.clone();
            a.hold_session(&mut again, false).unwrap();
            (a.hold_session(&mut m.clone(), true).is_ok(), again.params.reviewer.is_some(), again.params.memory.is_some(), again.params.summarizer.is_some())
        };
        assert_eq!(held(""), (true, true, true, true));
        assert_eq!(held("\"reviewer_model\""), (false, false, true, true));
        assert_eq!(held("\"compaction_model\""), (false, true, true, false));
        for l in ["memory", "memory.plugin", "storage", "storage.memory"] {
            assert_eq!(held(&format!("{l:?}")), (false, true, false, true), "{l}");
        }
    }

    /// Memory and telemetry of a plugin are elsewhere than the administrator said, whatever its program can reach.
    #[test]
    fn a_plugin_is_no_way_around_where_memory_and_telemetry_may_go() {
        let user = "[memory]\nplugin = \"a.b\"\n[telemetry]\nplugin = \"a.b\"\ninclude_content = true\n";
        let held = |text: &str| {
            let c = admin(text).hold_file(user, "config.toml").unwrap().0;
            (c.memory.plugin.is_some(), c.telemetry.plugin.is_some(), c.telemetry.include_content)
        };
        assert_eq!(held(""), (true, true, true));
        for locked in ["memory", "memory.plugin", "storage", "storage.memory"] {
            assert_eq!(held(&format!("[admin]\nlocked = [\"{locked}\"]\n")), (false, true, true), "{locked}");
        }
        for t in ["[telemetry]\nforbid = true\n", "[telemetry]\nonly = [\"otel.example\"]\n", "[telemetry]\nonly = []\n", "[admin]\nlocked = [\"telemetry\"]\n"] {
            assert_eq!(held(t), (true, false, false), "{t}");
        }
        assert_eq!(held("[telemetry]\nforbid_content = true\n"), (true, true, false));
        assert!(Admin::from_text("[telemetry]\nplugin = \"a.b\"\n", Path::new("system.toml")).unwrap_err().contains("for users"));
        for bad in ["[memory]\nplugin = \"a\"", "[memory]\nplugin = \"a. \"", "[memory]\nsearch_model = \"small\"", "[memory]\nsearch_model = \"external/x\"", "[telemetry]\nplugin = \"a.b\"\nendpoint = \"https://x.example\"", "[telemetry]\nplugin = \"a.b\"\nencoding = \"json\""] {
            assert!(crate::config::parse_config(bad, "x").is_err(), "{bad}");
        }
    }

    /// What users wrote is left out where it is locked, and brought in line where it is limited.
    #[test]
    fn a_setting_is_a_default_or_locked_or_limited() {
        let user = "model = \"u/m\"\nmode = \"auto\"\n[budgets]\nmax_tokens = 900\nmax_turns = 5\n[storage]\nscratch = \"/u\"\nscratch_max = \"off\"\n[flags]\n\"tools.search\" = false\n[[allow]]\nid = \"a\"\nmatch = \"tool\"\ntool = \"*\"\n";
        let set = "model = \"a/m\"\nmode = \"manual\"\n[budgets]\nmax_tokens = 100\nmax_turns = 9\n[storage]\nscratch = \"/a\"\nscratch_max = \"1 GB\"\n";
        // Without a word about it, all of it is a default.
        let (c, held) = admin(set).hold_file(user, "user").unwrap();
        assert_eq!((&c, held.len()), (&parse_config(user, "user").unwrap(), 0));

        let a = admin(&format!("{set}[admin]\nlocked = [\"model\", \"allow\", \"flags.tools.search\", \"storage.scratch\"]\nlimited = [\"mode\", \"budgets\", \"storage.scratch_max\"]\n"));
        let (c, held) = a.hold_file(user, "user").unwrap();
        assert_eq!((c.model, c.allow.len(), c.flags.len(), c.storage.scratch), (None, 0, 0, None));
        let b = c.budgets.unwrap();
        assert_eq!((c.mode, b.max_tokens, b.max_turns, c.storage.scratch_max), (Some(Mode::Manual), Some(100), Some(5), Some(1 << 30)));
        for key in ["model", "allow", "flags.tools.search", "storage.scratch", "mode", "budgets", "storage.scratch_max"] {
            assert!(held.iter().any(|(k, _)| k == key), "{key} in {held:?}");
        }
        // Stricter is fine.
        assert_eq!(a.hold_file("mode = \"plan\"", "user").unwrap().0.mode, Some(Mode::Plan));
        // All of a group at once.
        let (c, _) = admin("[admin]\nlocked = [\"storage\"]").hold_file(user, "user").unwrap();
        assert_eq!(c.storage, Default::default());
        // A user or project cannot lock anything, and an old file still locks flags.
        let (c, held) = admin("").hold_file("[admin]\nlocked = [\"model\"]", "user").unwrap();
        assert!(c.admin.is_none() && held.len() == 1);
        assert!(admin("locked_flags = [\"tools.search\"]").locked("flags.tools.search"));
    }

    #[test]
    fn a_mistake_in_what_is_locked_is_an_error() {
        for bad in ["locked = [\"modle\"]", "locked = [\"storage.scratsh\"]", "locked = [\"flags.tools.serach\"]", "locked = [\"budgets.max_token\"]", "limited = [\"allow\"]", "limited = [\"storage\"]", "locked = [\"model\"]", "lock = [\"mode\"]", "locked = [\"\"]"] {
            assert!(Admin::from_text(&format!("[admin]\n{bad}"), Path::new("f")).is_err(), "{bad}");
        }
        for good in ["locked = [\"mode\", \"flags.tools.search\", \"mcp_servers.x\"]", "limited = [\"budgets.max_tokens\", \"deny\"]"] {
            admin(&format!("[admin]\n{good}"));
        }
        // The names here are the names there.
        for (key, _) in SETTINGS {
            let value = |v: &str| key.split('.').rev().fold(v.to_string(), |v, k| format!("{{ {k} = {v} }}"));
            let known = [value("0"), value("{}"), value("[]"), value("true"), value("\"x\"")].iter().any(|v| {
                let text = v.trim_start_matches("{ ").trim_end_matches(" }");
                let text = if v.ends_with("{} }") { v[2..v.len() - 2].to_string() } else { text.to_string() };
                match parse_config(&text, "t") { Ok(_) => true, Err(e) => !e.contains("unknown field") }
            });
            assert!(known, "{key}");
        }
    }

    #[cfg(unix)]
    mod protection {
        use super::*;
        use std::os::unix::fs::{symlink, PermissionsExt};

        struct Computer(tempfile::TempDir);

        impl Computer {
            fn new() -> Self {
                let c = Computer(tempfile::tempdir().unwrap());
                std::fs::create_dir_all(c.at("etc/stewpot")).unwrap();
                std::fs::write(c.at("etc/stewpot/config.toml"), "mode = \"plan\"\n").unwrap();
                for p in ["etc", "etc/stewpot"] {
                    c.mode(p, 0o755);
                }
                c.mode("etc/stewpot/config.toml", 0o644);
                c
            }
            fn at(&self, p: &str) -> PathBuf {
                self.0.path().join(p)
            }
            fn mode(&self, p: &str, m: u32) {
                std::fs::set_permissions(self.at(p), std::fs::Permissions::from_mode(m)).unwrap();
            }
            fn place(&self) -> Place {
                Place::for_tests(&self.at("etc/stewpot/config.toml"), self.0.path())
            }
            fn refused(&self, why: &str) {
                let e = self.place().read().unwrap_err();
                assert!(e.contains(why) && e.contains("does not start any session"), "{why}: {e}");
            }
        }

        #[test]
        fn only_a_file_that_nobody_else_can_change_counts() {
            let c = Computer::new();
            assert_eq!(c.place().read().unwrap().cfg.mode, Some(Mode::Plan));
            for (p, m) in [("etc/stewpot/config.toml", 0o664), ("etc/stewpot/config.toml", 0o646), ("etc/stewpot", 0o775), ("etc", 0o757)] {
                let was = std::fs::metadata(c.at(p)).unwrap().permissions();
                c.mode(p, m);
                c.refused("can be written by others");
                std::fs::set_permissions(c.at(p), was).unwrap();
            }
            c.place().read().unwrap();
            // It belongs to somebody else than the administrator.
            let other = Place { owner: c.place().owner + 1, ..c.place() };
            assert!(other.read().unwrap_err().contains("not to the administrator"));
        }

        #[test]
        fn a_file_that_cannot_be_used_is_no_missing_file() {
            let c = Computer::new();
            std::fs::write(c.at("etc/stewpot/config.toml"), "mode = \"plan").unwrap();
            c.refused("line 1");
            std::fs::write(c.at("etc/stewpot/config.toml"), "mood = \"plan\"").unwrap();
            c.refused("mood");
            // Root can read everything.
            if c.place().owner != 0 {
                c.mode("etc/stewpot/config.toml", 0o000);
                c.refused("cannot be read");
                c.mode("etc/stewpot", 0o600);
                c.refused("cannot be looked at");
                c.mode("etc/stewpot", 0o755);
            }
            std::fs::remove_file(c.at("etc/stewpot/config.toml")).unwrap();
            assert!(c.place().read().unwrap().path.is_none(), "there is none");
            c.mode("etc/stewpot", 0o777);
            c.refused("somebody else could have removed it");
            c.mode("etc/stewpot", 0o755);
            std::fs::create_dir(c.at("etc/stewpot/config.toml")).unwrap();
            c.refused("is not a file");
            std::fs::remove_dir(c.at("etc/stewpot/config.toml")).unwrap();
            std::fs::remove_dir(c.at("etc/stewpot")).unwrap();
            c.mode("etc", 0o777);
            assert!(c.place().read().unwrap().path.is_none(), "nobody set this up");
        }

        #[test]
        fn links_are_followed_only_through_protected_places() {
            let c = Computer::new();
            let file = c.at("etc/stewpot/config.toml");
            std::fs::create_dir_all(c.at("managed/v1")).unwrap();
            std::fs::rename(&file, c.at("managed/v1/s.toml")).unwrap();
            c.mode("managed", 0o755);
            c.mode("managed/v1", 0o755);
            symlink("v1", c.at("managed/now")).unwrap();
            symlink("../../managed/now/s.toml", &file).unwrap();
            assert_eq!(c.place().read().unwrap().cfg.mode, Some(Mode::Plan));
            // The folder of the target counts, and the one that has the link in the middle.
            for p in ["managed/v1", "managed"] {
                c.mode(p, 0o777);
                c.refused("can be written by others");
                c.mode(p, 0o755);
            }
            std::fs::remove_file(c.at("managed/v1/s.toml")).unwrap();
            c.refused("leads nowhere");
            std::fs::remove_file(&file).unwrap();
            symlink("config.toml", &file).unwrap();
            c.refused("too many links");
            std::fs::remove_file(&file).unwrap();
            std::fs::remove_dir(c.at("etc/stewpot")).unwrap();
            symlink("gone", c.at("etc/stewpot")).unwrap();
            c.refused("leads nowhere");
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn an_access_list_that_lets_others_write_is_seen() {
            let c = Computer::new();
            let chmod = |acl: &str, p: &str| assert!(std::process::Command::new("/bin/chmod").arg("+a").arg(acl).arg(c.at(p)).status().unwrap().success());
            chmod("everyone allow read", "etc/stewpot/config.toml");
            chmod("everyone deny delete", "etc");
            c.place().read().unwrap();
            chmod("everyone allow add_file", "etc/stewpot");
            c.refused("access list");
            // One that cannot be looked at is not the same as none.
            if c.place().owner != 0 {
                c.mode("etc/stewpot", 0o600);
                assert!(acl_problem(&c.at("etc/stewpot/config.toml")).unwrap().contains("cannot be looked at"));
                c.mode("etc/stewpot", 0o755);
            }
        }

        #[test]
        fn there_is_one_place() {
            assert_eq!(Place::default().path(), Path::new("/etc/stewpot/config.toml"));
        }
    }
}

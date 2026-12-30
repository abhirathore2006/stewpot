//! Version 2 of a plugin's manifest (PLG-6, PLG-17): each part says itself what it may use, and there are
//! settings, which the user fills in.
//!
//! A string can hold `${settings.NAME}`. Where it names a host, only a setting of the kind `host` fits: the
//! user who fills it in lets the plugin contact that one. A secret is never put into a string. Stewpot adds it
//! to requests on their way out, and only while it still goes where it went when the user typed it.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use stewpot_protocol::flags::FlagStage;
use stewpot_protocol::{Effect, GuardAction, GuardMoment, GuardrailRule, PluginSetting, PluginSettingKind as Kind, RuleSpec, SandboxGrant};

use crate::config::AgentDef;
use crate::credentials::{check_goes, check_host, visible, CredentialRule};
use crate::declarative::{CommandCaps, CommandToolToml};
use crate::plugins::{err, valid_name, PluginError, MANIFEST};

/// Longest text of a setting, in characters.
const MAX_TEXT: usize = 2000;
/// Most settings, and most hosts, paths or methods of a secret.
const MAX_SETTINGS: usize = 50;
const MAX_LIST: usize = 20;
const MAX_MODELS: usize = 200;

/// What one part may use. Nothing else is allowed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    /// Hosts.
    #[serde(default)]
    pub network: Vec<String>,
    /// Folders and files to read: `workspace`, `workspace/x`, `~/x` or a path that is written out.
    #[serde(default)]
    pub read: Vec<String>,
    /// The same, to change.
    #[serde(default)]
    pub write: Vec<String>,
}

/// `[settings.NAME]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SettingToml {
    #[serde(rename = "type")]
    pub kind: Kind,
    #[serde(default)]
    pub about: String,
    #[serde(default)]
    pub default: Option<Value>,
    /// Parts load without it.
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    /// For a host: it may be on this computer or inside the user's network.
    #[serde(default)]
    pub internal: bool,
    /// For a secret, where it goes, in which header, and the variable that holds a placeholder.
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub header: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub methods: Vec<String>,
    #[serde(default)]
    pub env: Option<String>,
}

/// `[flags.NAME]`: a feature of the plugin that can be on or off (FLG-13).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FlagV2 {
    /// What it does, in one line.
    pub about: String,
    /// How far it is. Only the user turns an experimental one on.
    #[serde(default = "experimental")]
    pub stage: FlagStage,
    /// Whether it is on when nobody says anything.
    #[serde(default)]
    pub default: bool,
}

fn experimental() -> FlagStage {
    FlagStage::Experimental
}

/// `[program]`: one that runs beside Stewpot and serves parts of the plugin (PLG-15).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProgramV2 {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub start: crate::programs::Start,
    /// What it may ask Stewpot for.
    #[serde(default)]
    pub api: Vec<crate::programs::Api>,
    #[serde(default)]
    pub permissions: Permissions,
}

/// `[channels.NAME]`, a way to be notified, `[speech.NAME]`, which turns speech into text, `[memory.NAME]`, which keeps
/// memory, and `[telemetry.NAME]`, which takes telemetry. The program serves them, and gets nothing until the user
/// chooses them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChosenV2 {
    pub about: String,
}

/// `[commands.NAME]`: a prompt in a file of the plugin, or one that its program writes each time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommandV2 {
    /// The flag of the plugin that it is there with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag: Option<String>,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub served: bool,
    /// For one that the program serves. A file says it itself.
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub hint: String,
}

/// `[themes.NAME]`: what it is is in a file of the plugin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InFile {
    pub file: String,
}

/// `[tools.NAME]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolV2 {
    /// The flag of the plugin that it is there with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag: Option<String>,
    pub description: String,
    #[serde(default)]
    pub command: Vec<String>,
    /// The program of the plugin does it.
    #[serde(default)]
    pub served: bool,
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub paths: BTreeMap<String, String>,
    #[serde(default)]
    pub effect: Option<Effect>,
    #[serde(default)]
    pub idempotent: bool,
    #[serde(default)]
    pub parallel: bool,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_output: Option<u64>,
    #[serde(default)]
    pub allow_dash_values: bool,
    #[serde(default)]
    pub permissions: Permissions,
}

/// `[[hooks]]`. A program with its arguments, never a shell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HookV2 {
    pub name: String,
    pub event: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub served: bool,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub matcher: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub permissions: Permissions,
}

/// `[mcp_servers.NAME]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ServerV2 {
    /// The flag of the plugin that it is there with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub enabled_tools: Vec<String>,
    #[serde(default)]
    pub instance: Option<String>,
    #[serde(default)]
    pub permissions: Permissions,
}

/// `[guardrails.NAME]`: as in `config.toml`, but a program is one with its arguments and not a line for a shell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GuardV2 {
    pub at: Vec<GuardMoment>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub words: Vec<String>,
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub sensitive: Vec<String>,
    #[serde(default)]
    pub longer_than: Option<u64>,
    #[serde(default)]
    pub ask: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub served: bool,
    #[serde(default)]
    pub then: GuardAction,
    #[serde(default)]
    pub permissions: Permissions,
}

/// `[checks.NAME]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckV2 {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub timeout: Option<u64>,
    #[serde(default)]
    pub when: crate::checks::When,
    #[serde(default)]
    pub parallel: bool,
    #[serde(default)]
    pub before: bool,
    #[serde(default)]
    pub permissions: Permissions,
}

/// `[lsp_servers.NAME]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LspV2 {
    /// The flag of the plugin that it is there with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag: Option<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub extensions: Vec<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub initialization_options: Value,
    #[serde(default)]
    pub settings: Value,
    #[serde(default)]
    pub diagnostics_timeout: Option<u64>,
    #[serde(default)]
    pub permissions: Permissions,
}

/// A manifest with `api_version = 2`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestV2 {
    pub api_version: u32,
    #[serde(default)]
    pub min_stewpot: Option<String>,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub settings: BTreeMap<String, SettingToml>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub flags: BTreeMap<String, FlagV2>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub tools: BTreeMap<String, ToolV2>,
    #[serde(default)]
    pub hooks: Vec<HookV2>,
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, ServerV2>,
    #[serde(default)]
    pub agents: BTreeMap<String, AgentDef>,
    #[serde(default)]
    pub themes: BTreeMap<String, InFile>,
    #[serde(default)]
    pub commands: BTreeMap<String, CommandV2>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub channels: BTreeMap<String, ChosenV2>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub speech: BTreeMap<String, ChosenV2>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub memory: BTreeMap<String, ChosenV2>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub telemetry: BTreeMap<String, ChosenV2>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub panels: BTreeMap<String, crate::panels::PanelV2>,
    #[serde(default)]
    pub program: Option<ProgramV2>,
    #[serde(default)]
    pub guardrails: BTreeMap<String, GuardV2>,
    #[serde(default)]
    pub checks: BTreeMap<String, CheckV2>,
    #[serde(default)]
    pub lsp_servers: BTreeMap<String, LspV2>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderV2>,
    #[serde(default)]
    pub external_agents: BTreeMap<String, ExternalV2>,
    #[serde(default)]
    pub deny: Vec<RuleSpec>,
}

/// An API for models that Stewpot speaks itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    /// Chat Completions of OpenAI, as most servers have it.
    Openai,
    /// Messages of Anthropic.
    Anthropic,
}

impl Api {
    /// What it adds to the base address.
    pub(crate) fn path(self) -> &'static str {
        match self {
            Api::Openai => "/chat/completions",
            Api::Anthropic => "/v1/messages",
        }
    }
}

/// `[providers.NAME]`: models at an address or of the plugin's program, `plugin.PLUGIN/MODEL` in a session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderV2 {
    /// The API at the address. Both are there, or it is served.
    #[serde(default)]
    pub api: Option<Api>,
    #[serde(default)]
    pub base_url: Option<String>,
    /// Its program answers for them.
    #[serde(default)]
    pub served: bool,
    /// Its models take pictures, or PDFs as they are. For those that are served.
    #[serde(default)]
    pub pictures: bool,
    #[serde(default)]
    pub pdfs: bool,
    /// `settings.NAME`, a secret.
    #[serde(default)]
    pub key: Option<String>,
    pub models: Vec<String>,
    /// Tokens of context of its models.
    #[serde(default)]
    pub context: Option<u64>,
}

/// `[external_agents.NAME]`: a program that speaks ACP, or the address of an agent that speaks A2A. The session's
/// project is there without being named.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExternalV2 {
    pub description: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The ACP mode it has to work in.
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// `settings.NAME`, a secret, for one at an address.
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub permissions: Permissions,
}

impl ExternalV2 {
    /// The secret that is its key.
    pub fn setting(&self) -> Option<&str> {
        self.key.as_deref().and_then(|k| k.strip_prefix("settings."))
    }
}

impl ProviderV2 {
    /// The API and the address, if they are not served.
    pub fn at(&self) -> Option<(Api, &String)> {
        self.api.zip(self.base_url.as_ref())
    }

    /// The secret that is its key.
    pub fn setting(&self) -> Option<&str> {
        self.key.as_deref().and_then(|k| k.strip_prefix("settings."))
    }
}

/// What the user set, by name. For a secret: the ID of the stored key, and where it was to go.
pub(crate) type Given = BTreeMap<String, Value>;

/// Whether this Stewpot is new enough.
pub(crate) fn check_min(name: &str, min: &str) -> Result<(), PluginError> {
    let have = env!("CARGO_PKG_VERSION");
    let parts = |v: &str| v.split('.').map(|p| p.parse::<u64>().ok()).collect::<Option<Vec<_>>>().filter(|p| p.len() <= 3);
    let whole = |v: Vec<u64>| [v[0], v.get(1).copied().unwrap_or(0), v.get(2).copied().unwrap_or(0)];
    let want = parts(min).ok_or_else(|| err(format!("plugin {name}: min_stewpot is not a version such as 0.2")))?;
    match parts(have.split('-').next().unwrap_or(have)) {
        Some(h) if whole(h.clone()) < whole(want) => Err(err(format!("plugin {name} needs Stewpot {min} or newer; this is {have}"))),
        _ => Ok(()),
    }
}

/// The names in `${settings.NAME}`.
fn named(s: &str) -> Vec<&str> {
    s.split("${settings.").skip(1).map(|r| r.split('}').next().unwrap_or_default()).collect()
}

impl SettingToml {
    fn check(&self, name: &str) -> Result<(), String> {
        let secret = self.kind == Kind::Secret;
        if !valid_name(name) {
            return Err("its name must use lowercase letters, digits, - and _".into());
        }
        if self.about.trim().is_empty() || self.about.chars().count() > 300 || self.about.contains(char::is_control) {
            return Err("about must say in one line what it is for".into());
        }
        let only = |used: bool, what: &str, kind: Kind| (used && self.kind != kind).then(|| format!("{what} does not fit its type"));
        let wrong = [
            only(!self.options.is_empty(), "options", Kind::Choice),
            only(self.min.is_some() || self.max.is_some(), "min or max", Kind::Number),
            only(self.internal, "internal", Kind::Host),
            only(!self.hosts.is_empty() || self.header.is_some() || !self.paths.is_empty() || !self.methods.is_empty() || self.env.is_some(), "hosts, header, paths, methods or env", Kind::Secret),
        ];
        if let Some(w) = wrong.into_iter().flatten().next() {
            return Err(w);
        }
        if self.kind == Kind::Choice && (self.options.is_empty() || self.options.len() > MAX_LIST || self.options.iter().any(|o| o.is_empty() || o.len() > 100 || o.contains(char::is_control))) {
            return Err(format!("options must be 1 to {MAX_LIST} words"));
        }
        if secret {
            if self.hosts.is_empty() || [self.hosts.len(), self.paths.len(), self.methods.len()].iter().any(|n| *n > MAX_LIST) {
                return Err("hosts must say where it goes".into());
            }
            let (header, prefix) = self.header();
            if !visible(&prefix) {
                return Err("its header has characters that a header cannot carry".into());
            }
            for p in self.paths.iter().map(Some).chain(self.paths.is_empty().then_some(None)) {
                check_goes(&self.methods, p.map(String::as_str), &header, self.env.as_deref())?;
            }
        }
        match &self.default {
            Some(_) if matches!(self.kind, Kind::Secret | Kind::Host) => Err("a plugin cannot fill in a host or a secret for the user".into()),
            Some(v) => self.value(v).map(|_| ()),
            None => Ok(()),
        }
    }

    /// The header, and the text before the value.
    pub fn header(&self) -> (String, String) {
        match self.header.as_deref().unwrap_or("Authorization: Bearer").split_once(':') {
            Some((h, p)) if !p.trim().is_empty() => (h.trim().into(), format!("{} ", p.trim())),
            Some((h, _)) => (h.trim().into(), String::new()),
            None => (self.header.clone().unwrap_or_default(), String::new()),
        }
    }

    /// A value for it as it is kept. Not for a secret.
    pub fn value(&self, v: &Value) -> Result<Value, String> {
        match (self.kind, v) {
            (Kind::Text, Value::String(s)) if s.chars().count() <= MAX_TEXT && !s.contains(char::is_control) => Ok(v.clone()),
            (Kind::Text, _) => Err(format!("it is one line of at most {MAX_TEXT} characters")),
            (Kind::Number, Value::Number(n)) => {
                let n = n.as_f64().unwrap_or(f64::NAN);
                let fits = n.is_finite() && self.min.is_none_or(|m| n >= m) && self.max.is_none_or(|m| n <= m);
                let range = [self.min.map(|m| format!("from {m}")), self.max.map(|m| format!("up to {m}"))].into_iter().flatten().collect::<Vec<_>>().join(" ");
                fits.then(|| v.clone()).ok_or_else(|| format!("it is a number {range}").trim().to_string())
            }
            (Kind::Number, _) => Err("it is a number".into()),
            (Kind::Switch, Value::Bool(_)) => Ok(v.clone()),
            (Kind::Switch, _) => Err("it is true or false".into()),
            (Kind::Choice, Value::String(s)) if self.options.contains(s) => Ok(v.clone()),
            (Kind::Choice, _) => Err(format!("it is one of {}", self.options.join(", "))),
            (Kind::Host, Value::String(s)) => {
                let internal = "use --allow-internal if it is inside your network";
                let (host, port) = check_host(s.trim(), self.internal).map_err(|e| e.replace(internal, "the plugin does not say that it can be inside your network"))?;
                Ok(Value::String(if port == 443 { host } else { format!("{host}:{port}") }))
            }
            (Kind::Host, _) => Err("it is the name of a host".into()),
            (Kind::Secret, _) => Err("it is a secret".into()),
        }
    }
}

/// The manifest with what the user set.
pub(crate) struct Filled<'a> {
    m: &'a ManifestV2,
    given: &'a Given,
}

impl ManifestV2 {
    pub fn parse(text: &str, name: &str) -> Result<ManifestV2, PluginError> {
        let m: ManifestV2 = toml::from_str(text).map_err(|e| err(format!("plugin {name}: {MANIFEST}: {e}\nIt may be for a newer Stewpot; this is {}", env!("CARGO_PKG_VERSION"))))?;
        m.check().map_err(|(part, why)| err(format!("plugin {}: {part}: {why}", m.name)))?;
        Ok(m)
    }

    /// The parts that are there only with a flag: kind, name in the manifest, and flag. What keeps an agent from
    /// something, such as a hook, a guardrail or a check, cannot have one: a project may turn a flag off (FLG-5).
    pub fn with_flags(&self) -> Vec<(&'static str, &String, &String)> {
        let tools = self.tools.iter().map(|(n, p)| ("tool", n, &p.flag));
        let commands = self.commands.iter().map(|(n, p)| ("command", n, &p.flag));
        let servers = self.mcp_servers.iter().map(|(n, p)| ("mcp_server", n, &p.flag));
        let lsp = self.lsp_servers.iter().map(|(n, p)| ("lsp_server", n, &p.flag));
        tools.chain(commands).chain(servers).chain(lsp).filter_map(|(kind, n, f)| Some((kind, n, f.as_ref()?))).collect()
    }

    /// Everything that can be told without the user's settings.
    fn check(&self) -> Result<(), (String, String)> {
        if !valid_name(&self.name) {
            return Err(("name".into(), "use lowercase letters, digits, - and _".into()));
        }
        crate::config::check_rules(self.deny.iter()).map_err(|e| ("deny".into(), e))?;
        if self.settings.len() > MAX_SETTINGS {
            return Err(("settings".into(), format!("there can be {MAX_SETTINGS}")));
        }
        for (name, s) in &self.settings {
            let at = |e| (format!("setting {name}"), e);
            s.check(name).map_err(at)?;
            for h in &s.hosts {
                self.fits(h, true).map_err(at)?;
                if named(h).is_empty() {
                    check_host(h, false).map_err(at)?;
                }
            }
        }
        if self.flags.len() > MAX_SETTINGS {
            return Err(("flags".into(), format!("there can be {MAX_SETTINGS}")));
        }
        for (name, f) in &self.flags {
            let at = |e: &str| (format!("flag {name}"), e.to_string());
            own_name(name).map_err(|e| at(&e))?;
            if f.about.trim().is_empty() || f.about.chars().count() > 300 || f.about.contains(char::is_control) {
                return Err(at("about must say in one line what it does"));
            }
            if f.stage == FlagStage::Experimental && f.default {
                return Err(at("one that is experimental is off by default"));
            }
        }
        for (kind, name, flag) in self.with_flags() {
            if !self.flags.contains_key(flag) {
                return Err((format!("{kind} {name}"), format!("its flag {flag} is not under [flags]")));
            }
        }
        for (key, t) in &self.tools {
            let at = |e| (format!("tool {key}"), e);
            self.permissions(&t.permissions).map_err(at)?;
            if t.effect == Some(Effect::ReadOnly) && !t.permissions.write.is_empty() {
                return Err(at("effect is read_only, and its permissions have write".into()));
            }
            if t.served {
                self.served(t.command.is_empty() && t.paths.is_empty() && !t.allow_dash_values, &t.permissions).map_err(at)?;
                if t.effect == Some(Effect::ReadOnly) && self.program.as_ref().is_some_and(|p| !p.permissions.write.is_empty()) {
                    return Err(at("effect is read_only, and the permissions of the program have write".into()));
                }
                crate::programs::check_tool(key, t).map_err(at)?;
                continue;
            }
            self.program(t.command.first()).and_then(|()| no_network(t.command.first(), &t.permissions)).map_err(at)?;
            t.command.iter().try_for_each(|a| self.fits(a, false)).map_err(at)?;
            // As it will be with values. No value has braces of its own that count.
            let folders = |s: &str| crate::plugins::OWN_VARS.iter().fold(s.to_string(), |s, v| s.replace(&format!("${{{v}}}"), "/x"));
            let sample = |s: &str| Ok(self.settings.keys().fold(folders(s), |s, k| s.replace(&format!("${{settings.{k}}}"), "x")));
            crate::declarative::validate(key, &t.as_v1(&sample).map_err(at)?).map_err(at)?;
        }
        for (i, h) in self.hooks.iter().enumerate() {
            let at = |e| (format!("hook {}", h.name), e);
            if !valid_name(&h.name) || self.hooks[..i].iter().any(|o| o.name == h.name) {
                return Err(at("each has a name of its own, of lowercase letters, digits, - and _".into()));
            }
            if ![crate::hooks::SHARED_EVENTS, crate::hooks::OWN_EVENTS].iter().any(|e| e.contains(&h.event.as_str())) {
                return Err(at(format!("there is no event {}", h.event)));
            }
            self.permissions(&h.permissions).map_err(at)?;
            if h.served {
                self.served(h.command.is_empty() && h.args.is_empty(), &h.permissions).map_err(at)?;
                continue;
            }
            self.program(Some(&h.command)).and_then(|()| no_network(Some(&h.command), &h.permissions)).map_err(at)?;
            h.args.iter().try_for_each(|a| self.fits(a, false)).map_err(at)?;
        }
        for (name, s) in &self.mcp_servers {
            let at = |e| (format!("MCP server {name}"), e);
            if !valid_name(name) {
                return Err(at("its name must use lowercase letters, digits, - and _".into()));
            }
            match (&s.command, &s.url) {
                (Some(c), None) => self.program(Some(c)).and_then(|()| no_network(Some(c), &s.permissions)).map_err(at)?,
                (None, Some(u)) => {
                    self.fits(u, true).map_err(at)?;
                    let sample = self.settings.keys().fold(u.clone(), |s, k| s.replace(&format!("${{settings.{k}}}"), "host.example"));
                    let host = sample.strip_prefix("https://").and_then(|r| r.split('/').next()).ok_or_else(|| at("its address must start with https://".into()))?;
                    check_host(host, false).map_err(at)?;
                    if s.permissions != Permissions::default() || !s.args.is_empty() || !s.env.is_empty() {
                        return Err(at("args, env and permissions are for a program, and this one is elsewhere".into()));
                    }
                }
                _ => return Err(at("it has either a command or a url".into())),
            }
            if s.instance.as_deref().is_some_and(|i| !matches!(i, "shared" | "per_session")) {
                return Err(at("instance is shared or per_session".into()));
            }
            self.permissions(&s.permissions).map_err(at)?;
            s.args.iter().try_for_each(|a| self.fits(a, false)).and_then(|()| self.vars(&s.env)).map_err(at)?;
        }
        if self.guardrails.len() > MAX_SETTINGS {
            return Err(("guardrails".into(), format!("there can be {MAX_SETTINGS}")));
        }
        for (name, g) in &self.guardrails {
            let at = |e| (format!("guardrail {name}"), e);
            own_name(name).map_err(at)?;
            g.words.iter().chain(&g.ask).try_for_each(|t| self.fits(t, false)).map_err(at)?;
            match &g.command {
                c if g.served => self.served(c.is_none() && g.args.is_empty(), &g.permissions).map_err(at)?,
                Some(c) => self.run((c, &g.args), &g.permissions).map_err(at)?,
                None if g.permissions != Permissions::default() || !g.args.is_empty() => return Err(at("args and permissions are for a program, and it has none".into())),
                None => {}
            }
            let sample = |s: &str| Ok(self.settings.keys().fold(s.to_string(), |s, k| s.replace(&format!("${{settings.{k}}}"), "x")));
            g.rule(&self.name, name, &sample).and_then(|r| crate::guardrails::usable(&r)).map_err(at)?;
        }
        for (name, c) in &self.checks {
            let at = |e| (format!("check {name}"), e);
            own_name(name).map_err(at)?;
            self.run((&c.command, &c.args), &c.permissions).map_err(at)?;
            crate::checks::ChecksToml { rounds: None, each: [(name.clone(), c.as_toml(c.command.clone()))].into() }.check().map_err(at)?;
        }
        for (name, l) in &self.lsp_servers {
            let at = |e| (format!("language server {name}"), e);
            own_name(name).map_err(at)?;
            self.run((&l.command, &l.args), &l.permissions).map_err(at)?;
            self.vars(&l.env).map_err(at)?;
            crate::lsp::LspToml { idle_timeout: None, each: [(name.clone(), l.as_toml(l.command.clone(), l.args.clone(), l.env.clone()))].into() }.check().map_err(at)?;
            if !l.permissions.read.iter().chain(&l.permissions.write).any(|f| f == "workspace") {
                return Err(at("it cannot say anything about a project that it does not read: its permissions need read = [\"workspace\"]".into()));
            }
        }
        let mut models = std::collections::BTreeSet::new();
        for (name, p) in &self.providers {
            let at = |e: &str| (format!("model provider {name}"), e.to_string());
            own_name(name).map_err(|e| at(&e))?;
            match p.at() {
                Some(_) if p.served || p.pictures || p.pdfs => return Err(at("it has a base_url, so served, pictures and pdfs are not for it")),
                Some((_, u)) => _ = self.where_to(u).map_err(|e| at(&format!("base_url: {e}")))?,
                None if !p.served || p.api.is_some() || p.base_url.is_some() => return Err(at("it has either api and base_url, or served = true")),
                None => self.served(p.key.is_none(), &Permissions::default()).map_err(|_| at("served needs a [program], and no key: its program has none"))?,
            }
            if p.models.is_empty() || p.models.len() > MAX_MODELS {
                return Err(at(&format!("models must name 1 to {MAX_MODELS}")));
            }
            if let Some(m) = p.models.iter().find(|m| m.is_empty() || m.len() > 150 || !m.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:/@".contains(&b))) {
                return Err(at(&format!("{m:?} is not the name of a model")));
            }
            if let Some(m) = p.models.iter().find(|m| !models.insert(m.as_str())) {
                return Err(at(&format!("the model {m} is there twice")));
            }
            if let Some(k) = &p.key {
                if !p.setting().is_some_and(|s| self.settings.get(s).is_some_and(|d| d.kind == Kind::Secret)) {
                    return Err(at(&format!("key is {k:?}; name a setting of the type secret, such as settings.key")));
                }
            }
        }
        for (name, a) in &self.external_agents {
            let at = |e: String| (format!("external agent {name}"), e);
            own_name(name).map_err(at)?;
            if a.description.trim().is_empty() || a.description.chars().count() > 300 || a.description.contains(char::is_control) {
                return Err(at("its description must say in one line what it is good for".into()));
            }
            match (&a.command, &a.url) {
                (Some(c), None) => {
                    self.run((c, &a.args), &a.permissions).and_then(|()| self.vars(&a.env)).map_err(at)?;
                    if crate::wasm::is(c) {
                        return Err(at("it is WebAssembly, which cannot reach a model or start programs".into()));
                    }
                    if a.permissions.read.iter().chain(&a.permissions.write).any(|f| f == "workspace" || f.starts_with("workspace/")) {
                        return Err(at("it works in the project of its session, so its permissions do not name workspace".into()));
                    }
                    if a.key.is_some() {
                        return Err(at("key is for an agent at an address; a program gets a secret by its hosts".into()));
                    }
                }
                (None, Some(u)) => {
                    self.where_to(u).map_err(at)?;
                    if a.permissions != Permissions::default() || !a.args.is_empty() || !a.env.is_empty() || a.mode.is_some() {
                        return Err(at("args, env, mode and permissions are for a program, and this one is elsewhere".into()));
                    }
                    if let Some(k) = &a.key {
                        let d = a.setting().and_then(|s| self.settings.get(s)).filter(|d| d.kind == Kind::Secret).ok_or_else(|| at(format!("key is {k:?}; name a setting of the type secret, such as settings.key")))?;
                        // Its card says at which path of this host it is spoken to.
                        if !d.paths.is_empty() || !d.methods.is_empty() {
                            return Err(at("its key goes with every request to it, so that setting has no paths or methods".into()));
                        }
                    }
                }
                _ => return Err(at("it has either a command or a url".into())),
            }
        }
        for (name, a) in &self.agents {
            crate::plugins::check_agent(name, a).map_err(|e| (format!("subagent {name}"), e))?;
        }
        if let Some(p) = &self.program {
            let at = |e: String| ("program".to_string(), e);
            self.run((&p.command, &p.args), &p.permissions).map_err(at)?;
            if p.permissions.read.iter().chain(&p.permissions.write).any(|f| f == "workspace" || f.starts_with("workspace/")) {
                return Err(at("it runs for all projects, so its permissions cannot have workspace".into()));
            }
        }
        for (name, c) in &self.commands {
            let at = |e: String| (format!("command {name}"), e);
            match (&c.file, c.served) {
                (Some(_), false) if c.description.is_empty() && c.hint.is_empty() => {}
                (Some(_), false) => return Err(at("description and hint are in its file".into())),
                (None, true) if self.program.is_none() => return Err(at("served needs a [program]".into())),
                (None, true) => crate::commands::check_line(&c.description, "description").and_then(|()| crate::commands::check_line(&c.hint, "hint")).and_then(|()| if c.description.trim().is_empty() { Err("it has no description".into()) } else { Ok(()) }).map_err(at)?,
                _ => return Err(at("it has either a file or served = true".into())),
            }
        }
        for (what, n) in [("commands", self.commands.len()), ("channels", self.channels.len()), ("speech", self.speech.len()), ("memory", self.memory.len()), ("telemetry", self.telemetry.len()), ("panels", self.panels.len())] {
            if n > MAX_SETTINGS {
                return Err((what.into(), format!("there can be {MAX_SETTINGS}")));
            }
        }
        for (what, name, c) in self.chosen() {
            let at = |e: String| (format!("{what} {name}"), e);
            crate::commands::check_line(&c.about, "about").map_err(at)?;
            match () {
                _ if self.program.is_none() => return Err(at("it needs a [program], which serves it".into())),
                _ if c.about.trim().is_empty() => return Err(at("about does not say what it does".into())),
                _ => {}
            }
        }
        for (name, p) in &self.panels {
            let at = |e: String| (format!("panel {name}"), e);
            crate::commands::check_line(&p.title, "title").map_err(at)?;
            match () {
                _ if self.program.is_none() => return Err(at("it needs a [program], which serves it".into())),
                _ if p.title.trim().is_empty() => return Err(at("it has no title".into())),
                _ => {}
            }
        }
        let files = self.themes.iter().map(|(n, f)| ("theme", n, Some(&f.file))).chain(self.commands.iter().map(|(n, c)| ("command", n, c.file.as_ref()))).chain(self.chosen().map(|(what, n, _)| (what, n, None))).chain(self.panels.iter().map(|(n, p)| ("panel", n, p.page.as_ref())));
        for (what, name, file) in files {
            let at = |e: &str| (format!("{what} {name}"), e.to_string());
            if !crate::commands::is_name(name) {
                return Err(at("its name must be of small letters, digits and -, at most 40"));
            }
            if file.is_some_and(|f| f.is_empty() || !Path::new(f).components().all(|c| matches!(c, std::path::Component::Normal(_)))) {
                return Err(at("file must name a file inside the plugin"));
            }
        }
        for s in &self.skills {
            if !Path::new(s).components().all(|c| matches!(c, std::path::Component::Normal(_))) {
                return Err(("skills".into(), format!("{s} must be a folder inside the plugin")));
            }
        }
        Ok(())
    }

    /// Its themes and commands in `root`, one line each. One that cannot be used refuses the plugin, as whoever
    /// wrote it can see that before anybody else does.
    pub fn in_files(&self, root: &Path) -> Result<Vec<String>, PluginError> {
        let mut out = vec![];
        for (name, f) in &self.themes {
            let of = crate::themes::Origin::Plugin { plugin: self.name.clone(), name: name.clone(), root: root.into() };
            let t = crate::themes::load(&root.join(&f.file), &of).map_err(|e| err(format!("plugin {}: theme {name}: {e}", self.name)))?;
            out.push(format!("theme {}.{name}: {}", self.name, t.info.name));
        }
        for (name, p) in &self.panels {
            if let Some(file) = &p.page {
                crate::panels::read_page(&root.join(file)).map_err(|e| err(format!("plugin {}: panel {name}: {e}", self.name)))?;
            }
        }
        for (name, c) in &self.commands {
            let Some(file) = &c.file else {
                out.push(format!("command /{}.{name}, whose text its program writes each time: {}", self.name, c.description));
                continue;
            };
            let (c, unused) = self.command(name, &root.join(file)).map_err(|e| err(format!("plugin {}: command {name}: {e}", self.name)))?;
            if !unused.is_empty() {
                return Err(err(format!("plugin {}: command {name}: there is no {}", self.name, unused.join(", "))));
            }
            out.push(format!("command /{}: {}", c.info.name, c.info.description));
        }
        Ok(out)
    }

    fn command(&self, name: &str, file: &Path) -> Result<(crate::commands::Command, Vec<String>), String> {
        crate::commands::load(file, (format!("{}.{name}", self.name), stewpot_protocol::CommandFrom::Plugin, Some(self.name.clone())))
    }

    /// A program of the plugin, its arguments and what it may use.
    fn run(&self, (command, args): (&String, &[String]), p: &Permissions) -> Result<(), String> {
        self.permissions(p)?;
        self.program(Some(command))?;
        no_network(Some(command), p)?;
        args.iter().try_for_each(|a| self.fits(a, false))
    }

    /// An address that Stewpot itself connects to: its host, and whether that may be inside the user's network.
    fn where_to(&self, url: &str) -> Result<(String, bool), String> {
        self.fits(url, true)?;
        let internal = named(url).iter().any(|n| self.settings.get(*n).is_some_and(|s| s.internal));
        let sample = self.settings.keys().fold(url.to_string(), |s, k| s.replace(&format!("${{settings.{k}}}"), "host.example"));
        let rest = sample.strip_prefix("https://").or_else(|| sample.strip_prefix("http://").filter(|_| internal));
        let (host, path) = rest.map(|r| r.split_once('/').unwrap_or((r, ""))).ok_or("it must start with https://; http:// is for a host setting with internal = true")?;
        check_host(host, false)?;
        if !path.is_empty() {
            check_goes(&[], Some(&format!("/{path}")), "x", None)?;
        }
        // The whole of one, so that `https://${settings.a}.example.com` is not another host than the user typed.
        let whole = url.split("://").nth(1).and_then(|r| r.split('/').next()).unwrap_or_default();
        if !named(url).is_empty() && !(named(whole).len() == 1 && named(url).len() == 1 && whole.starts_with("${settings.") && whole.ends_with('}')) {
            return Err("a setting in it is the whole host".into());
        }
        Ok((host.into(), internal))
    }

    /// Variables of a program.
    fn vars(&self, env: &BTreeMap<String, String>) -> Result<(), String> {
        if let Some(k) = env.keys().find(|k| check_goes(&[], None, "x", Some(k)).is_err() || crate::plugins::OWN_VARS.contains(&k.as_str())) {
            return Err(format!("it cannot set {k}"));
        }
        env.values().try_for_each(|a| self.fits(a, false))
    }

    /// What each of its programs may use.
    pub fn all_permissions(&self) -> impl Iterator<Item = &Permissions> {
        let (tools, hooks, servers) = (self.tools.values().map(|t| &t.permissions), self.hooks.iter().map(|h| &h.permissions), self.mcp_servers.values().map(|s| &s.permissions));
        let more = self.guardrails.values().map(|g| &g.permissions).chain(self.program.iter().map(|p| &p.permissions)).chain(self.checks.values().map(|c| &c.permissions)).chain(self.lsp_servers.values().map(|l| &l.permissions)).chain(self.external_agents.values().map(|a| &a.permissions));
        tools.chain(hooks).chain(servers).chain(more)
    }

    /// What its program does once the user chooses it.
    fn chosen<'a>(&'a self) -> impl Iterator<Item = (&'static str, &'a String, &'a ChosenV2)> {
        let of = |what: &'static str, all: &'a BTreeMap<String, ChosenV2>| all.iter().map(move |(n, c)| (what, n, c));
        of("channel", &self.channels).chain(of("speech", &self.speech)).chain(of("memory", &self.memory)).chain(of("telemetry", &self.telemetry))
    }

    /// Whether a part can be served by the program. `plain`: it says nothing that is for one of its own.
    fn served(&self, plain: bool, p: &Permissions) -> Result<(), String> {
        match () {
            _ if self.program.is_none() => Err("served needs a [program]".into()),
            _ if !plain || *p != Permissions::default() => Err("it is served by the program, so it has no command, arguments, paths or permissions of its own".into()),
            _ => Ok(()),
        }
    }

    /// All programs that it starts.
    pub fn programs(&self) -> impl Iterator<Item = &String> {
        let more = self.guardrails.values().filter_map(|g| g.command.as_ref()).chain(self.program.iter().map(|p| &p.command)).chain(self.checks.values().map(|c| &c.command)).chain(self.lsp_servers.values().map(|l| &l.command)).chain(self.external_agents.values().filter_map(|a| a.command.as_ref()));
        self.tools.values().filter_map(|t| t.command.first()).chain(self.hooks.iter().filter(|h| !h.served).map(|h| &h.command)).chain(self.mcp_servers.values().filter_map(|s| s.command.as_ref())).chain(more)
    }

    /// Whether a program of it gets to see conversations. Models and external agents see those that the user gives
    /// them, which the install says of each.
    pub fn sees(&self) -> bool {
        use crate::programs::Api;
        let asks = |p: &ProgramV2| p.api.iter().any(|a| matches!(a, Api::SessionsRead | Api::FilesRead | Api::Memory));
        !self.hooks.is_empty() || self.guardrails.values().any(|g| g.command.is_some() || g.served) || self.program.as_ref().is_some_and(asks) || !self.memory.is_empty() || !self.telemetry.is_empty() || !self.speech.is_empty()
    }

    /// The program itself is what the user approves, so nothing is filled into it.
    fn program(&self, c: Option<&String>) -> Result<(), String> {
        let c = c.filter(|c| !c.is_empty()).ok_or("it has no command")?;
        let inside = c.strip_prefix("${PLUGIN_ROOT}/").unwrap_or(c);
        match () {
            _ if inside.contains("${") => Err("its program can only have ${PLUGIN_ROOT}/ in front".into()),
            _ if inside.split('/').any(|p| p == "..") => Err("its program goes up with ..".into()),
            _ if inside.len() == c.len() && c.contains('/') && !Path::new(c).is_absolute() => Err(format!("write ${{PLUGIN_ROOT}}/{c} for a file of the plugin")),
            _ => Ok(()),
        }
    }

    /// Whether what is filled into a string can stand there. `host`: it says where to connect.
    fn fits(&self, s: &str, host: bool) -> Result<(), String> {
        for n in named(s) {
            match self.settings.get(n).map(|d| d.kind) {
                None => return Err(format!("there is no setting {n}")),
                Some(Kind::Secret) => return Err(format!("{n} is a secret, which Stewpot adds to requests itself")),
                Some(k) if host && k != Kind::Host => return Err(format!("{n} is no host, and this says where to connect")),
                Some(_) => {}
            }
        }
        Ok(())
    }

    fn permissions(&self, p: &Permissions) -> Result<(), String> {
        for h in &p.network {
            self.fits(h, true)?;
            // The whole of one, so that `${settings.a}.example.com` is not another host than the user typed.
            let whole = named(h).len() == 1 && h.starts_with("${settings.") && h.ends_with('}');
            let plain = h.strip_prefix("*.").unwrap_or(h);
            if !(whole || *h == "*" || named(h).is_empty() && check_host(plain, false).is_ok_and(|(_, port)| port == 443 && !plain.contains(':'))) {
                return Err(format!("network has {h:?}, which is not a host such as api.example.com"));
            }
        }
        for f in p.read.iter().chain(&p.write) {
            let full = Path::new(f).is_absolute();
            let inside = f.strip_prefix("workspace/").or(f.strip_prefix("~/")).or(f.strip_prefix('/').filter(|_| full))
                .or(f.split_once(':').filter(|_| full).map(|(_, r)| r.trim_start_matches(['/', '\\'])));
            // Every name written out: `~//` would be the whole disk, and `~/.` all of the home folder.
            let plain = |r: &str| r.split(['/', '\\']).all(|p| !p.is_empty() && p != "." && p != "..");
            let named = f == "workspace" || inside.map_or(full && Path::new(f).parent().is_some(), plain);
            // Another name for the disk of macOS, where the home folder does not look like it.
            if !named || f.contains(['*', '?', '$']) || f.to_ascii_lowercase().starts_with("/system/volumes") {
                return Err(format!("{f:?} is not a folder it can name: use workspace, workspace/x, ~/x or a full path"));
            }
        }
        Ok(())
    }

    pub fn filled<'a>(&'a self, given: &'a Given) -> Filled<'a> {
        Filled { m: self, given }
    }
}

/// What the install says of a part without a program of its own.
const SERVED: &str = "its program does that";

/// The name of a part that is known by the plugin's name, a period and its own.
/// A WebAssembly program has no network, and one that asked for it would wait for something that never comes.
fn no_network(command: Option<&String>, p: &Permissions) -> Result<(), String> {
    match command.is_some_and(|c| crate::wasm::is(c)) && !p.network.is_empty() {
        true => Err("it is WebAssembly, which has no network; leave network out of its permissions".into()),
        false => Ok(()),
    }
}

fn own_name(name: &str) -> Result<(), String> {
    if valid_name(name) && name.len() <= 40 { Ok(()) } else { Err("its name must use lowercase letters, digits, - and _, at most 40".into()) }
}

impl GuardV2 {
    /// As in `config.toml`, with `fill` for its texts. The program stands where the line for a shell does.
    pub fn rule(&self, plugin: &str, name: &str, fill: &dyn Fn(&str) -> Result<String, String>) -> Result<GuardrailRule, String> {
        Ok(GuardrailRule {
            // A plugin's own name can take 64 characters.
            name: format!("{plugin}.{name}"),
            at: self.at.clone(),
            tools: self.tools.clone(),
            words: self.words.iter().map(|w| fill(w)).collect::<Result<_, _>>()?,
            pattern: self.pattern.clone(),
            sensitive: self.sensitive.clone(),
            longer_than: self.longer_than,
            ask: self.ask.as_deref().map(fill).transpose()?,
            // Of one that is served it says for people what looks.
            run: if self.served { Some(format!("the program of the plugin {plugin}")) } else { self.command.clone() },
            timeout_ms: self.timeout_ms,
            then: self.then,
        })
    }

    /// For the install, what it looks for and what then happens.
    fn about(&self) -> String {
        let on = |a: &GuardMoment| match a {
            GuardMoment::Request => "requests",
            GuardMoment::Call => "calls",
            GuardMoment::Result => "results",
            GuardMoment::Answer => "answers",
        };
        let then = match self.then {
            GuardAction::Refuse => "refuses it",
            GuardAction::Ask => "asks you",
            GuardAction::Hide => "hides it",
            GuardAction::Report => "writes that to the log",
        };
        let what = match self {
            GuardV2 { served: true, .. } => "asks its program, which gets the text".into(),
            GuardV2 { ask: Some(q), .. } => format!("asks a model \"{q}\""),
            GuardV2 { command: Some(c), args, .. } => format!("runs {}", [std::slice::from_ref(c), args].concat().join(" ")),
            GuardV2 { longer_than: Some(n), .. } => format!("looks for more than {n} characters"),
            GuardV2 { sensitive, .. } if !sensitive.is_empty() => format!("looks for {}", sensitive.join(", ")),
            GuardV2 { words, pattern, .. } => format!("looks for {}", words.iter().chain(pattern).cloned().collect::<Vec<_>>().join(", ")),
        };
        let tools = if self.tools.is_empty() { String::new() } else { format!(" of {}", self.tools.join(", ")) };
        format!("on {}{tools}: {what}, and then {then}", self.at.iter().map(on).collect::<Vec<_>>().join(", "))
    }
}

impl CheckV2 {
    pub fn as_toml(&self, run: String) -> crate::checks::CheckToml {
        crate::checks::CheckToml { run, files: self.files.clone(), timeout: self.timeout, when: self.when, parallel: self.parallel, before: self.before, enabled: true }
    }
}

impl LspV2 {
    pub fn as_toml(&self, command: String, args: Vec<String>, env: BTreeMap<String, String>) -> crate::lsp::LspServerToml {
        let (initialization_options, settings) = (self.initialization_options.clone(), self.settings.clone());
        crate::lsp::LspServerToml { command, args, extensions: self.extensions.clone(), language: self.language.clone(), env, initialization_options, settings, sandbox: None, diagnostics_timeout: self.diagnostics_timeout, enabled: true }
    }
}

impl ToolV2 {
    /// As a command tool, with `fill` for its texts.
    pub fn as_v1(&self, fill: &dyn Fn(&str) -> Result<String, String>) -> Result<CommandToolToml, String> {
        let p = &self.permissions;
        let near = |l: &[String]| l.iter().any(|f| f == "workspace");
        Ok(CommandToolToml {
            description: self.description.clone(),
            command: self.command.iter().map(|a| fill(a)).collect::<Result<_, _>>()?,
            input_schema: self.input_schema.clone().unwrap_or_else(crate::declarative::default_schema),
            paths: self.paths.clone(),
            capabilities: CommandCaps {
                fs_read: p.read.clone(),
                fs_write: p.write.clone(),
                network: p.network.iter().map(|h| fill(h)).collect::<Result<_, _>>()?,
                effect: self.effect,
                idempotent: self.idempotent,
                parallel: self.parallel,
            },
            role: None,
            // Where it may not read, it cannot be either.
            cwd: (!near(&p.read) && !near(&p.write)).then(|| "scratch".into()),
            timeout_ms: self.timeout_ms,
            max_output: self.max_output,
            allow_dash_values: self.allow_dash_values,
        })
    }
}

/// What a hook is limited to. One without a limit gets all of its event.
pub(crate) fn about_matcher(m: Option<&str>) -> String {
    m.filter(|m| !matches!(*m, "" | "*")).map(|m| format!(", for {m}")).unwrap_or_default()
}

/// What the effect of a tool means to the user.
pub(crate) fn about_effect(e: Option<Effect>) -> &'static str {
    match e.unwrap_or(Effect::Mutating) {
        Effect::ReadOnly => ", which says that it only reads and so runs without asking you in auto mode",
        Effect::Mutating => ", can change things",
        Effect::Destructive => ", can delete or publish things",
    }
}

impl Filled<'_> {
    fn is(&self, name: &str) -> Option<Value> {
        let d = self.m.settings.get(name)?;
        // One that does not fit any more, after an update, does not count.
        self.given.get(name).and_then(|v| d.value(v).ok()).or_else(|| d.default.clone())
    }

    /// The text with the settings in it. The error names one that is not set.
    pub fn text(&self, s: &str) -> Result<String, String> {
        let mut out = s.to_string();
        for n in named(s) {
            let v = match self.is(n) {
                Some(Value::String(v)) => v,
                Some(v) => v.to_string(),
                None if self.m.settings.get(n).is_some_and(|d| d.optional) => String::new(),
                None => return Err(format!("its setting {n} is not set; run: stewpot plugin set {} {n}", self.m.name)),
            };
            out = out.replace(&format!("${{settings.{n}}}"), &v);
        }
        Ok(out)
    }

    /// The same for the template of a command, where braces have a meaning.
    pub fn template(&self, s: &str) -> Result<String, String> {
        let mut out = s.to_string();
        for n in named(s) {
            let v = self.text(&format!("${{settings.{n}}}"))?;
            out = out.replace(&format!("${{settings.{n}}}"), &v.replace('{', "{{").replace('}', "}}"));
        }
        Ok(out)
    }

    /// What a part may use. `workspace` stays a word, except where `ws` says what to put there.
    pub fn grant(&self, p: &Permissions, ws: &str) -> Result<SandboxGrant, String> {
        let place = |f: &String| match f.strip_prefix("workspace") {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{ws}{rest}"),
            _ => f.clone(),
        };
        // The proxy goes by the name; the port is that of the request.
        let host = |h: &String| self.text(h).map(|h| h.split(':').next().unwrap_or_default().to_string());
        Ok(SandboxGrant { network: p.network.iter().map(host).collect::<Result<_, _>>()?, read: p.read.iter().map(place).collect(), write: p.write.iter().map(place).collect(), off: false })
    }

    /// Where a secret goes, without its ID. The error names a setting that is missing.
    fn goes(&self, name: &str, d: &SettingToml) -> Result<Vec<CredentialRule>, String> {
        let (header, _) = d.header();
        let internal = d.hosts.iter().flat_map(|h| named(h)).any(|n| self.m.settings.get(n).is_some_and(|h| h.internal));
        let hosts = d.hosts.iter().map(|h| self.text(h).and_then(|h| check_host(&h, internal))).collect::<Result<Vec<_>, _>>()?;
        let one = |path: Option<String>| CredentialRule {
            id: String::new(),
            name: crate::plugins::secret_name(&self.m.name, name),
            hosts: hosts.clone(),
            methods: d.methods.clone(),
            path,
            header: header.clone(),
            env: d.env.clone(),
            allow_internal: internal,
            ca_pem: None,
            // The user typed it in for this plugin and these hosts.
            ask: false,
        };
        Ok(if d.paths.is_empty() { vec![one(None)] } else { d.paths.iter().map(|p| one(Some(p.clone()))).collect() })
    }

    /// Stands for everything that decides where a secret goes.
    fn mark(rules: &[CredentialRule], prefix: &str) -> String {
        crate::ids::sha256_hex(format!("{prefix}\0{:?}", rules.iter().map(|r| (&r.hosts, &r.methods, &r.path, &r.header, r.allow_internal)).collect::<Vec<_>>()).as_bytes())
    }

    /// What to store a secret with: its rule, the text before it in the header, and the mark to keep with its ID.
    pub fn new_secret(&self, name: &str) -> Result<(CredentialRule, String, String), String> {
        let d = self.m.settings.get(name).filter(|d| d.kind == Kind::Secret).ok_or("it is no secret")?;
        let mut rules = self.goes(name, d)?;
        let prefix = d.header().1;
        let mark = Self::mark(&rules, &prefix);
        Ok((rules.swap_remove(0), prefix, mark))
    }

    /// The rules of a secret that is set and goes where it went then.
    fn secret(&self, name: &str, d: &SettingToml) -> Option<Vec<CredentialRule>> {
        let v = self.given.get(name)?;
        let mut rules = self.goes(name, d).ok()?;
        let same = v.get("goes").and_then(Value::as_str) == Some(&Self::mark(&rules, &d.header().1));
        let id = v.get("id").and_then(Value::as_str).filter(|_| same)?;
        rules.iter_mut().for_each(|r| r.id = id.into());
        Some(rules)
    }

    /// The secrets for a part that may contact `hosts`.
    pub fn secrets(&self, hosts: &[String]) -> Vec<CredentialRule> {
        let all = self.m.settings.iter().filter(|(_, d)| d.kind == Kind::Secret).filter_map(|(n, d)| self.secret(n, d)).flatten();
        let mut out: Vec<CredentialRule> = all.collect();
        out.iter_mut().for_each(|r| r.hosts.retain(|(h, _)| crate::plugins::host_within(h, hosts)));
        out.retain(|r| !r.hosts.is_empty());
        out
    }

    /// An address with the settings in it, and whether that may be inside the network.
    pub fn address(&self, url: &str) -> Result<(String, bool), String> {
        let internal = named(url).iter().any(|n| self.m.settings.get(*n).is_some_and(|s| s.internal));
        Ok((self.text(url)?.trim_end_matches('/').to_string(), internal))
    }

    /// The key for this address. It goes where the install said, or nowhere.
    pub fn key(&self, name: &str, url: &str) -> Result<CredentialRule, String> {
        let d = self.m.settings.get(name).ok_or("its key is not set")?;
        let rules = self.secret(name, d).ok_or_else(|| format!("its key {name} is not set; run: stewpot plugin set {} {name}", self.m.name))?;
        let url = url::Url::parse(url).map_err(|_| "that is not a web address")?;
        rules.into_iter().find(|r| crate::plugin_models::covers(r, &url)).ok_or_else(|| format!("its key {name} does not go to {url}, so it is not sent there"))
    }

    /// The settings as clients show them.
    pub fn shown(&self) -> Vec<PluginSetting> {
        let one = |(name, d): (&String, &SettingToml)| {
            let secret = d.kind == Kind::Secret;
            let set = if secret { self.secret(name, d).is_some() } else { self.given.get(name).is_some_and(|v| d.value(v).is_ok()) };
            PluginSetting {
                name: name.clone(),
                kind: d.kind,
                about: d.about.clone(),
                value: if secret { None } else { self.is(name) },
                set,
                needed: !d.optional && !set && d.default.is_none(),
                options: d.options.clone(),
                goes_to: if secret { self.places(d) } else { vec![] },
            }
        };
        // Where a secret goes can depend on the others, so they come first.
        let (secrets, others): (Vec<_>, Vec<_>) = self.m.settings.iter().map(one).partition(|s| s.kind == Kind::Secret);
        others.into_iter().chain(secrets).collect()
    }

    /// Where a secret goes, for a person.
    fn places(&self, d: &SettingToml) -> Vec<String> {
        let paths = if d.paths.is_empty() { vec![String::new()] } else { d.paths.clone() };
        d.hosts.iter().map(|h| self.or_named(h)).flat_map(|h| paths.iter().map(move |p| format!("{h}{p}")).collect::<Vec<_>>()).collect()
    }

    /// The text, or what the user will fill in there.
    fn or_named(&self, s: &str) -> String {
        self.text(s).unwrap_or_else(|_| named(s).iter().fold(s.to_string(), |s, n| s.replace(&format!("${{settings.{n}}}"), &format!("<{n}, which you fill in>"))))
    }

    /// What a part can do, for a person.
    pub fn reach(&self, p: &Permissions) -> String {
        let list = |what: &str, l: Vec<String>| (!l.is_empty()).then(|| format!("{what} {}", l.join(", ")));
        let place = |l: &[String]| l.iter().map(|f| if f == "workspace" { "the project".to_string() } else { f.replacen("workspace/", "the project's ", 1) }).collect();
        let host = |h: &String| if h == "*" { "every host".into() } else { self.or_named(h) };
        let said: Vec<String> = [list("contacts", p.network.iter().map(host).collect()), list("reads", place(&p.read)), list("changes", place(&p.write))].into_iter().flatten().collect();
        if said.is_empty() { "nothing but its own folder".into() } else { said.join("; ") }
    }

    /// What it brings, one line each.
    pub fn does(&self) -> Vec<String> {
        let m = self.m;
        let mut out = vec![];
        for (n, d) in &m.settings {
            out.push(match d.kind {
                Kind::Secret => {
                    let methods = if d.methods.is_empty() { String::new() } else { format!(", with {}", d.methods.join(" and ")) };
                    format!("asks for the secret {n}: Stewpot adds it to requests to {}{methods}. The plugin does not get it", self.places(d).join(", "))
                }
                Kind::Host => format!("asks for the host {n}, which it can then contact{}", if d.internal { ", also inside your network" } else { "" }),
                _ => format!("has the setting {n}"),
            });
        }
        out.extend(m.flags.iter().map(|(n, f)| {
            let of = m.with_flags().into_iter().filter(|w| w.2 == n).map(|w| format!("{} {}", w.0.replace('_', " "), w.1)).collect::<Vec<_>>().join(", ");
            let of = if of.is_empty() { String::new() } else { format!(", with {of}") };
            let stage = serde_json::to_value(f.stage).ok().and_then(|v| Some(v.as_str()?.to_string())).unwrap_or_default();
            format!("feature {}{}.{n}, {stage} and {}: {}{of}", stewpot_protocol::flags::PLUGIN, m.name, if f.default { "on unless you turn it off" } else { "off until you turn it on" }, f.about.trim_end_matches('.'))
        }));
        out.extend(m.tools.iter().map(|(k, t)| format!("tool plugin.{}.{k}{}: {}", m.name, about_effect(t.effect), if t.served { SERVED.into() } else { format!("runs {}; {}", t.command.join(" "), self.reach(&t.permissions)) })));
        out.extend(m.hooks.iter().map(|h| format!("hook {} on {}{}: {}", h.name, h.event, about_matcher(h.matcher.as_deref()), if h.served { SERVED.into() } else { format!("runs {}; {}", [std::slice::from_ref(&h.command), &h.args].concat().join(" "), self.reach(&h.permissions)) })));
        out.extend(m.mcp_servers.iter().map(|(n, s)| {
            let what = match &s.url {
                Some(u) => format!("is at {}", self.or_named(u)),
                None => format!("runs {}{}; {}", s.command.iter().chain(&s.args).map(String::as_str).collect::<Vec<_>>().join(" "), crate::plugins::sets(&s.env), self.reach(&s.permissions)),
            };
            format!("MCP server {}: {what}", crate::plugins::server_name(&m.name, n))
        }));
        out.extend(m.guardrails.iter().map(|(n, g)| format!("guardrail {}.{n} {}{}", m.name, g.about(), g.command.as_ref().map(|_| format!("; {}", self.reach(&g.permissions))).unwrap_or_default())));
        out.extend(m.channels.iter().map(|(n, c)| format!("channel {}.{n}: {}. Your notifications, which name sessions and agents, go to its program once you turn it on: stewpot notifications channel {0}.{n} on", m.name, c.about.trim_end_matches('.'))));
        out.extend(m.speech.iter().map(|(n, c)| format!("speech {}.{n}: {}. What you say in dictation goes to its program once your config.toml has plugin = \"{0}.{n}\" under [dictation]", m.name, c.about.trim_end_matches('.'))));
        out.extend(m.memory.iter().map(|(n, c)| format!("memory {}.{n}: {}. What is remembered of you and your projects goes to its program, and what it gives back into your sessions, once you choose it: stewpot memory store {0}.{n}", m.name, c.about.trim_end_matches('.'))));
        out.extend(m.telemetry.iter().map(|(n, c)| format!("telemetry {}.{n}: {}. Your telemetry goes to its program once you choose it: stewpot telemetry plugin {0}.{n}", m.name, c.about.trim_end_matches('.'))));
        out.extend(m.panels.iter().map(|(n, p)| format!("panel {}.{n}, {}: {}. Its program is told what you press and fill in there{}", m.name, if p.place == stewpot_protocol::PanelPlace::Page { "a page of its own" } else { "beside sessions" }, p.title.trim_end_matches('.'), if p.page.is_some() { ". Browsers show a page of the plugin for it, in a frame without network" } else { "" })));
        let line = |c: &String, args: &[String]| [std::slice::from_ref(c), args].concat().join(" ");
        out.extend(m.program.iter().map(|p| {
            let when = if p.start == crate::programs::Start::Startup { "with Stewpot's service, or else with the first session," } else { "when a part of it is used" };
            let api = p.api.iter().map(|a| format!("; it {}", a.about())).collect::<String>();
            format!("a program that starts {when} and goes on running: runs {}; {}{api}", line(&p.command, &p.args), self.reach(&p.permissions))
        }));
        out.extend(m.checks.iter().map(|(n, c)| {
            let when = if c.when == crate::checks::When::Edit { "after changes and when the agent is done" } else { "when the agent is done" };
            format!("check {}.{n}, {when}: runs {}; {}", m.name, line(&c.command, &c.args), self.reach(&c.permissions))
        }));
        out.extend(m.lsp_servers.iter().map(|(n, l)| format!("language server {}.{n} for {}: runs {}; {}", m.name, l.extensions.join(", "), line(&l.command, &l.args), self.reach(&l.permissions))));
        out.extend(m.providers.values().map(|p| {
            let all = p.models.iter().map(|x| format!("plugin.{}/{x}", m.name)).collect::<Vec<_>>().join(", ");
            let at = p.at().map_or("of its program".into(), |(_, u)| format!("at {}", self.or_named(u)));
            format!("models {all} {at}: they read all of a conversation. Used only where you choose one")
        }));
        out.extend(m.external_agents.iter().map(|(n, a)| {
            let what = match &a.url {
                Some(u) => format!("is at {}, and gets the tasks you give it", self.or_named(u)),
                None => format!("runs {} in the project of its session, and can change that; {}", a.command.iter().chain(&a.args).map(String::as_str).collect::<Vec<_>>().join(" "), self.reach(&a.permissions)),
            };
            let mode = a.mode.as_ref().map(|x| format!(", in its mode {x}")).unwrap_or_default();
            format!("external agent plugin.{}.{n}, off until you turn it on: {what}{mode}", m.name)
        }));
        out.extend(m.deny.iter().map(|r| format!("deny rule {}", r.id)));
        out
    }

    /// Where something can go out to.
    pub fn sends_to(&self) -> Vec<String> {
        let mut out: Vec<String> = self.m.all_permissions().flat_map(|p| &p.network).map(|h| if h == "*" { "every host".into() } else { self.or_named(h) }).collect();
        out.extend(self.m.mcp_servers.values().filter_map(|s| s.url.as_ref()).map(|u| self.or_named(u)));
        out.sort();
        out.dedup();
        out
    }
}

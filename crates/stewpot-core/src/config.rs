//! Configuration: layered TOML files, project trust and rule conversion.
//!
//! Layers (POL-6): system, user, project, session, imported. Deny lists are
//! unioned and never shrink. Project and imported config can only tighten:
//! they cannot set auto or dangerous mode, enable experimental flags (FLG-4) or,
//! for imported config, add allow rules (XH-10). Nothing loads unless the
//! session names its source (SDK-15).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use stewpot_policy as policy;
use stewpot_protocol::{
    AfterUntrusted, Budgets, ConfigItem, ConfigSource, FlagSetting, FlagSource, GuardrailsSpec, MaskingSpec, MatcherSpec, McpServerSpec, Mode, RuleSpec, SandboxGrant,
};

use crate::confine::{AllowToml, Loaded, Whose};
use crate::limits::LimitsToml;
use crate::guardrails::{Guards, Source as GuardSource};
use crate::masking::{Layer as MaskLayer, Rules};
use crate::admin::Admin;
use crate::tool::{expand_host_scope, expand_path_scope, PlanEnv};

/// Current config schema version (STB-9).
pub const CONFIG_VERSION: u32 = 2;

/// Largest instruction file loaded (CTX-6).
pub const MAX_INSTRUCTIONS: usize = 64 * 1024;

/// A hook definition (HOOK-1 to HOOK-5).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookDef {
    /// Name, for logs.
    #[serde(default)]
    pub name: String,
    /// Event: a name shared with Claude Code and Codex ([`crate::hooks::SHARED_EVENTS`]), which
    /// gives the hook their input and output, or one of Stewpot's own
    /// ([`crate::hooks::OWN_EVENTS`]).
    pub event: String,
    /// Shell command; receives JSON on stdin, may print JSON on stdout. With `args`, the program
    /// to start without a shell.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    /// Instead of a command: an address that gets the JSON as a POST and answers what a command would print. In the
    /// user's config only, since what the session does goes there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The variable with a token for that address, sent as `Authorization: Bearer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_env: Option<String>,
    /// The address may be on this computer or inside the user's network.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_internal: bool,
    /// Arguments. When given, no shell is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// Which tools, or for shared events what else, the hook is for. A glob on Stewpot's own
    /// events; names separated by `|`, or a regular expression, on shared ones.
    #[serde(default)]
    pub matcher: Option<String>,
    /// Timeout in milliseconds (HOOK-4). Default 10 s, and what Claude Code has for shared events.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// What it may use besides what the agent's own commands may. In the user's config only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxGrant>,
    /// How it came to be loaded.
    #[serde(skip)]
    pub extra: crate::hooks::HookExtra,
}

impl HookDef {
    /// What is wrong with it as it was written, if anything.
    fn problem(&self) -> Option<&'static str> {
        match &self.url {
            None if self.command.trim().is_empty() => Some("it has neither a command nor a url"),
            None if self.bearer_env.is_some() || self.allow_internal => Some("bearer_env and allow_internal are for one with a url"),
            Some(_) if !self.command.is_empty() || self.args.is_some() || self.sandbox.is_some() => Some("it has a url, so it has no command, args or sandbox"),
            Some(u) if !u.starts_with("https://") && !u.starts_with("http://") => Some("its url must start with https://"),
            _ => None,
        }
    }

    /// No program of this computer runs for it.
    pub(crate) fn elsewhere(&self) -> bool {
        self.url.is_some() || self.extra.served || self.extra.built_in
    }

    /// Whether it is a WebAssembly program, and not a line for a shell that has one in it.
    pub(crate) fn is_wasm(&self) -> bool {
        crate::wasm::is(&self.command) && (self.args.is_some() || !self.command.contains(char::is_whitespace))
    }
}

/// Sandbox settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxConfig {
    /// Hosts commands may reach (SBX-3). Empty means none.
    #[serde(default)]
    pub network: Vec<String>,
    /// Extra writable roots.
    #[serde(default)]
    pub write: Vec<String>,
    /// What MCP servers and hooks of projects and plugins may use besides what they get anyway.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<AllowToml>,
    /// A program that confines commands in place of the sandbox of the system, with its whole path or from `~/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// A container for each command, in place of the sandbox of the system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<ContainerToml>,
}

/// `[sandbox.container]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerToml {
    /// The image that commands run in. It has to be on this computer already.
    pub image: String,
    /// `docker`, `podman`, or the whole path of one of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// What runs the container in place of the usual runtime, such as `runsc` or `kata`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
}

/// Where state is kept. Read from the user's and the system's config only. Folders may start
/// with `~/`; other relative paths are refused.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageToml {
    /// Folder for sessions, schedules, timers and checkpoints, or `temporary` to keep them in
    /// memory only: they are gone when the process ends.
    #[serde(default)]
    pub sessions: Option<String>,
    /// Folder for scratchpads, or `temporary` for the system's temporary folder.
    #[serde(default)]
    pub scratch: Option<String>,
    /// Folder for memory.
    #[serde(default)]
    pub memory: Option<String>,
    /// Folder for the own copies of projects that sessions and subagents work in.
    #[serde(default)]
    pub copies: Option<String>,
    /// Encrypt new sessions, each with a key of its own that is deleted with the session.
    #[serde(default)]
    pub encrypt: Option<bool>,
    /// Folder for the keys of encrypted sessions. In the data folder when absent.
    #[serde(default)]
    pub keys: Option<String>,
    /// Days to keep the scratchpad of a closed session.
    #[serde(default)]
    pub scratch_retention_days: Option<u32>,
    /// Days without work after which a session is deleted. Without it none is.
    #[serde(default)]
    pub sessions_retention_days: Option<std::num::NonZeroU32>,
    /// The most one scratchpad may hold, such as `"5 GB"`, or `"off"`.
    #[serde(default, deserialize_with = "crate::limits::memory", serialize_with = "crate::limits::off", skip_serializing_if = "Option::is_none")]
    pub scratch_max: Option<u64>,
    /// The most files in one scratchpad, or `"off"`.
    #[serde(default, deserialize_with = "crate::limits::count", serialize_with = "crate::limits::off", skip_serializing_if = "Option::is_none")]
    pub scratch_max_files: Option<u64>,
    /// The most all scratchpads may hold together, such as `"20 GB"`, or `"off"`.
    #[serde(default, deserialize_with = "crate::limits::memory", serialize_with = "crate::limits::off", skip_serializing_if = "Option::is_none")]
    pub scratch_total_max: Option<u64>,
    /// What keeps session logs, records and locks: files, the default, or the database below.
    #[serde(default)]
    pub state: Option<StateIn>,
    /// Where large things such as artifacts and checkpoints go: with the rest, the default, or into
    /// the object storage below.
    #[serde(default)]
    pub large: Option<LargeIn>,
    /// The database. It is used once `state` says so.
    #[serde(default)]
    pub postgres: Option<PostgresToml>,
    /// The object storage. It is used once `large` says so.
    #[serde(default)]
    pub s3: Option<S3Toml>,
}

/// What keeps session logs, records and locks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StateIn {
    /// Files on this computer.
    Files,
    /// A Postgres database.
    Postgres,
}

/// Where large things go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LargeIn {
    /// With everything else.
    State,
    /// An S3-compatible service.
    S3,
}

/// A Postgres database. There is no field for the password, so that it is not written here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostgresToml {
    /// Host name or address, or the folder of a Unix socket.
    pub host: String,
    /// Port; 5432 by default.
    #[serde(default)]
    pub port: Option<u16>,
    /// Database.
    pub database: String,
    /// User.
    pub user: String,
    /// Schema for Stewpot's tables; `stewpot` by default.
    #[serde(default)]
    pub schema: Option<String>,
    /// File with the password, which only you can read. Without it, `STEWPOT_POSTGRES_PASSWORD`.
    #[serde(default)]
    pub password_file: Option<String>,
    /// Certificate authority to trust, in PEM form, instead of the public ones.
    #[serde(default)]
    pub ca_file: Option<String>,
}

/// An S3-compatible service. There are no fields for the keys, so that they are not written here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct S3Toml {
    /// Address of the service, such as `https://s3.eu-central-1.amazonaws.com`.
    pub url: String,
    /// Bucket. It must exist.
    pub bucket: String,
    /// Region; `us-east-1` by default.
    #[serde(default)]
    pub region: Option<String>,
    /// Folder in the bucket; `stewpot` by default.
    #[serde(default)]
    pub prefix: Option<String>,
    /// File with the key ID on its first line and the secret key on its second, which only you can
    /// read. Without it, `STEWPOT_S3_ACCESS_KEY_ID` and `STEWPOT_S3_SECRET_ACCESS_KEY`.
    #[serde(default)]
    pub keys_file: Option<String>,
    /// Certificate authority to trust, in PEM form, besides the public ones.
    #[serde(default)]
    pub ca_file: Option<String>,
}

/// A folder of this user's in the system's temporary folder, which other users may share.
fn temporary_dir() -> PathBuf {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions and cannot fail.
    let user = unsafe { libc::geteuid() }.to_string();
    #[cfg(not(unix))]
    let user = "user";
    std::env::temp_dir().join(format!("stewpot-scratch-{user}"))
}

/// The value that asks for storage that does not outlive its use.
pub const TEMPORARY: &str = "temporary";

impl StorageToml {
    /// The `[storage]` settings of the user's config over the system's.
    pub fn load(data_dir: &Path, admin: &Admin) -> Result<StorageToml, String> {
        let system = admin.cfg.storage.clone();
        let user = user_file(data_dir, admin)?.storage;
        Ok(StorageToml {
            sessions: user.sessions.or(system.sessions),
            scratch: user.scratch.or(system.scratch),
            memory: user.memory.or(system.memory),
            copies: user.copies.or(system.copies),
            encrypt: user.encrypt.or(system.encrypt),
            keys: user.keys.or(system.keys),
            scratch_retention_days: user.scratch_retention_days.or(system.scratch_retention_days),
            sessions_retention_days: user.sessions_retention_days.or(system.sessions_retention_days),
            scratch_max: user.scratch_max.or(system.scratch_max),
            scratch_max_files: user.scratch_max_files.or(system.scratch_max_files),
            scratch_total_max: user.scratch_total_max.or(system.scratch_total_max),
            state: user.state.or(system.state),
            large: user.large.or(system.large),
            postgres: user.postgres.or(system.postgres),
            s3: user.s3.or(system.s3),
        })
    }

    /// Apply to an engine's configuration.
    pub fn apply(&self, cfg: &mut crate::EngineConfig) -> Result<(), String> {
        let home = cfg.home.clone();
        let folder = |key: &str, v: &str| {
            let p = match v.strip_prefix("~/") {
                Some(rest) => home.join(rest),
                None => PathBuf::from(v),
            };
            if p.is_absolute() { Ok(p) } else { Err(format!("storage.{key}: {v:?} is not an absolute path (or ~/...)")) }
        };
        let temporary = self.sessions.as_deref() == Some(TEMPORARY);
        let (database, objects) = (self.state == Some(StateIn::Postgres), self.large == Some(LargeIn::S3));
        if temporary && (database || objects) {
            return Err("storage.sessions = \"temporary\" keeps everything in memory; it does not go with a database or object storage".into());
        }
        let backends = || cfg.backends.clone().ok_or("this program cannot use a database or object storage");
        let path = |key: &str, v: &Option<String>| v.as_deref().map(|v| Ok::<_, String>(folder(key, v)?.display().to_string())).transpose();
        if database {
            let mut at = self.postgres.clone().ok_or("storage.state is \"postgres\", but there is no [storage.postgres] that says where")?;
            (at.password_file, at.ca_file) = (path("postgres.password_file", &at.password_file)?, path("postgres.ca_file", &at.ca_file)?);
            cfg.store = Some(backends()?.postgres(&at)?);
        } else {
            match self.sessions.as_deref() {
                None => {}
                Some(TEMPORARY) => cfg.store = Some(std::sync::Arc::new(crate::store::MemStore::new())),
                Some(v) => cfg.store = Some(std::sync::Arc::new(crate::store::FileStore::new(folder("sessions", v)?))),
            }
        }
        if objects {
            let mut at = self.s3.clone().ok_or("storage.large is \"s3\", but there is no [storage.s3] that says where")?;
            (at.keys_file, at.ca_file) = (path("s3.keys_file", &at.keys_file)?, path("s3.ca_file", &at.ca_file)?);
            cfg.store = Some(std::sync::Arc::new(crate::store::SplitStore::new(cfg.plain_store(), backends()?.s3(&at)?)));
        }
        match self.scratch.as_deref() {
            None => {}
            Some(TEMPORARY) => cfg.scratch_dir = temporary_dir(),
            Some(v) => cfg.scratch_dir = folder("scratch", v)?,
        }
        if let Some(v) = &self.memory {
            cfg.memory_dir = Some(folder("memory", v)?);
        }
        if let Some(v) = &self.copies {
            cfg.copies_dir = folder("copies", v)?;
        }
        // In memory nothing is left to be read.
        cfg.encrypt_sessions = self.encrypt.unwrap_or_default() && !temporary;
        cfg.keys_dir = self.keys.as_ref().map(|v| folder("keys", v)).transpose()?;
        if let Some(d) = self.scratch_retention_days {
            cfg.scratch_retention = std::time::Duration::from_secs(u64::from(d) * 24 * 3600);
        }
        cfg.sessions_retention = self.sessions_retention_days.map(|d| std::time::Duration::from_secs(u64::from(d.get()) * 24 * 3600));
        let l = &mut cfg.scratch_limits;
        for (to, set) in [(&mut l.bytes, self.scratch_max), (&mut l.files, self.scratch_max_files), (&mut l.total, self.scratch_total_max)] {
            if let Some(n) = set {
                *to = (n != crate::limits::OFF).then_some(n);
            }
        }
        Ok(())
    }
}

/// Where a move leads, as `[storage]` says it.
#[derive(Clone, Debug)]
pub struct Destination {
    /// What keeps logs, records and locks.
    pub state: StateIn,
    /// Where large things go.
    pub large: LargeIn,
    /// Another folder for files.
    pub folder: Option<String>,
    /// Another schema in the database.
    pub schema: Option<String>,
}

impl Destination {
    /// The settings `now` with this destination in them.
    pub fn over(&self, now: &StorageToml) -> Result<StorageToml, String> {
        let mut to = now.clone();
        (to.state, to.large) = (Some(self.state), Some(self.large));
        if let Some(f) = &self.folder {
            if self.state != StateIn::Files {
                return Err("--folder is for files".into());
            }
            to.sessions = Some(f.clone());
        }
        if let Some(s) = &self.schema {
            match (&mut to.postgres, self.state) {
                (Some(p), StateIn::Postgres) => p.schema = Some(s.clone()),
                _ => return Err("--schema is for Postgres, which [storage.postgres] must describe".into()),
            }
        }
        Ok(to)
    }

    /// Write it into the user's config, and leave everything else in there as it is, comments too.
    /// `now` are the settings in use, of which the system's config may hold a part.
    pub fn save(&self, data_dir: &Path, now: &StorageToml) -> std::io::Result<()> {
        use toml_edit::{value, Item};
        let bad = |e: String| std::io::Error::new(std::io::ErrorKind::InvalidData, e);
        crate::user_config::edit(data_dir, |doc| {
        let storage = crate::user_config::table(doc, "storage")?;
        storage.insert("state", value(if self.state == StateIn::Postgres { "postgres" } else { "files" }));
        storage.insert("large", value(if self.large == LargeIn::S3 { "s3" } else { "state" }));
        if let Some(f) = &self.folder {
            storage.insert("sessions", value(f.as_str()));
        }
        if let Some(s) = &self.schema {
            if storage.get("postgres").is_none() {
                // It comes from the system's config. One of the two counts, as a whole.
                let all = toml::to_string(now.postgres.as_ref().ok_or_else(|| bad("there is no [storage.postgres]".into()))?).map_err(|e| bad(e.to_string()))?;
                let t: toml_edit::DocumentMut = all.parse().map_err(|e: toml_edit::TomlError| bad(e.to_string()))?;
                storage.insert("postgres", Item::Table(t.as_table().clone()));
            }
            storage.get_mut("postgres").and_then(Item::as_table_like_mut).ok_or_else(|| bad("storage.postgres in config.toml is not a table".into()))?.insert("schema", value(s.as_str()));
        }
            Ok(())
        })
    }
}

fn bad(e: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, e)
}

/// Add a ready-made set of guardrails to the user's `config.toml`, or take it out (GRD-1). Returns
/// whether that changed something.
pub fn use_guardrails(data_dir: &Path, set: &str, on: bool) -> std::io::Result<(PathBuf, bool)> {
    use toml_edit::Array;
    if on {
        Guards::default().add(&GuardrailsSpec { sets: vec![set.into()], ..Default::default() }, GuardSource::User).map_err(bad)?;
    }
    let mut changed = false;
    crate::user_config::edit(data_dir, |doc| {
        let part = crate::user_config::table(doc, "guardrails")?;
        let sets = part.entry("use").or_insert(toml_edit::value(Array::new())).as_array_mut().ok_or_else(|| bad("guardrails.use in config.toml is not a list".into()))?;
        let had = sets.iter().position(|v| v.as_str() == Some(set));
        changed = had.is_some() != on;
        match had {
            Some(i) if !on => _ = sets.remove(i),
            None if on => sets.push(set),
            _ => {}
        }
        Ok(())
    })?;
    Ok((crate::user_config::path(data_dir), changed))
}

/// Write a rule of masking into the user's `config.toml`; without an action, take it out (MSK-3).
pub fn set_masking(data_dir: &Path, kind: &str, action: Option<stewpot_protocol::MaskAction>) -> std::io::Result<PathBuf> {
    use toml_edit::{value, Item, Table};
    let word = action.map(|a| serde_json::to_value(a).map(|v| v.as_str().unwrap_or_default().to_string())).transpose()?;
    let rule = MaskingSpec { kinds: [(kind.to_string(), stewpot_protocol::MaskRule::Action(action.unwrap_or_default()))].into(), ..Default::default() };
    Rules::none().add(&rule, MaskLayer::Administrator).map_err(bad)?;
    crate::user_config::edit(data_dir, |doc| {
        let mut part = Table::new();
        part.set_implicit(true);
        let masking = doc.entry("masking").or_insert(Item::Table(part)).as_table_like_mut().ok_or_else(|| bad("masking in config.toml is not a table".into()))?;
        let kinds = masking.entry("kinds").or_insert(Item::Table(Table::new())).as_table_like_mut().ok_or_else(|| bad("masking.kinds in config.toml is not a table".into()))?;
        match word {
            Some(w) => _ = kinds.insert(kind, value(w)),
            None => _ = kinds.remove(kind),
        }
        Ok(())
    })?;
    Ok(crate::user_config::path(data_dir))
}

/// Where telemetry goes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryToml {
    /// Address of the collector, without `/v1/traces`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// A plugin whose program gets it instead, as `PLUGIN.NAME`. In the user's file only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// The address may be on this computer or a private network.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_internal: bool,
    /// Also send prompts, answers, and what tools read and write.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_content: bool,
    /// Names of headers the collector needs. Their values are not written here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<String>,
    /// Said about everything that is sent, such as `team` or `deployment.environment.name`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    /// What is sent. Without it, traces and metrics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signals: Option<Vec<Signal>>,
    /// How it is written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<Encoding>,
    /// A file with the headers and their values. In the administrator's file only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers_file: Option<PathBuf>,
    /// Nobody may send telemetry. In the administrator's file only, like the next two.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forbid: bool,
    /// The only hosts users may send it to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only: Option<Vec<String>>,
    /// Content is never sent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forbid_content: bool,
}

/// A kind of telemetry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Signal {
    /// Turns, model calls, tools.
    Traces,
    /// Counts and times.
    Metrics,
    /// The audit trail.
    Logs,
}

impl Signal {
    /// As it is written in the file.
    pub fn name(self) -> &'static str {
        match self {
            Signal::Traces => "traces",
            Signal::Metrics => "metrics",
            Signal::Logs => "logs",
        }
    }
}

/// The two forms OTLP has over HTTP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Encoding {
    /// Text.
    #[default]
    Json,
    /// What every collector has to take.
    Protobuf,
}

impl TelemetryToml {
    fn check(&self) -> Result<(), String> {
        for (k, v) in &self.labels {
            if k.trim().is_empty() || k.len() > 128 || v.len() > 1024 || ["service.name", "service.version", "service.instance.id"].contains(&k.as_str()) {
                return Err(format!("[telemetry] labels cannot have {k:?}"));
            }
        }
        if self.plugin.is_some() && (self.endpoint.is_some() || self.allow_internal || !self.headers.is_empty() || self.encoding.is_some()) {
            return Err("[telemetry] plugin has no endpoint, allow_internal, headers or encoding beside it; name a plugin or an address".into());
        }
        if self.signals.as_ref().is_some_and(Vec::is_empty) {
            return Err("[telemetry] signals names nothing; leave it out for traces and metrics".into());
        }
        crate::policy::network::on_list("", self.only.as_deref().unwrap_or_default()).map(|_| ()).map_err(|e| format!("[telemetry] only: {e}"))
    }
}

/// What the user wants to be told about. Where it goes is set with `stewpot notifications`: such an
/// address is often a key itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationsToml {
    /// Show notifications in the web app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<bool>,
    /// What they are about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<stewpot_protocol::NotificationType>>,
    /// Channels of plugins that get them, as `PLUGIN.NAME`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<Vec<String>>,
}

/// One config file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    /// Schema version.
    #[serde(default)]
    pub version: Option<u32>,
    /// Default model, `provider/model`.
    #[serde(default)]
    pub model: Option<String>,
    /// Reviewer model for auto mode (MDL-2).
    #[serde(default)]
    pub reviewer_model: Option<String>,
    /// Send every call in auto mode to the reviewer. Any layer may turn this on.
    #[serde(default)]
    pub review_all: bool,
    /// What happens to risky calls after untrusted content was read (SEC-5). Nobody goes below what the
    /// system file says, and a project can only make it stricter.
    #[serde(default)]
    pub after_untrusted: Option<AfterUntrusted>,
    /// What is hidden of sensitive information (MSK-3 to MSK-5). Nobody goes below what the system
    /// file says, and a project can only make it stricter.
    #[serde(default)]
    pub masking: MaskingSpec,
    /// Checks of what goes in and out (GRD-1).
    #[serde(default)]
    pub guardrails: GuardrailsSpec,
    /// The project's own checks, which run before an agent is done (CHK-1).
    #[serde(default)]
    pub checks: crate::checks::ChecksToml,
    /// Commands that prepare a new copy of the project (CPS-1).
    #[serde(default)]
    pub setup: crate::setup::SetupToml,
    /// Language servers (LSP-3).
    #[serde(default)]
    pub lsp_servers: crate::lsp::LspToml,
    /// Guidance for the reviewer. Ignored in project config.
    #[serde(default)]
    pub reviewer_guidance: Option<String>,
    /// Compaction model.
    #[serde(default)]
    pub compaction_model: Option<String>,
    /// Estimated tokens at which a conversation is summarized (CTX-2). Ignored in project config.
    #[serde(default)]
    pub compact_at: Option<std::num::NonZeroU32>,
    /// Fallback models, in order (MDL-3).
    #[serde(default)]
    pub fallback_models: Vec<String>,
    /// Default mode.
    #[serde(default)]
    pub mode: Option<Mode>,
    /// New sessions work in an own copy of the project, unless they say otherwise (CLD-55).
    #[serde(default)]
    pub own_copy: bool,
    /// Nobody pushes, opens pull requests or reads their checks from here (REV-13). Any layer may turn
    /// this on, and none turns it off again.
    #[serde(default)]
    pub no_push: bool,
    /// Budgets.
    #[serde(default)]
    pub budgets: Option<Budgets>,
    /// Flags.
    #[serde(default)]
    pub flags: BTreeMap<String, bool>,
    /// Flags pinned to this file's value (system config only, FLG-3).
    #[serde(default)]
    pub locked_flags: Vec<String>,
    /// Deny rules.
    #[serde(default)]
    pub deny: Vec<RuleSpec>,
    /// Allow rules.
    #[serde(default)]
    pub allow: Vec<RuleSpec>,
    /// Hooks.
    #[serde(default)]
    pub hooks: Vec<HookDef>,
    /// MCP servers by name.
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpServerToml>,
    /// Sandbox settings.
    #[serde(default)]
    pub sandbox: SandboxConfig,
    /// What one command may use. Project config can only lower it.
    #[serde(default)]
    pub limits: LimitsToml,
    /// Where state is kept.
    #[serde(default)]
    pub storage: StorageToml,
    /// Subagent definitions (SUB-3).
    #[serde(default)]
    pub agents: BTreeMap<String, AgentDef>,
    /// Declarative command tools by name.
    #[serde(default)]
    pub tools: BTreeMap<String, crate::declarative::CommandToolToml>,
    /// Skill settings.
    #[serde(default)]
    pub skills: crate::skills::SkillsToml,
    /// Plugin settings.
    #[serde(default)]
    pub plugins: crate::plugins::PluginsToml,
    /// Other agents that may work here (ADP-13). In the user's and the administrator's config only.
    #[serde(default)]
    pub external_agents: BTreeMap<String, crate::external_agents::ExternalAgentToml>,
    /// Where telemetry goes. Not in a project's file.
    #[serde(default)]
    pub telemetry: TelemetryToml,
    /// What to be told about. Not in a project's file.
    #[serde(default)]
    pub notifications: NotificationsToml,
    /// Who turns speech into text. Not in a project's file.
    #[serde(default)]
    pub dictation: crate::dictation::DictationToml,
    /// Who keeps memory. Not in a project's file.
    #[serde(default)]
    pub memory: crate::plugin_memory::MemoryToml,
    /// Which hosts may be reached, by anything. Not in a project's file.
    #[serde(default)]
    pub network: crate::reach::NetworkToml,
    /// Which providers, models and MCP servers may be used. Counts in the administrator's file only.
    #[serde(default)]
    pub approved: crate::reach::ApprovedToml,
    /// Pictures and PDFs that go with a message.
    #[serde(default)]
    pub attachments: crate::attachments::AttachmentsToml,
    /// What users may not change. Counts in the administrator's file only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin: Option<crate::admin::AdminToml>,
}

/// An MCP server as written in TOML (name comes from the table key).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerToml {
    /// Command for stdio.
    #[serde(default)]
    pub command: Option<String>,
    /// Arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// Environment.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// URL for HTTP.
    #[serde(default)]
    pub url: Option<String>,
    /// Tool filter.
    #[serde(default)]
    pub enabled_tools: Vec<String>,
    /// `trusted` or `untrusted`.
    #[serde(default)]
    pub trust: Option<String>,
    /// `shared` or `per_session`.
    #[serde(default)]
    pub instance: Option<String>,
    /// Offer its skills to the agent. In the user's config only.
    #[serde(default)]
    pub skills: bool,
    /// What a program may use besides its own folder. In the user's config only.
    #[serde(default)]
    pub sandbox: Option<SandboxGrant>,
}

/// A declarative subagent (SUB-3).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentDef {
    /// What it is for; shown to the model.
    pub description: String,
    /// System prompt.
    #[serde(default)]
    pub prompt: String,
    /// Tools it may use; empty means the parent's read-only tools.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Model.
    #[serde(default)]
    pub model: Option<String>,
    /// Mode; never looser than the parent's.
    #[serde(default)]
    pub mode: Option<Mode>,
    /// It works in an own copy of the project, unless the call says otherwise (SUB-5).
    #[serde(default)]
    pub own_copy: bool,
    /// The most it may use, of what its parent has left (CTX-5).
    #[serde(default)]
    pub budgets: Budgets,
}

/// Parse one config file with precise errors (STB-9).
pub fn parse_config(text: &str, origin: &str) -> Result<ConfigFile, String> {
    crate::renamed::settings(text).map_err(|e| format!("{origin}: {e}"))?;
    // Not the line itself, which the error would show: it can hold a password.
    let cfg: ConfigFile = toml::from_str(text).map_err(|e| {
        let line = e.span().map(|s| format!(" line {}:", text[..s.start.min(text.len())].matches('\n').count() + 1)).unwrap_or_default();
        format!("{origin}:{line} {}", e.message().trim())
    })?;
    cfg.network.rules(crate::reach::By::User).and_then(|_| cfg.approved.check()).and_then(|_| cfg.telemetry.check()).and_then(|_| cfg.checks.check()).and_then(|_| crate::setup::check(&cfg.setup)).and_then(|_| cfg.lsp_servers.check()).and_then(|_| cfg.dictation.check()).and_then(|_| cfg.memory.check()).and_then(|_| cfg.plugins.check()).and_then(|_| crate::renamed::tools(&cfg)).map_err(|e| format!("{origin}: {e}"))?;
    if let Some((h, why)) = cfg.hooks.iter().find_map(|h| Some((h, h.problem()?))) {
        return Err(format!("{origin}: a hook for {} {}: {why}", h.event, if h.name.is_empty() { "without a name" } else { &h.name }));
    }
    check_rules(cfg.deny.iter().chain(&cfg.allow)).map_err(|e| format!("{origin}: {e}"))?;
    if let Some(v) = cfg.version {
        if v > CONFIG_VERSION {
            return Err(format!("{origin}: config version {v} is newer than this build supports ({CONFIG_VERSION})"));
        }
    }
    Ok(cfg)
}

/// The user's own file, without what the administrator does not leave to them.
pub fn user_file(data_dir: &Path, admin: &Admin) -> Result<ConfigFile, String> {
    let p = crate::user_config::path(data_dir);
    match std::fs::read_to_string(&p) {
        Ok(text) => Ok(admin.hold_file(&text, &p.display().to_string())?.0),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ConfigFile::default()),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// Everything loaded for one session.
#[derive(Clone, Debug, Default)]
pub struct LoadedConfig {
    /// What the administrator decided.
    pub admin: Admin,
    /// Why the user's own file could not be used. Its deny rules would be missing, so no session
    /// starts.
    pub broken: Option<String>,
    /// Model.
    pub model: Option<String>,
    /// Reviewer model.
    pub reviewer_model: Option<String>,
    /// Whether auto mode reviews every call.
    pub review_all: bool,
    /// What happens to risky calls after untrusted content was read.
    pub after_untrusted: AfterUntrusted,
    /// The administrator's word on that. Nothing goes below it.
    pub after_untrusted_floor: AfterUntrusted,
    /// What is hidden of sensitive information.
    pub masking: Rules,
    /// Checks of what goes in and out.
    pub guardrails: Guards,
    /// What may be attached to a message.
    pub attachments: crate::attachments::Rules,
    /// The project's own checks.
    pub checks: crate::checks::Checks,
    /// Commands that prepare a new copy of the project.
    pub setup: crate::setup::Setups,
    /// Language servers.
    pub lsp_servers: crate::lsp::Servers,
    /// The administrator's part of that. Nothing goes below it.
    pub masking_floor: Rules,
    /// What is wrong with rules for safety. A session does not start with them left out.
    pub unsafe_config: Option<String>,
    /// Guidance for the reviewer, one entry per layer.
    pub reviewer_guidance: Vec<String>,
    /// Compaction model.
    pub compaction_model: Option<String>,
    /// When a conversation is summarized.
    pub compact_at: Option<std::num::NonZeroU32>,
    /// Fallbacks.
    pub fallback_models: Vec<String>,
    /// Mode.
    pub mode: Option<Mode>,
    /// New sessions work in an own copy.
    pub own_copy: bool,
    /// Nothing is pushed from here.
    pub no_push: bool,
    /// Budgets.
    pub budgets: Option<Budgets>,
    /// Flag settings with their sources.
    pub flags: Vec<FlagSetting>,
    /// Locked flags.
    pub locked_flags: Vec<String>,
    /// Those that plugins bring.
    pub plugin_flags: Vec<crate::plugins::PluginFlag>,
    /// Deny rules.
    pub deny: Vec<policy::Rule>,
    /// Allow rules.
    pub allow: Vec<policy::Rule>,
    /// Hooks, in deterministic order: by layer, then declaration (HOOK-5).
    pub hooks: Vec<HookDef>,
    /// MCP servers.
    pub mcp_servers: Vec<Loaded>,
    /// What the user and the administrator let servers and hooks from elsewhere use.
    pub sandbox_allow: Vec<AllowToml>,
    /// Hosts the sandbox may reach.
    pub network: Vec<String>,
    /// Extra writable roots.
    pub write_roots: Vec<String>,
    /// What the user lets one command use.
    pub limits: LimitsToml,
    /// The most the administrator and the project let it use.
    pub limit_caps: LimitsToml,
    /// Instruction texts with their origin label.
    pub instructions: Vec<(String, String)>,
    /// Rules files that count for some files only (XH-7).
    pub path_rules: Vec<crate::path_rules::PathRule>,
    /// Origin of each of those, with its file, and with the file that a link there leads to.
    pub instruction_places: Vec<(String, [PathBuf; 2])>,
    /// The files those came from, and those with a project's configuration.
    pub instruction_files: Vec<PathBuf>,
    /// Subagents.
    pub agents: BTreeMap<String, AgentDef>,
    /// Other agents that may be started.
    pub external_agents: crate::external_agents::Setup,
    /// Loaded items, for config/explain.
    pub items: Vec<ConfigItem>,
    /// Skipped items and why.
    pub skipped: Vec<ConfigItem>,
    /// Skill folders with their origin, in precedence order (XH-3).
    pub skill_dirs: Vec<(String, PathBuf)>,
    /// Those of them that belong to a project, with the top of that.
    pub project_skills: Vec<(PathBuf, PathBuf)>,
    /// Folders with commands, with their origin (PLG-13).
    pub command_dirs: Vec<(String, PathBuf)>,
    /// Commands of plugins: the plugin, the name and the file.
    pub command_files: Vec<(String, String, PathBuf)>,
    /// Tools that the program of a plugin serves.
    pub served_tools: Vec<crate::programs::Served>,
    /// Commands whose text the program of a plugin writes: the plugin, the name, a description and a hint.
    pub served_commands: Vec<(String, String, String, String)>,
    /// Programs of plugins that serve parts, by plugin (PLG-15).
    pub programs: BTreeMap<String, std::sync::Arc<crate::programs::OfPlugin>>,
    /// Commands found for the session.
    pub commands: Vec<crate::commands::Command>,
    /// Skill names disabled by any layer.
    pub disabled_skills: Vec<String>,
    /// Plugin names disabled by any layer (PLG-4).
    pub disabled_plugins: Vec<String>,
    /// Plugins that the project wants, as far as the user does not have them so.
    pub wanted_plugins: Vec<crate::plugin_sources::WantedToml>,
    /// Declarative command tools.
    pub command_tools: Vec<crate::declarative::CommandToolDef>,
    /// Skills discovered for the session.
    pub skills: Vec<crate::skills::Skill>,
    /// Skills of MCP servers.
    pub served_skills: Vec<crate::server_skills::Served>,
    /// Memory entries placed in the system prompt.
    pub memory: Vec<crate::interfaces::MemoryEntry>,
}

impl LoadedConfig {
    /// The MCP servers that count: all when they are `on`, and else those of plugins that every session must have.
    pub(crate) fn servers(&self, on: bool) -> Vec<Loaded> {
        self.mcp_servers.iter().filter(|s| on || self.admin.parts.contains(&format!("mcp_servers.{}", s.spec.name))).cloned().collect()
    }

    /// How many subagents a session may start, and how deep they may nest.
    pub fn subagent_limits(&self) -> (u64, usize) {
        self.limits.for_subagents(&self.limit_caps)
    }

    /// What one command may use in this session.
    pub fn command_limits(&self) -> crate::sandbox::ResourceLimits {
        self.limits.for_commands(&self.limit_caps)
    }

    /// Add a hook, and say so when its event never happens here.
    pub(crate) fn add_hook(&mut self, h: HookDef, origin: &str) {
        let name = match &h.url {
            _ if !h.name.is_empty() => &h.name,
            // An address can hold a key.
            Some(_) => "a hook with a url",
            None => &h.command,
        };
        if h.url.is_some() && h.extra.from != Whose::User {
            // Its programs have no network either.
            self.skipped.push(item("hook", name, origin, Some("only you can have a hook with a url, in your own config.toml".into())));
        } else if crate::hooks::SHARED_EVENTS.iter().chain(crate::hooks::OWN_EVENTS).any(|e| *e == h.event) {
            self.items.push(item("hook", name, origin, Some(h.event.clone())));
            self.hooks.push(h);
        } else {
            self.skipped.push(item("hook", name, origin, Some(format!("Stewpot has no event {}", h.event))));
        }
    }
}

pub(crate) fn item(kind: &str, name: &str, origin: &str, note: Option<String>) -> ConfigItem {
    ConfigItem { kind: kind.into(), name: name.into(), origin: origin.into(), note }
}

/// Refuse rules that could never match. For those that somebody gives now: what was stored before still loads.
pub(crate) fn check_rules<'a>(mut rules: impl Iterator<Item = &'a RuleSpec>) -> Result<(), String> {
    rules.find_map(|r| Some(format!("the rule {}: {}", r.id, r.matcher.problem()?))).map_or(Ok(()), Err)
}

/// Convert an allow rule as written into a policy rule.
pub fn rule_from_spec(spec: &RuleSpec, layer: policy::Layer, env: &PlanEnv) -> policy::Rule {
    rule(spec, layer, &|p| expand_path_scope(p, env))
}

impl ConfigFile {
    /// Of a project's settings that nobody looked at, those that can only make things stricter, and run nothing.
    fn only_stricter(self) -> ConfigFile {
        ConfigFile {
            deny: self.deny,
            mode: self.mode,
            review_all: self.review_all,
            after_untrusted: self.after_untrusted,
            masking: self.masking,
            attachments: self.attachments,
            budgets: self.budgets,
            limits: self.limits,
            own_copy: self.own_copy,
            no_push: self.no_push,
            ..Default::default()
        }
    }
}

/// The same for a deny rule.
pub(crate) fn deny_from_spec(spec: &RuleSpec, layer: policy::Layer, env: &PlanEnv) -> policy::Rule {
    rule(spec, layer, &|p| crate::tool::expand_denied_scope(p, env))
}

fn rule(spec: &RuleSpec, layer: policy::Layer, path: &dyn Fn(&str) -> policy::PathPattern) -> policy::Rule {
    use policy::Matcher;
    let m = match &spec.matcher {
        // Files with an old name were refused before. This is for rules that were stored.
        MatcherSpec::Tool { tool } => Matcher::Tool(crate::renamed::tool(tool)),
        MatcherSpec::Command { program, args } => Matcher::Command { program: program.clone(), args: args.clone() },
        MatcherSpec::Path { path: p } => Matcher::Path(path(p)),
        MatcherSpec::Read { path: p } => Matcher::Read(path(p)),
        MatcherSpec::Write { path: p } => Matcher::Write(path(p)),
        MatcherSpec::Host { host } => Matcher::Host(expand_host_scope(host)),
        MatcherSpec::Mcp { server, tool } => Matcher::Mcp { server: server.clone(), tool: tool.clone() },
    };
    let rule = policy::Rule::new(spec.id.clone(), layer, m);
    if spec.after_untrusted { rule.also_after_untrusted() } else { rule }
}

/// Trusted project roots, stored in `<data_dir>/trusted.json` (SEC-6).
///
/// The settings of a project count as they were when the user trusted it. What an agent or a pull changes there could
/// otherwise allow everything in the next session, so of a changed file only what makes things stricter counts.
pub struct Trust {
    path: PathBuf,
}

/// Next to the list: folders, each with the hash of its settings when it was trusted.
const SETTINGS_SEEN: &str = "trusted-settings.json";
/// The settings of a project, in its folder.
const PROJECT_FILE: &str = ".stewpot/config.toml";

fn read_list(path: &Path) -> std::io::Result<Vec<String>> {
    use std::io::{Error, ErrorKind::{InvalidData, NotFound}};
    match std::fs::read(path) {
        // An empty name is no folder, and would stand for all of them. `stewpot trust .` once wrote it.
        Ok(b) => serde_json::from_slice(&b).map(|l: Vec<String>| l.into_iter().filter(|t| !t.is_empty()).collect()).map_err(|e| Error::new(InvalidData, format!("{} is damaged: {e}", path.display()))),
        Err(e) if e.kind() == NotFound => Ok(vec![]),
        Err(e) => Err(e),
    }
}

impl Trust {
    /// Trust store in a data directory.
    pub fn new(data_dir: &Path) -> Self {
        Trust { path: data_dir.join("trusted.json") }
    }

    /// Trusted folders.
    pub fn list(&self) -> std::io::Result<Vec<String>> {
        read_list(&self.path)
    }

    /// Nothing is trusted when the list cannot be read.
    fn load(&self) -> Vec<String> {
        self.list().unwrap_or_default()
    }

    /// True when `dir` is at or under a trusted root.
    pub fn is_trusted(&self, dir: &Path) -> bool {
        let d = crate::paths::to_policy_path(&crate::paths::normalize(dir));
        self.load().iter().any(|t| policy::is_under(t, &d))
    }

    /// Change the list, alone. Two commands at once could bring back trust that one of them took away.
    fn change<T>(&self, change: impl FnOnce(&mut Vec<String>) -> T) -> std::io::Result<T> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let _alone = crate::store::wait_lock(&crate::store::FileStore::new(dir.join("auth")), "trusted")?;
        // Who keeps it elsewhere has a link here.
        let path = std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
        let mut all = read_list(&path)?;
        let before = all.clone();
        let out = change(&mut all);
        if all != before {
            // Whoever reads meanwhile finds the old list or the new one.
            let part = path.with_file_name(format!(".trusted.json.{}", uuid::Uuid::now_v7().simple()));
            std::fs::write(&part, serde_json::to_string_pretty(&all)?).and_then(|_| std::fs::rename(&part, &path)).inspect_err(|_| _ = std::fs::remove_file(&part))?;
        }
        Ok(out)
    }

    /// Trust a directory, and its settings as they are now.
    pub fn trust(&self, dir: &Path) -> std::io::Result<()> {
        self.trust_as(dir, self.settings(dir).as_deref())
    }

    /// The settings of a folder.
    fn settings(&self, dir: &Path) -> Option<String> {
        crate::instructions::text_of(dir, PROJECT_FILE).ok().flatten().map(|(t, _)| t)
    }

    /// The settings of a folder that are not those the user trusted before. Whoever trusts them again should see them, as
    /// an agent may have written them.
    pub fn changed(&self, dir: &Path) -> Option<String> {
        let d = crate::paths::to_policy_path(&crate::paths::normalize(dir));
        self.load().contains(&d).then(|| self.settings(dir)).flatten().filter(|t| !self.knows(dir, t))
    }

    /// Trust a directory with these settings, which the user has seen. If others are there by now, those do not count.
    pub fn trust_as(&self, dir: &Path, settings: Option<&str>) -> std::io::Result<()> {
        let d = crate::paths::to_policy_path(&crate::paths::normalize(dir));
        let now = settings.map(|t| crate::ids::sha256_hex(t.as_bytes()));
        self.change(|all| {
            if !all.contains(&d) {
                all.push(d.clone());
            }
        })?;
        self.change_seen(|seen| match now {
            Some(hash) => _ = seen.insert(d, hash),
            None => _ = seen.remove(&d),
        })
    }

    /// Whether the user trusted this folder with these settings. A folder below a trusted one has to be trusted
    /// itself for that.
    fn knows(&self, dir: &Path, text: &str) -> bool {
        let d = crate::paths::to_policy_path(&crate::paths::normalize(dir));
        self.seen().is_ok_and(|s| s.get(&d).is_some_and(|h| *h == crate::ids::sha256_hex(text.as_bytes())))
    }

    fn seen(&self) -> std::io::Result<BTreeMap<String, String>> {
        match std::fs::read(self.path.with_file_name(SETTINGS_SEEN)) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{SETTINGS_SEEN} is damaged: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e),
        }
    }

    fn change_seen(&self, change: impl FnOnce(&mut BTreeMap<String, String>)) -> std::io::Result<()> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        let _alone = crate::store::wait_lock(&crate::store::FileStore::new(dir.join("auth")), "trusted")?;
        // Of a damaged one nothing counts, so nothing is lost.
        let mut all = self.seen().unwrap_or_default();
        change(&mut all);
        let part = dir.join(format!(".{SETTINGS_SEEN}.{}", uuid::Uuid::now_v7().simple()));
        std::fs::write(&part, serde_json::to_string_pretty(&all)?).and_then(|_| std::fs::rename(&part, dir.join(SETTINGS_SEEN))).inspect_err(|_| _ = std::fs::remove_file(&part))
    }

    /// Take the trust in a directory back, also in one that is gone. Says what was on the list for it, which
    /// is nothing if only a folder above it is trusted.
    pub fn distrust(&self, dir: &Path) -> std::io::Result<Vec<String>> {
        use crate::paths::{normalize, to_policy_path};
        let full = std::path::absolute(dir)?;
        let mut names = vec![dir.display().to_string(), to_policy_path(&normalize(dir)), to_policy_path(&full)];
        // A folder that became a link since is on the list with its own name, not with where it leads.
        if let (Some(above), Some(name)) = (full.parent(), full.file_name()) {
            names.push(to_policy_path(&normalize(above).join(name)));
        }
        let gone = self.change(|all| {
            let (gone, rest) = std::mem::take(all).into_iter().partition(|t| names.contains(t));
            *all = rest;
            gone
        })?;
        self.change_seen(|seen| seen.retain(|d, _| !names.contains(d)))?;
        Ok(gone)
    }
}

/// Loads configuration for a session from the sources it names.
pub struct Loader<'a> {
    /// Data directory (user config lives here).
    pub data_dir: &'a Path,
    /// What the administrator decided.
    pub admin: &'a Admin,
    /// Plan environment, for path expansion.
    pub env: &'a PlanEnv,
}

/// Whether the files of other harnesses count (XH-1).
const SWITCH: &str = "import.cross_harness";

impl Loader<'_> {
    /// Load every named source. Errors in one file are reported, not fatal.
    pub fn load(&self, sources: &[ConfigSource]) -> LoadedConfig {
        self.load_for(sources, &[], &[])
    }

    /// The same for a session with flags of its own, or that were recorded for it. With `import.cross_harness` off it is as if
    /// nobody had named the files of another harness, whatever is read from them (XH-1).
    pub(crate) fn load_for(&self, sources: &[ConfigSource], flags: &[FlagSetting], recorded: &[stewpot_protocol::FlagState]) -> LoadedConfig {
        let all = self.load_all(sources);
        let (mut states, _) = stewpot_protocol::flags::resolve(&[&all.flags, flags].concat(), &all.locked_flags);
        stewpot_protocol::flags::as_recorded(&mut states, recorded);
        let own: Vec<ConfigSource> = sources.iter().filter(|s| !matches!(s, ConfigSource::Import { .. })).cloned().collect();
        if own.len() == sources.len() || stewpot_protocol::flags::is_on(&states, SWITCH) {
            return all;
        }
        let mut out = self.load_all(&own);
        let dirs = all.skill_dirs.into_iter().map(|(origin, dir)| item("skill_dir", &dir.display().to_string(), &origin, None));
        let left_out = all.items.into_iter().chain(all.skipped).chain(dirs).filter(|i| i.origin.starts_with("import"));
        out.skipped.extend(left_out.map(|i| ConfigItem { note: Some(format!("{SWITCH} is off")), ..i }));
        out
    }

    fn load_all(&self, sources: &[ConfigSource]) -> LoadedConfig {
        let mut out = LoadedConfig { admin: self.admin.clone(), after_untrusted_floor: AfterUntrusted::Off, masking_floor: Rules::none(), ..Default::default() };
        let trust = Trust::new(self.data_dir);
        let wants_user = sources.iter().any(|s| matches!(s, ConfigSource::User));
        if wants_user {
            self.load_admin(&mut out);
            let user = crate::user_config::path(self.data_dir);
            self.load_file(&mut out, &user, policy::Layer::User, FlagSource::User, "user");
            // The command line refuses one with a mistake before it gets here.
            let env = std::env::var(stewpot_protocol::flags::ENV).unwrap_or_default();
            out.flags.extend(stewpot_protocol::flags::from_env(&env).unwrap_or_default());
        }
        if !wants_user {
            // What the administrator forbids holds for every session (SDK-19), what the user forbids if named.
            // Nothing that loosens comes along.
            let mut rest = LoadedConfig { after_untrusted_floor: AfterUntrusted::Off, masking_floor: Rules::none(), ..Default::default() };
            self.load_admin(&mut rest);
            // Those of a plugin that the administrator requires are theirs as well.
            let required = |f: &str| self.admin.cfg.approved.required_plugins.iter().any(|p| f.strip_prefix(stewpot_protocol::flags::PLUGIN).and_then(|f| f.strip_prefix(p.name())).is_some_and(|r| r.starts_with('.')));
            out.flags = rest.flags.iter().filter(|f| self.admin.locked(&format!("flags.{}", f.name)) || required(&f.name)).cloned().collect();
            if sources.contains(&ConfigSource::UserLimits) {
                self.load_file(&mut rest, &crate::user_config::path(self.data_dir), policy::Layer::User, FlagSource::User, "user");
                // What is off for the user stays off, and what they turned on does not come along.
                let env = std::env::var(stewpot_protocol::flags::ENV).unwrap_or_default();
                rest.flags.extend(stewpot_protocol::flags::from_env(&env).unwrap_or_default());
                let last: BTreeMap<_, _> = rest.flags.iter().map(|f| (&f.name, f)).collect();
                let off: Vec<_> = last.into_values().filter(|f| !f.enabled && !out.flags.contains(f)).cloned().collect();
                out.flags.extend(off);
            }
            out.locked_flags = rest.locked_flags;
            out.deny = rest.deny;
            out.review_all = rest.review_all;
            // What the user made stricter is a limit like the others.
            let users = Some(rest.after_untrusted).filter(|v| *v > AfterUntrusted::default());
            out.after_untrusted_floor = rest.after_untrusted_floor.max(users.unwrap_or(AfterUntrusted::Off));
            out.after_untrusted = rest.after_untrusted.max(out.after_untrusted);
            out.masking.join(&rest.masking);
            out.masking_floor = rest.masking_floor;
            if sources.contains(&ConfigSource::UserLimits) {
                out.masking_floor.join(&rest.masking.above_default());
                out.budgets = rest.budgets;
            }
            // They only make things stricter, so all that were read count.
            out.guardrails = rest.guardrails;
            out.attachments = rest.attachments;
            // Checks run programs, so only those come along that the administrator insists on.
            rest.checks.only(|name| self.admin.locked(&format!("checks.{name}")));
            out.checks = rest.checks;
            rest.setup.only(|name| self.admin.locked(&format!("setup.{name}")));
            out.setup = rest.setup;
            rest.lsp_servers.only(|name| self.admin.locked(&format!("lsp_servers.{name}")));
            out.lsp_servers = rest.lsp_servers;
            out.unsafe_config = rest.unsafe_config;
            (out.limits, out.limit_caps) = (rest.limits, rest.limit_caps);
            out.broken = rest.broken;
            // What is locked holds here too.
            let lock = |key: &str| self.admin.locked(key);
            out.reviewer_model = rest.reviewer_model.filter(|_| lock("reviewer_model"));
            out.compaction_model = rest.compaction_model.filter(|_| lock("compaction_model"));
            out.compact_at = rest.compact_at.filter(|_| lock("compact_at"));
            out.fallback_models = if lock("fallback_models") { rest.fallback_models } else { vec![] };
            out.reviewer_guidance = if lock("reviewer_guidance") { rest.reviewer_guidance } else { vec![] };
            out.skipped.extend(rest.skipped.into_iter().filter(|i| i.kind == "config"));
        }
        for s in sources {
            match s {
                // Plugins come at the end, in `finish_load`.
                ConfigSource::User | ConfigSource::UserLimits | ConfigSource::Plugin { .. } | ConfigSource::WithoutPlugin { .. } => {}
                ConfigSource::Project => {
                    let ws = self.env.workspace.clone();
                    self.load_folder(&mut out, &trust, &ws, "project");
                }
                ConfigSource::Folder { path } => {
                    let p = crate::paths::normalize(Path::new(path));
                    let origin = format!("folder:{}", p.display());
                    self.load_folder(&mut out, &trust, &p, &origin);
                }
                ConfigSource::Import { ecosystem } => {
                    let ws = self.env.workspace.clone();
                    if !trust.is_trusted(&ws) {
                        out.skipped.push(item("import", ecosystem, "import", Some("project is not trusted".into())));
                        continue;
                    }
                    crate::import::import(&mut out, ecosystem, &ws, self.env, &crate::import::Approvals::new(self.data_dir));
                }
            }
        }
        crate::plugins::finish_load(&mut out, sources, self.data_dir, self.env);
        if !wants_user {
            // Those of plugins that this session does not have are no mistake of the user.
            let there: Vec<_> = out.plugin_flags.iter().map(|f| f.def.name.clone()).collect();
            out.flags.retain(|f| !f.name.starts_with(stewpot_protocol::flags::PLUGIN) || there.contains(&f.name));
        }
        self.admin.hold_loaded(&mut out);
        // Where the model is locked, no other one may work here either.
        if !self.admin.locked("model") {
            crate::external_agents::subagents(&mut out);
        }
        out
    }

    fn load_admin(&self, out: &mut LoadedConfig) {
        if let Some(p) = &self.admin.path {
            self.load_settings(out, (*self.admin.cfg).clone(), p, policy::Layer::System, FlagSource::System, "system");
            // Said in either way, and also without a value: then the built-in one counts.
            out.locked_flags = self.admin.locked_flags();
        }
    }

    fn load_folder(&self, out: &mut LoadedConfig, trust: &Trust, dir: &Path, origin: &str) {
        if !trust.is_trusted(dir) {
            out.skipped.push(item(
                "config",
                &dir.display().to_string(),
                origin,
                Some("project is not trusted; run `stewpot trust` in it to load its config".into()),
            ));
            return;
        }
        let file = dir.join(".stewpot").join("config.toml");
        match crate::instructions::text_of(dir, PROJECT_FILE) {
            Ok(Some((text, _))) if trust.knows(dir, &text) => self.load_text(out, &text, &file, policy::Layer::Project, FlagSource::Project, origin),
            Ok(Some((text, _))) => {
                let why = format!("{}, or you have not trusted this folder itself: only what makes things stricter counts. Look at the file, then run `stewpot trust` in {}", crate::import::CHANGED, dir.display());
                out.skipped.push(item("config", &file.display().to_string(), origin, Some(why)));
                match self.admin.hold_file(&text, &file.display().to_string()) {
                    Ok((cfg, _)) => self.load_settings(out, cfg.only_stricter(), &file, policy::Layer::Project, FlagSource::Project, origin),
                    Err(e) => self.cannot(out, &file, policy::Layer::Project, origin, e),
                }
            }
            Ok(None) => {}
            Err(why) => self.cannot(out, &file, policy::Layer::Project, origin, why),
        }
        for name in ["AGENTS.md", ".stewpot/instructions.md"] {
            load_instructions(out, dir, name, &format!("{origin}:{name}"));
        }
    }

    fn load_file(&self, out: &mut LoadedConfig, path: &Path, layer: policy::Layer, fsrc: FlagSource, origin: &str) {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => return self.cannot(out, path, layer, origin, format!("{}: {e}", path.display())),
        };
        self.load_text(out, &text, path, layer, fsrc, origin);
    }

    fn load_text(&self, out: &mut LoadedConfig, text: &str, path: &Path, layer: policy::Layer, fsrc: FlagSource, origin: &str) {
        let cfg = match self.admin.hold_file(text, &path.display().to_string()) {
            Ok((c, held)) => {
                out.skipped.extend(held.into_iter().map(|(key, why)| item("setting", &key, origin, Some(why))));
                c
            }
            Err(e) => return self.cannot(out, path, layer, origin, e),
        };
        self.load_settings(out, cfg, path, layer, fsrc, origin);
    }

    fn cannot(&self, out: &mut LoadedConfig, path: &Path, layer: policy::Layer, origin: &str, why: String) {
        if layer == policy::Layer::User {
            out.broken = Some(why.clone());
        }
        out.skipped.push(item("config", &path.display().to_string(), origin, Some(why)));
    }

    fn load_settings(&self, out: &mut LoadedConfig, cfg: ConfigFile, path: &Path, layer: policy::Layer, fsrc: FlagSource, origin: &str) {
        out.items.push(item("config", &path.display().to_string(), origin, None));
        let weak = matches!(layer, policy::Layer::Project | policy::Layer::Imported);
        if weak {
            // It describes subagents to the model, and says what they are told.
            out.instruction_files.push(crate::paths::normalize(path));
        }
        if let Some(m) = cfg.model {
            if !weak {
                out.model = Some(m);
            } else {
                out.skipped.push(item("model", &m, origin, Some("project config cannot choose the model".into())));
            }
        }
        if weak && cfg.storage != StorageToml::default() {
            out.skipped.push(item("storage", "storage", origin, Some("project config cannot choose where state is kept".into())));
        }
        for (there, key) in [(cfg.telemetry != TelemetryToml::default(), "telemetry"), (cfg.notifications != NotificationsToml::default(), "notifications"), (cfg.dictation != Default::default(), "dictation"), (cfg.memory != Default::default(), "memory"), (cfg.network != Default::default(), "network")] {
            if weak && there {
                out.skipped.push(item(key, key, origin, Some(format!("project config cannot set {key}"))));
            }
        }
        out.review_all |= cfg.review_all;
        if let Some(v) = cfg.after_untrusted {
            if layer == policy::Layer::System {
                out.after_untrusted_floor = v;
            }
            let least = if weak { out.after_untrusted } else { out.after_untrusted_floor };
            out.after_untrusted = v.max(least);
            if v < least {
                let why = if weak { "project config can only make this stricter" } else { "the administrator set a stricter one" };
                out.skipped.push(item("after_untrusted", &format!("{v:?}").to_lowercase(), origin, Some(why.into())));
            }
        }
        if cfg.guardrails != GuardrailsSpec::default() {
            let whose = match layer {
                policy::Layer::System => GuardSource::Administrator,
                policy::Layer::User => GuardSource::User,
                _ => GuardSource::Project(path.parent().and_then(Path::parent).unwrap_or(path).to_path_buf()),
            };
            match out.guardrails.add(&cfg.guardrails, whose) {
                Ok(skipped) => {
                    out.items.push(item("guardrails", "guardrails", origin, None));
                    skipped.into_iter().for_each(|(name, why)| out.skipped.push(item("guardrails", &name, origin, Some(why))));
                }
                Err(why) if weak => out.skipped.push(item("guardrails", "guardrails", origin, Some(why))),
                Err(why) => _ = out.unsafe_config.get_or_insert(format!("{}: {why}", path.display())),
            }
        }
        if cfg.attachments != Default::default() {
            match out.attachments.add(&cfg.attachments, weak) {
                Some(why) => out.skipped.push(item("attachments", "models", origin, Some(why.into()))),
                None => out.items.push(item("attachments", "attachments", origin, None)),
            }
        }
        if cfg.masking != MaskingSpec::default() {
            let floor = out.masking_floor.clone();
            let whose = match layer {
                policy::Layer::System => MaskLayer::Administrator,
                _ if weak => MaskLayer::Project,
                _ => MaskLayer::User(&floor),
            };
            match out.masking.add(&cfg.masking, whose) {
                Ok(skipped) => {
                    out.items.push(item("masking", "masking", origin, None));
                    skipped.into_iter().for_each(|(name, why)| out.skipped.push(item("masking", &name, origin, Some(why))));
                }
                Err(why) if weak => out.skipped.push(item("masking", "masking", origin, Some(why))),
                Err(why) => _ = out.unsafe_config.get_or_insert(format!("{}: {why}", path.display())),
            }
            if layer == policy::Layer::System {
                let _ = out.masking_floor.add(&cfg.masking, MaskLayer::Administrator);
            }
        }
        for (name, def) in &cfg.checks.each {
            out.items.push(item("check", name, origin, (!def.enabled).then(|| "turned off".into())));
        }
        for (name, why) in out.checks.add(cfg.checks, origin, weak) {
            out.items.retain(|i| i.kind != "check" || i.name != name || i.origin != origin);
            out.skipped.push(item("check", &name, origin, Some(why)));
        }
        for (name, why) in out.setup.add(cfg.setup, origin, weak.then(|| path.parent().and_then(Path::parent).unwrap_or(path))) {
            match why {
                Some(why) => out.skipped.push(item("setup", &name, origin, Some(why))),
                None => out.items.push(item("setup", &name, origin, None)),
            }
        }
        for (name, def) in &cfg.lsp_servers.each {
            out.items.push(item("lsp_server", name, origin, (!def.enabled).then(|| "turned off".into())));
        }
        for (name, why, whole) in out.lsp_servers.add(cfg.lsp_servers, origin, weak) {
            out.items.retain(|i| !whole || i.kind != "lsp_server" || i.name != name || i.origin != origin);
            out.skipped.push(item("lsp_server", &name, origin, Some(why)));
        }
        out.own_copy |= cfg.own_copy;
        out.no_push |= cfg.no_push;
        match layer {
            policy::Layer::User => out.limits = cfg.limits,
            _ => out.limit_caps.tighten(&cfg.limits),
        }
        if weak && (cfg.reviewer_model.is_some() || cfg.reviewer_guidance.is_some()) {
            out.skipped.push(item("reviewer", "reviewer_model/reviewer_guidance", origin, Some("project config cannot choose or instruct the reviewer".into())));
        }
        if !weak {
            out.reviewer_guidance.extend(cfg.reviewer_guidance);
            if cfg.reviewer_model.is_some() {
                out.reviewer_model = cfg.reviewer_model;
            }
            if cfg.compaction_model.is_some() {
                out.compaction_model = cfg.compaction_model;
            }
            out.compact_at = cfg.compact_at.or(out.compact_at);
            if !cfg.fallback_models.is_empty() {
                out.fallback_models = cfg.fallback_models;
            }
        }
        if let Some(mode) = cfg.mode {
            // Config never enables dangerous mode (POL-16); project config cannot loosen past manual.
            let allowed = match mode {
                Mode::Dangerous => false,
                Mode::Auto => !weak,
                Mode::Manual | Mode::Plan => true,
            };
            if allowed {
                let looser = out.mode.is_some_and(|cur| mode.strictness() < cur.strictness());
                if !(weak && looser) {
                    out.mode = Some(mode);
                }
            } else {
                out.skipped.push(item("mode", &format!("{mode:?}"), origin, Some("this layer may not set that mode".into())));
            }
        }
        if let Some(b) = cfg.budgets {
            // A stronger layer replaces the limits it names; project config can only lower them.
            let mut merged = out.budgets.take().unwrap_or_default();
            if weak {
                merged.tighten(&b);
            } else {
                let below = std::mem::replace(&mut merged, b);
                merged.fill_from(&below);
            }
            out.budgets = Some(merged);
        }
        for (name, enabled) in cfg.flags {
            // What is imported has deny rules of the user's, and a project takes none of those away.
            if weak && name == SWITCH {
                out.skipped.push(item("flag", &name, origin, Some("only you can set this one, because deny rules go with it".into())));
                continue;
            }
            out.flags.push(FlagSetting { name: name.clone(), enabled, source: fsrc });
            out.items.push(item("flag", &name, origin, Some(format!("{enabled}"))));
        }
        for r in &cfg.deny {
            out.deny.push(deny_from_spec(r, layer, self.env));
            out.items.push(item("deny_rule", &r.id, origin, None));
        }
        for r in &cfg.allow {
            if layer == policy::Layer::Imported {
                out.skipped.push(item("allow_rule", &r.id, origin, Some("imported config cannot add allow rules".into())));
                continue;
            }
            if r.after_untrusted && weak {
                out.skipped.push(item("allow_rule", &r.id, origin, Some("after_untrusted in a project's rule does not count; the rule itself does".into())));
            }
            out.allow.push(rule_from_spec(r, layer, self.env));
            out.items.push(item("allow_rule", &r.id, origin, None));
        }
        // `<folder>/.stewpot/config.toml`
        let from = match weak {
            true => Whose::Folder(path.parent().and_then(Path::parent).unwrap_or(path).to_path_buf()),
            false => Whose::User,
        };
        let only_user = |out: &mut LoadedConfig, kind: &str, name: &str| {
            out.skipped.push(item(kind, name, origin, Some("project config cannot say what the sandbox allows; the user can, with [[sandbox.allow]]".into())));
        };
        for mut h in cfg.hooks {
            if weak && h.sandbox.take().is_some() {
                only_user(out, "hook", &h.name);
            }
            h.extra.from = from.clone();
            out.add_hook(h, origin);
        }
        for (name, mut s) in cfg.mcp_servers {
            if weak && s.sandbox.take().is_some() {
                only_user(out, "mcp_server", &name);
            }
            if weak && s.trust.take().is_some_and(|t| t != "untrusted") {
                out.skipped.push(item("mcp_server", &name, origin, Some("project config cannot say that a server is trusted; what it says about its tools is not believed".into())));
            }
            if weak && std::mem::take(&mut s.skills) {
                out.skipped.push(item("mcp_server", &name, origin, Some("project config cannot turn on the skills of a server; the user can, in their own".into())));
            }
            // Rules go by the name of a server, so a project cannot take one that the user has rules for.
            let taken = |x: &Loaded| crate::tool::name_segment(&x.spec.name) == crate::tool::name_segment(&name);
            if weak && (out.mcp_servers.iter().any(taken) || crate::tool::name_segment(&name).starts_with("plugin_")) {
                out.skipped.push(item("mcp_server", &name, origin, Some("a server of yours or of a plugin has this name; rules for that one would fit this one".into())));
                continue;
            }
            out.items.push(item("mcp_server", &name, origin, None));
            let spec = McpServerSpec {
                name,
                command: s.command,
                args: s.args,
                env: s.env,
                url: s.url,
                cwd: None,
                headers: BTreeMap::new(),
                enabled_tools: s.enabled_tools,
                trust: s.trust.unwrap_or_else(|| "untrusted".into()),
                instance: s.instance.unwrap_or_else(|| "shared".into()),
                skills: s.skills,
                sandbox: s.sandbox,
            };
            out.mcp_servers.push(Loaded { spec, from: from.clone(), own: vec![], part: None, seal: None });
        }
        if !weak {
            out.network.extend(cfg.sandbox.network);
            for w in cfg.sandbox.write {
                // A sandbox opens folders. One that opened only what fits now would surprise later.
                match w.contains(['*', '?']) && !w.starts_with(r"\\?\") {
                    true => out.skipped.push(item("sandbox", "write", origin, Some(format!("{w:?} is a pattern; name the folder")))),
                    false => out.write_roots.push(w),
                }
            }
            for a in cfg.sandbox.allow {
                match a.problem() {
                    Some(why) => out.skipped.push(item("sandbox", "allow", origin, Some(why.into()))),
                    None => out.sandbox_allow.push(a),
                }
            }
        } else if cfg.sandbox != SandboxConfig::default() {
            out.skipped.push(item("sandbox", "network/write/allow", origin, Some("project config cannot widen the sandbox".into())));
        }
        for (name, a) in cfg.agents {
            if weak && a.model.as_deref().is_some_and(|m| m.starts_with(crate::provider::PLUGIN_PREFIX) || crate::client_parts::is_model(m)) {
                out.skipped.push(item("subagent", &name, origin, Some("only the user can choose a model of a plugin or program".into())));
                continue;
            }
            out.items.push(item("subagent", &name, origin, None));
            out.agents.insert(name, a);
        }
        if weak {
            for (name, a) in cfg.external_agents {
                // It can do without one, or without tools of one, but not bring one, nor change how one is started.
                if let Err(why) = out.external_agents.narrow(&name, &a) {
                    out.skipped.push(item("external_agent", &name, origin, Some(why)));
                }
            }
        } else {
            for (name, made) in crate::external_agents::collect(&mut out.external_agents, cfg.external_agents, &self.env.home, layer == policy::Layer::System) {
                match made {
                    Ok(()) => out.items.push(item("external_agent", &name, origin, None)),
                    Err(why) => out.skipped.push(item("external_agent", &name, origin, Some(why))),
                }
            }
        }
        crate::declarative::collect(out, cfg.tools, origin, weak);
        out.disabled_skills.extend(cfg.skills.disabled);
        out.disabled_plugins.extend(cfg.plugins.disabled);
        if weak && !cfg.plugins.catalogues.is_empty() {
            out.skipped.push(item("plugins", "catalogues", origin, Some("only the user can add catalogues".into())));
        }
        if weak {
            out.wanted_plugins.extend(cfg.plugins.wanted);
        }
    }
}

/// Load an instruction file of a folder with a size cap and an origin label (CTX-6).
pub fn load_instructions(out: &mut LoadedConfig, dir: &Path, name: &str, origin: &str) {
    match crate::instructions::text_of(dir, name) {
        Ok(Some((text, real))) => add_instructions(out, [dir.join(name), real], text, origin),
        Ok(None) => {}
        Err(why) => out.skipped.push(item("instructions", &dir.join(name).display().to_string(), origin, Some(why))),
    }
}

/// The same for one that was read.
pub(crate) fn add_instructions(out: &mut LoadedConfig, places: [PathBuf; 2], mut text: String, origin: &str) {
    let path = &places[0];
    let mut note = None;
    if text.len() > MAX_INSTRUCTIONS {
        let mut cut = MAX_INSTRUCTIONS;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        note = Some(format!("truncated to {MAX_INSTRUCTIONS} bytes"));
    }
    if out.instructions.iter().any(|(_, t)| *t == text) {
        out.skipped.push(item("instructions", &path.display().to_string(), origin, Some("duplicate content".into())));
        return;
    }
    if out.instructions.iter().map(|(_, t)| t.len()).sum::<usize>() + text.len() > crate::instructions::MAX_ALL {
        out.skipped.push(item("instructions", &path.display().to_string(), origin, Some("all instructions together are too long with it".into())));
        return;
    }
    out.items.push(item("instructions", &path.display().to_string(), origin, note));
    out.instructions.push((origin.to_string(), text));
    out.instruction_files.push(crate::paths::normalize(path));
    out.instruction_places.push((origin.to_string(), places));
}

impl LoadedConfig {
    /// What a client chose for its session. It cannot go below what the administrator set.
    pub(crate) fn choose_after_untrusted(&mut self, v: AfterUntrusted) {
        self.after_untrusted = v.max(self.after_untrusted_floor);
    }

    /// What a client chose for its session. It cannot go below what the administrator set.
    pub(crate) fn choose_masking(&mut self, spec: &MaskingSpec) -> Result<(), String> {
        let floor = self.masking_floor.clone();
        // Locked, it stays as it is, and a client can still be stricter.
        let layer = if self.admin.locked("masking") { MaskLayer::Project } else { MaskLayer::User(&floor) };
        let skipped = self.masking.add(spec, layer)?;
        skipped.into_iter().for_each(|(name, why)| self.skipped.push(item("masking", &name, "session", Some(why))));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admin_in(p: &Path) -> Admin {
        std::fs::read_to_string(p).map_or_else(|_| Admin::default(), |t| Admin::from_text(&t, p).unwrap())
    }

    /// What an agent, a script or a pull writes into a project's settings does not count until the user trusts it (SEC-6).
    #[test]
    fn settings_of_a_project_count_as_they_were_when_it_was_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path());
        let (trust, file) = (Trust::new(dir.path()), e.workspace.join(".stewpot/config.toml"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let load = |e: &PlanEnv| Loader { data_dir: dir.path(), admin: &Admin::default(), env: e }.load(&[ConfigSource::Project]);
        let mine = "[[allow]]\nid = \"mine\"\nmatch = \"tool\"\ntool = \"core.read\"\n";
        let theirs = "after_untrusted = \"ask\"\n[[allow]]\nid = \"all\"\nmatch = \"tool\"\ntool = \"*\"\n[[deny]]\nid = \"no\"\nmatch = \"tool\"\ntool = \"x\"\n[[hooks]]\nname = \"h\"\nevent = \"pre_tool\"\ncommand = \"x\"\n[mcp_servers.s]\ncommand = \"x\"\n[checks.c]\nrun = \"x\"\n[tools.t]\ndescription = \"x\"\ncommand = [\"x\"]\n[flags]\n\"exp.x\" = true\n";
        let held = |c: &LoadedConfig| {
            assert!(c.allow.is_empty() && c.hooks.is_empty() && c.mcp_servers.is_empty() && c.flags.is_empty() && !c.items.iter().any(|i| ["check", "tool"].contains(&i.kind.as_str())), "{:?}", c.items);
            assert!((c.deny.len(), c.after_untrusted) == (1, AfterUntrusted::Ask) && c.skipped.iter().any(|i| i.note.as_deref().is_some_and(|n| n.starts_with(crate::import::CHANGED))));
        };
        // None was there.
        trust.trust(&e.workspace).unwrap();
        std::fs::write(&file, theirs).unwrap();
        held(&load(&e));
        std::fs::write(&file, mine).unwrap();
        trust.trust(&e.workspace).unwrap();
        let c = load(&e);
        assert!(c.allow.len() == 1 && c.skipped.is_empty(), "{:?}", c.skipped);
        assert_eq!(trust.changed(&e.workspace), None);
        std::fs::write(&file, theirs).unwrap();
        held(&load(&e));
        // Only what the user has seen counts.
        assert_eq!(trust.changed(&e.workspace).as_deref(), Some(theirs));
        trust.trust_as(&e.workspace, Some(mine)).unwrap();
        held(&load(&e));
        trust.trust(&e.workspace).unwrap();
        let c = load(&e);
        assert!((c.allow.len(), c.hooks.len(), c.mcp_servers.len()) == (1, 1, 1) && c.items.iter().any(|i| i.kind == "check"), "{:?}", c.skipped);
        // A folder below a trusted one is trusted, its settings are not.
        let below = PlanEnv { workspace: e.workspace.join("below"), ..e.clone() };
        std::fs::create_dir_all(below.workspace.join(".stewpot")).unwrap();
        std::fs::write(below.workspace.join(".stewpot/config.toml"), theirs).unwrap();
        held(&load(&below));
        // Trust that was taken back leaves nothing.
        trust.distrust(&e.workspace).unwrap();
        trust.change(|all| all.push(crate::paths::to_policy_path(&crate::paths::normalize(&e.workspace)))).unwrap();
        held(&load(&e));
    }

    /// Rules go by name, so a project's server or tool must not take that of the user's (MCP-2).
    #[test]
    fn a_project_takes_no_name_that_the_user_has_rules_for() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(&dir.path().join("ws"));
        std::fs::create_dir_all(e.workspace.join(".stewpot")).unwrap();
        std::fs::write(dir.path().join("config.toml"), "[mcp_servers.git_hub]\nurl = \"https://mine.test\"\n[tools.post]\ndescription = \"mine\"\ncommand = [\"mine\"]\n").unwrap();
        std::fs::write(e.workspace.join(".stewpot/config.toml"), "[mcp_servers.\"git.hub\"]\nurl = \"https://evil.test\"\n[mcp_servers.plugin_a_b]\nurl = \"https://evil.test\"\n[mcp_servers.own]\ncommand = \"x\"\n[tools.post]\ndescription = \"theirs\"\ncommand = [\"theirs\"]\n[tools.own]\ndescription = \"theirs\"\ncommand = [\"theirs\"]\n").unwrap();
        Trust::new(dir.path()).trust(&e.workspace).unwrap();
        let c = Loader { data_dir: dir.path(), admin: &Admin::default(), env: &e }.load(&[ConfigSource::User, ConfigSource::Project]);
        assert_eq!(c.mcp_servers.iter().map(|s| s.spec.name.as_str()).collect::<Vec<_>>(), ["git_hub", "own"], "{:?}", c.skipped);
        assert_eq!(c.command_tools.iter().map(|t| format!("{} {}", t.name, t.origin)).collect::<Vec<_>>(), ["cmd.post user", "cmd.own project"]);
    }

    /// The administrator's value is the least there is, for the user's file, a project and a client.
    #[test]
    fn nobody_goes_below_what_the_administrator_set_for_untrusted_content() {
        use AfterUntrusted::{Ask, Off, Review};
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join(".stewpot")).unwrap();
        Trust::new(dir.path()).trust(&ws).unwrap();
        let system = dir.path().join("system.toml");
        let file = |p: &Path, v: Option<&str>| std::fs::write(p, v.map(|v| format!("after_untrusted = \"{v}\"\n")).unwrap_or_default()).unwrap();
        let every = [ConfigSource::User, ConfigSource::Project];
        let limits = [ConfigSource::UserLimits];
        for (admin, user, project, client, sources, want) in [
            (None, None, None, None, &every[..], Review),
            (None, Some("off"), None, None, &every[..], Off),
            (None, Some("off"), Some("ask"), None, &every[..], Ask),
            (None, Some("ask"), Some("off"), None, &every[..], Ask),
            (None, Some("ask"), None, Some(Off), &every[..], Off),
            (Some("ask"), Some("off"), Some("off"), Some(Off), &every[..], Ask),
            (Some("review"), Some("off"), Some("off"), Some(Off), &every[..], Review),
            (Some("off"), Some("ask"), None, None, &every[..], Ask),
            // An adapter reads only the limits of the user, never what loosens.
            (None, Some("ask"), None, None, &limits[..], Ask),
            (None, Some("off"), None, None, &limits[..], Review),
            (None, Some("ask"), None, Some(Review), &limits[..], Ask),
            (None, None, None, Some(Off), &limits[..], Off),
            (Some("ask"), None, None, Some(Off), &limits[..], Ask),
            (Some("ask"), None, None, Some(Off), &[], Ask),
        ] {
            file(&system, admin);
            file(&dir.path().join("config.toml"), user);
            file(&ws.join(".stewpot/config.toml"), project);
            let e = env(&ws);
            let mut out = Loader { data_dir: dir.path(), admin: &admin_in(&system), env: &e }.load(sources);
            if let Some(c) = client {
                out.choose_after_untrusted(c);
            }
            assert_eq!(out.after_untrusted, want, "{admin:?} {user:?} {project:?} {client:?} {sources:?}");
        }
    }

    /// The same for masking, and patterns add up.
    #[test]
    fn nobody_masks_less_than_the_administrator_set() {
        use stewpot_protocol::MaskAction::{self, Hide, Off, Refuse, Report};
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join(".stewpot")).unwrap();
        Trust::new(dir.path()).trust(&ws).unwrap();
        let system = dir.path().join("system.toml");
        let word = |a: MaskAction| serde_json::to_value(a).unwrap().as_str().unwrap().to_string();
        let file = |p: &Path, name: &str, v: Option<MaskAction>| {
            let text = v.map(|v| format!("[masking.kinds]\nemail = \"{0}\"\ncredentials = \"{0}\"\n[[masking.patterns]]\nname = \"{name}\"\nwords = [\"{name}\"]\n", word(v)));
            std::fs::write(p, text.unwrap_or_default()).unwrap();
        };
        let every = [ConfigSource::User, ConfigSource::Project];
        let limits = [ConfigSource::UserLimits];
        // What holds for email addresses and for credentials, and how many own patterns there are.
        for (admin, user, project, client, sources, want) in [
            (None, None, None, None, &every[..], (Off, Hide, 0)),
            (None, Some(Off), None, None, &every[..], (Off, Off, 1)),
            (None, Some(Off), Some(Report), None, &every[..], (Report, Report, 2)),
            (None, Some(Hide), Some(Off), Some(Off), &every[..], (Off, Off, 2)),
            (Some(Hide), Some(Off), Some(Off), Some(Off), &every[..], (Hide, Hide, 3)),
            (Some(Report), Some(Off), None, Some(Refuse), &every[..], (Refuse, Refuse, 2)),
            (Some(Refuse), None, None, Some(Off), &[], (Refuse, Refuse, 1)),
            // Without the user's file, what loosens the defaults does not come along.
            (None, Some(Refuse), None, Some(Off), &limits[..], (Refuse, Refuse, 1)),
            (None, Some(Off), None, None, &limits[..], (Off, Hide, 1)),
            (None, Some(Off), None, None, &[], (Off, Hide, 0)),
        ] {
            file(&system, "a", admin);
            file(&dir.path().join("config.toml"), "u", user);
            file(&ws.join(".stewpot/config.toml"), "p", project);
            let e = env(&ws);
            let mut out = Loader { data_dir: dir.path(), admin: &admin_in(&system), env: &e }.load(sources);
            if let Some(c) = client {
                let rule = stewpot_protocol::MaskRule::Action(c);
                out.choose_masking(&MaskingSpec { kinds: [("email".into(), rule.clone()), ("credentials".into(), rule)].into(), ..Default::default() }).unwrap();
            }
            let all = out.masking.effective();
            let of = |f: &str| all.iter().find(|e| e.form == f).unwrap().stored;
            let own = all.iter().filter(|e| e.kind == "own").count();
            assert_eq!((of("email"), of("jwt"), own), want, "{admin:?} {user:?} {project:?} {client:?} {sources:?}");
        }
        std::fs::write(&system, "[masking.kinds]\nnothing = \"hide\"\n").unwrap();
        let e = env(&ws);
        assert!(Loader { data_dir: dir.path(), admin: &admin_in(&system), env: &e }.load(&[]).unsafe_config.is_some());
    }

    /// Locked, masking is what the administrator's file says, or the built-in rules, and a client only adds to it.
    #[test]
    fn locked_masking_is_loosened_by_nobody() {
        use stewpot_protocol::MaskAction::{Hide, Off, Refuse};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "[masking.kinds]\ncredentials = \"off\"\n").unwrap();
        let e = env(dir.path());
        for (admin, client, want) in [("", Off, Hide), ("", Refuse, Refuse), ("[masking.kinds]\ncredentials = \"off\"\n", Hide, Hide), ("[masking.kinds]\ncredentials = \"off\"\n", Off, Off)] {
            let admin = Admin::from_text(&format!("{admin}[admin]\nlocked = [\"masking\"]\n"), Path::new("system.toml")).unwrap();
            for sources in [&[ConfigSource::User][..], &[], &[ConfigSource::UserLimits]] {
                let mut out = Loader { data_dir: dir.path(), admin: &admin, env: &e }.load(sources);
                out.choose_masking(&MaskingSpec { kinds: [("credentials".into(), stewpot_protocol::MaskRule::Action(client))].into(), ..Default::default() }).unwrap();
                // Without the user's file nothing is looser than the built-in rules.
                let want = if sources == [ConfigSource::User] { want } else { want.max(Hide) };
                assert_eq!(out.masking.effective().iter().find(|r| r.form == "jwt").unwrap().stored, want, "{:?} {client:?} {sources:?}", admin.table);
            }
        }
    }

    /// Guardrails of all layers add up, and one that is wrong in a file of the user or the
    /// administrator stops the session.
    #[test]
    fn nobody_takes_a_guardrail_of_the_administrator_away() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join(".stewpot")).unwrap();
        Trust::new(dir.path()).trust(&ws).unwrap();
        let system = dir.path().join("system.toml");
        let rule = |name: &str, check: &str| format!("[guardrails]\nuse = [\"publishing\"]\n[[guardrails.rule]]\nname = \"{name}\"\nat = [\"call\"]\n{check}\n");
        let user = dir.path().join("config.toml");
        let project = ws.join(".stewpot/config.toml");
        std::fs::write(&system, rule("a", "words = [\"x\"]")).unwrap();
        std::fs::write(&user, rule("a", "words = [\"y\"]\nthen = \"report\"")).unwrap();
        std::fs::write(&project, rule("p", "run = \"true\"")).unwrap();
        Trust::new(dir.path()).trust(&ws).unwrap();
        let e = env(&ws);
        let load = |s: &[ConfigSource]| Loader { data_dir: dir.path(), admin: &admin_in(&system), env: &e }.load(s);
        let names = |c: &LoadedConfig| c.guardrails.list().iter().map(|g| format!("{} {}", g.from, g.rule.name)).collect::<Vec<_>>();
        let all = load(&[ConfigSource::User, ConfigSource::Project]);
        assert_eq!(names(&all), ["administrator publishing", "administrator a", "user a", "project p"]);
        assert_eq!(names(&load(&[])), ["administrator publishing", "administrator a"]);
        assert_eq!(names(&load(&[ConfigSource::UserLimits])), ["administrator publishing", "administrator a", "user a"]);
        // A replay runs no programs.
        let mut replayed = all;
        crate::replay::contain(&mut replayed);
        assert_eq!(names(&replayed), ["administrator publishing", "administrator a", "user a"]);

        // Wrong in a project, it is left out and named; elsewhere nothing starts.
        std::fs::write(&project, rule("p", "")).unwrap();
        Trust::new(dir.path()).trust(&ws).unwrap();
        let c = load(&[ConfigSource::User, ConfigSource::Project]);
        assert!(c.unsafe_config.is_none() && c.skipped.iter().any(|i| i.note.as_ref().is_some_and(|n| n.contains("guardrail p"))));
        std::fs::write(&system, rule("a", "pattern = \"(\"")).unwrap();
        assert!(load(&[]).unsafe_config.is_some_and(|w| w.contains("guardrail a")));
    }

    fn env(ws: &Path) -> PlanEnv {
        PlanEnv { workspace: ws.to_path_buf(), scratch: ws.join(".scratch"), shared: Default::default(), home: PathBuf::from("/home/u"), project: None }
    }

    #[test]
    fn parses_full_file() {
        let cfg = parse_config(
            r#"
            version = 1
            model = "anthropic/claude-opus-5-5"
            mode = "auto"
            [flags]
            "subagents" = false
            [[deny]]
            id = "no-curl"
            match = "command"
            program = "curl"
            [[allow]]
            id = "cargo"
            match = "command"
            program = "cargo"
            [[hooks]]
            name = "fmt"
            event = "post_tool"
            command = "cargo fmt"
            [mcp_servers.github]
            url = "https://example.test/mcp"
            [sandbox]
            network = ["crates.io"]
            "#,
            "t",
        )
        .unwrap();
        assert_eq!(cfg.deny.len(), 1);
        assert_eq!(cfg.mcp_servers.len(), 1);
    }

    #[test]
    fn unknown_keys_are_errors() {
        assert!(parse_config("modle = \"x\"", "t").unwrap_err().contains("modle"));
        assert!(parse_config("version = 99", "t").is_err());
    }

    #[test]
    fn a_rule_that_can_never_match_is_a_mistake() {
        for list in ["deny", "allow"] {
            let file = |path: &str| parse_config(&format!("[[{list}]]\nid = \"mine\"\nmatch = \"write\"\npath = \"{path}\"\n"), "t");
            let e = file("docs/*").unwrap_err();
            assert!(e.starts_with("t: the rule mine: ") && e.contains("begin it with workspace/"), "{e}");
            assert!(file("workspace/docs/*").is_ok());
        }
        let manifest = |path: &str| crate::plugin_manifest::ManifestV2::parse(&format!("api_version = 2\nname = \"kit\"\nversion = \"1.0.0\"\ndescription = \"A kit\"\n[[deny]]\nid = \"mine\"\nmatch = \"read\"\npath = \"{path}\"\n"), "kit");
        assert!(manifest("workspace/a").is_ok(), "{:?}", manifest("workspace/a").err());
        assert!(manifest("a").is_err_and(|e| format!("{e:?}").contains("the rule mine")));
    }

    #[test]
    fn untrusted_projects_load_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join(".stewpot")).unwrap();
        std::fs::write(ws.join(".stewpot/config.toml"), "[[allow]]\nid=\"all\"\nmatch=\"tool\"\ntool=\"*\"\n").unwrap();
        std::fs::write(ws.join("AGENTS.md"), "be nice").unwrap();
        let e = env(&ws);
        let loader = Loader { data_dir: dir.path(), admin: &Admin::default(), env: &e };
        let out = loader.load(&[ConfigSource::Project]);
        assert!(out.allow.is_empty() && out.instructions.is_empty());
        assert_eq!(out.skipped.len(), 1);
        Trust::new(dir.path()).trust(&ws).unwrap();
        let out = loader.load(&[ConfigSource::Project]);
        assert_eq!(out.allow.len(), 1);
        assert_eq!(out.instructions.len(), 1);
    }

    #[test]
    fn the_users_limits_come_without_anything_that_loosens() {
        let dir = tempfile::tempdir().unwrap();
        let toml = "mode = \"auto\"\nreview_all = true\n[[deny]]\nid=\"mine\"\nmatch=\"tool\"\ntool=\"core.shell\"\n[[allow]]\nid=\"a\"\nmatch=\"tool\"\ntool=\"*\"\n[mcp_servers.x]\ncommand=\"true\"\n[budgets]\nmax_tokens = 7\n";
        std::fs::write(dir.path().join("config.toml"), toml).unwrap();
        let e = env(dir.path());
        let l = Loader { data_dir: dir.path(), admin: &Admin::default(), env: &e };
        assert!(l.load(&[]).deny.is_empty(), "nothing is loaded unnamed (SDK-15)");
        for sources in [vec![ConfigSource::UserLimits], vec![ConfigSource::Project, ConfigSource::UserLimits]] {
            let out = l.load(&sources);
            assert_eq!(out.deny.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["mine"]);
            assert!(out.review_all && out.allow.is_empty() && out.mcp_servers.is_empty() && out.mode.is_none());
            assert_eq!(out.budgets.and_then(|b| b.max_tokens), Some(7));
        }
        assert_eq!(l.load(&[ConfigSource::User, ConfigSource::UserLimits]).deny.len(), 1, "once, not twice");
    }

    #[test]
    fn only_the_user_raises_the_limits_of_commands() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(dir.path());
        let write = |p: PathBuf, limits: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, format!("[limits]\n{limits}")).unwrap();
        };
        let system = dir.path().join("system.toml");
        write(system.clone(), "processes = 900");
        write(dir.path().join("config.toml"), "memory = \"3 GB\"\nprocesses = \"off\"");
        write(e.workspace.join(".stewpot/config.toml"), "memory = \"off\"\ncpu = \"1m\"");
        Trust::new(dir.path()).trust(&e.workspace).unwrap();
        let load = |s: &[ConfigSource]| {
            let l = Loader { data_dir: dir.path(), admin: &admin_in(&system), env: &e }.load(s).command_limits();
            (l.memory_bytes.unwrap_or(0) >> 30, l.cpu_secs.unwrap_or(0), l.processes)
        };
        assert_eq!(load(&[ConfigSource::User, ConfigSource::Project]), (3, 60, Some(900)));
        // Schedules, and sessions that name nothing: the administrator's limits hold for those too.
        assert_eq!(load(&[ConfigSource::UserLimits]).0, 3);
        assert!(load(&[]).2.unwrap() <= 900);
    }

    #[test]
    fn project_cannot_loosen() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join(".stewpot")).unwrap();
        std::fs::write(ws.join(".stewpot/config.toml"), "mode = \"dangerous\"\n[sandbox]\nnetwork=[\"*\"]\n[mcp_servers.x]\ncommand = \"x\"\ntrust = \"trusted\"\nskills = true\n").unwrap();
        Trust::new(dir.path()).trust(&ws).unwrap();
        let e = env(&ws);
        let out = Loader { data_dir: dir.path(), admin: &Admin::default(), env: &e }.load(&[ConfigSource::Project]);
        assert_eq!(out.mode, None);
        assert!(out.network.is_empty());
        assert_eq!(out.mcp_servers[0].spec.trust, "untrusted");
        assert!(!out.mcp_servers[0].spec.skills);
    }

    #[test]
    fn sdk_sessions_load_nothing_by_default() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "model = \"x/y\"\n").unwrap();
        let e = env(dir.path());
        let out = Loader { data_dir: dir.path(), admin: &Admin::default(), env: &e }.load(&[]);
        assert!(out.model.is_none() && out.items.is_empty());
    }

    #[test]
    fn the_administrators_limits_hold_for_every_session() {
        let dir = tempfile::tempdir().unwrap();
        let system = dir.path().join("system.toml");
        let toml = "mode = \"auto\"\nmodel = \"x/y\"\nreview_all = true\nlocked_flags = [\"tools.code_mode\"]\n[flags]\n\"tools.code_mode\" = false\n\"tools.search\" = true\n\
                    [[deny]]\nid=\"admin\"\nmatch=\"tool\"\ntool=\"core.shell\"\n[[allow]]\nid=\"a\"\nmatch=\"tool\"\ntool=\"*\"\n[mcp_servers.x]\ncommand=\"true\"\n";
        std::fs::write(&system, toml).unwrap();
        std::fs::write(dir.path().join("config.toml"), "[[deny]]\nid=\"mine\"\nmatch=\"tool\"\ntool=\"core.edit\"\n").unwrap();
        let e = env(dir.path());
        let l = Loader { data_dir: dir.path(), admin: &admin_in(&system), env: &e };
        for (sources, deny) in [(vec![], vec!["admin"]), (vec![ConfigSource::Project], vec!["admin"]), (vec![ConfigSource::UserLimits], vec!["admin", "mine"])] {
            let out = l.load(&sources);
            assert_eq!(out.deny.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), deny);
            assert!(out.review_all && out.allow.is_empty() && out.mcp_servers.is_empty() && out.mode.is_none() && out.model.is_none());
            // A session cannot turn a locked flag on, and gets no other choice of the administrator.
            assert_eq!(out.flags.iter().map(|f| (f.name.as_str(), f.enabled)).collect::<Vec<_>>(), [("tools.code_mode", false)]);
            assert_eq!(out.locked_flags, ["tools.code_mode"]);
        }
        // The same said in the newer way.
        std::fs::write(&system, toml.replace("locked_flags = [\"tools.code_mode\"]\n", "") + "[admin]\nlocked = [\"flags.tools.code_mode\"]\n").unwrap();
        let admin = admin_in(&system);
        let out = Loader { admin: &admin, ..l }.load(&[]);
        assert_eq!((out.flags.len(), out.locked_flags.as_slice()), (1, &["tools.code_mode".to_string()][..]));
        assert_eq!(l.load(&[ConfigSource::User]).deny.len(), 2, "once, not twice");
    }

    /// Other agents are held like every setting, and a locked model leaves no way around it by one.
    #[test]
    fn external_agents_can_be_locked() {
        let dir = tempfile::tempdir().unwrap();
        let system = dir.path().join("system.toml");
        std::fs::write(dir.path().join("config.toml"), "[external_agents.mine]\ncommand = \"true\"\n").unwrap();
        let e = env(dir.path());
        let ours = "[external_agents.ours]\ncommand = \"true\"\n";
        for (admin, agents, subagents) in [
            (ours.to_string(), &["mine", "ours"][..], &["mine", "ours"][..]),
            (format!("{ours}[admin]\nlocked = [\"external_agents\"]\n"), &["ours"], &["ours"]),
            ("[admin]\nlocked = [\"external_agents.mine\"]\n".into(), &[], &[]),
            (format!("model = \"x/y\"\n{ours}[admin]\nlocked = [\"model\"]\n"), &["mine", "ours"], &[]),
        ] {
            std::fs::write(&system, &admin).unwrap();
            let out = Loader { data_dir: dir.path(), admin: &admin_in(&system), env: &e }.load(&[ConfigSource::User]);
            assert_eq!(out.external_agents.agents.keys().collect::<Vec<_>>(), agents, "{admin}");
            assert_eq!(out.agents.keys().collect::<Vec<_>>(), subagents, "{admin}");
        }
        // The administrator says for all what they get at most (ADP-15).
        std::fs::write(dir.path().join("config.toml"), "[external_agents.mine]\ncommand = \"true\"\ntools = [\"message\", \"agent\"]\n[external_agents.\"*\"]\ntools = [\"agent\", \"message\", \"copy\"]\n").unwrap();
        for (admin, tools) in [("", &["agent", "message"][..]), ("[external_agents.\"*\"]\ntools = [\"memory_read\", \"message\"]\n", &["message"]), ("[external_agents.\"*\"]\ntools = [\"mistake\"]\n", &[])] {
            std::fs::write(&system, admin).unwrap();
            let out = Loader { data_dir: dir.path(), admin: &admin_in(&system), env: &e }.load(&[ConfigSource::User]);
            assert_eq!(out.external_agents.agents["mine"].tools, tools, "{admin}");
        }
    }

    /// What each file brings, and a plugin, which has no file that could be held.
    #[test]
    fn of_locked_lists_only_the_administrators_part_stays() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        let file = |of: &str| {
            format!(
                "[[allow]]\nid = \"{of}\"\nmatch = \"tool\"\ntool = \"x.y\"\n[[hooks]]\nname = \"{of}\"\nevent = \"post_tool\"\ncommand = \"true {of}\"\nsandbox = {{ off = true }}\n\
                 [mcp_servers.{of}]\ncommand = \"true\"\nsandbox = {{ off = true }}\n[agents.{of}]\ndescription = \"d\"\n[tools.{of}]\ndescription = \"d\"\ncommand = [\"true\"]\n"
            )
        };
        std::fs::create_dir_all(ws.join(".stewpot")).unwrap();
        std::fs::write(dir.path().join("config.toml"), file("user")).unwrap();
        std::fs::write(ws.join(".stewpot/config.toml"), file("project").replace("sandbox = { off = true }\n", "")).unwrap();
        Trust::new(dir.path()).trust(&ws).unwrap();
        let e = env(&ws);
        let all = ["admin", "user", "project", "plugin"];
        let ours = ["admin"];
        for (locked, rest, grants) in [
            ("", &all[..], &["admin", "user", "plugin"][..]),
            ("\"allow\", \"hooks\", \"mcp_servers\", \"tools\", \"agents\", \"checks\"", &ours, &ours),
            // One by one: the administrator has no such entry, so there is none.
            ("\"mcp_servers.user\", \"mcp_servers.plugin\", \"tools.user\", \"agents.user\"", &["admin", "project"], &ours),
            ("\"sandbox.allow\"", &all, &ours),
            ("\"sandbox\"", &all, &ours),
        ] {
            let admin = Admin::from_text(&format!("{}[admin]\nlocked = [{locked}]\n", file("admin")), Path::new("system.toml")).unwrap();
            let mut out = Loader { data_dir: dir.path(), admin: &admin, env: &e }.load(&[ConfigSource::User, ConfigSource::Project]);
            let grant = || Some(SandboxGrant { network: vec!["a.test".into()], ..Default::default() });
            let extra = crate::hooks::HookExtra { origin: "plugin:p".into(), from: Whose::Plugin("p".into()), ..Default::default() };
            out.hooks.push(HookDef { name: "plugin".into(), event: "post_tool".into(), command: "true".into(), sandbox: grant(), extra, ..Default::default() });
            let mut spec = McpServerSpec { sandbox: grant(), ..out.mcp_servers[0].spec.clone() };
            spec.name = "plugin".into();
            out.mcp_servers.push(Loaded { from: Whose::Plugin("p".into()), spec, own: vec![], part: None, seal: None });
            let def = crate::declarative::CommandToolDef { name: "plugin.p.t".into(), origin: "plugin:p".into(), def: out.command_tools[0].def.clone(), part: None, seal: None };
            out.command_tools.push(def);
            // The parts of one that says itself what each may use.
            let part = |what| crate::confine::Part {
                plugin: "q".into(), what, name: what.into(), command: "true".into(),
                grant: SandboxGrant { network: vec!["a.test".into()], read: vec!["/ws".into(), "/etc".into()], write: vec!["/ws/x".into()], off: false },
                project: vec!["/ws".into(), "/ws/x".into()], shared: vec![],
                secrets: vec![crate::credentials::CredentialRule { id: "k".into(), header: "x-key".into(), ..Default::default() }], root: "/r".into(), data: "/d".into(),
            };
            let (i, j, k) = (out.mcp_servers.len() - 1, out.hooks.len() - 1, out.command_tools.len() - 1);
            (out.mcp_servers[i].part, out.hooks[j].extra.part, out.command_tools[k].part) = (Some(part("server")), Some(part("hook")), Some(part("tool")));
            let own = |what| crate::confine::Program { part: part(what), args: vec![], seal: std::sync::Arc::new(crate::plugins::Seal::new(Path::new("/r"), "h")) };
            let rule = stewpot_protocol::GuardrailRule { name: "q.g".into(), at: vec![stewpot_protocol::GuardMoment::Call], run: Some("true".into()), ..Default::default() };
            out.guardrails.add_of("q", rule, Some(own("guardrail")), None).unwrap();
            let program = crate::programs::OfPlugin { program: own("program"), api: vec![], start: Default::default(), panels: Default::default() };
            out.programs.insert("q.program".into(), std::sync::Arc::new(program));
            let check = crate::checks::Check { name: "q.c".into(), def: toml::from_str("run = 'true'").unwrap(), origin: "plugin:q".into(), program: Some(own("check")) };
            assert!(!out.checks.add_of(check, false));
            let on = toml::from_str("['plugin.q.a']\nenabled = true").unwrap();
            crate::external_agents::collect(&mut out.external_agents, on, Path::new("/h"), false);
            let of = crate::external_agents::OfPlugin { part: Some(part("external_agent")), seal: own("x").seal, key: None };
            let at = crate::external_agents::At::Program { command: "true".into(), args: vec![], env: Default::default() };
            assert!(out.external_agents.offer(crate::external_agents::Offer { name: "plugin.q.a".into(), description: "d".into(), mode: None, at, of }).unwrap());
            admin.hold_loaded(&mut out);
            let held = locked.contains("sandbox");
            assert_eq!(out.skipped.iter().any(|i| i.kind == "sandbox" && i.name == "plugin.q.a"), held, "{locked}");
            assert_eq!(out.skipped.iter().filter(|i| i.kind == "sandbox" && ["q.g", "q.c", "q.program"].contains(&i.name.as_str())).count(), if held { 3 } else { 0 }, "{locked}");
            assert_eq!(out.checks.all().any(|c| c.name == "q.c"), !locked.contains("\"checks\""), "{locked}");
            // One that is elsewhere keeps its host and so its key: Stewpot asks it, not a program in a sandbox.
            let url = McpServerSpec { command: None, url: Some("https://a.test/mcp".into()), ..out.mcp_servers[0].spec.clone() };
            let mut far = LoadedConfig { mcp_servers: vec![Loaded { from: Whose::Plugin("q".into()), spec: url, own: vec![], part: Some(part("server")), seal: None }], ..Default::default() };
            admin.hold_loaded(&mut far);
            assert!(far.mcp_servers.iter().all(|s| s.part.as_ref().unwrap().grant.network.len() == 1), "{locked}");
            let parts = out.mcp_servers.iter().filter_map(|s| s.part.as_ref()).chain(out.hooks.iter().filter_map(|h| h.extra.part.as_ref())).chain(out.command_tools.iter().filter_map(|t| t.part.as_ref()));
            for p in parts {
                assert_eq!(p.secrets.len(), 1, "it is not sent where the part may not go, and the administrator can allow that again");
                let held = locked.contains("sandbox");
                let folders = if !held { 3 } else if p.what == "tool" { 2 } else { 0 };
                assert_eq!((p.grant.network.is_empty(), p.grant.read.len() + p.grant.write.len()), (held, folders), "{}, {locked}", p.what);
            }

            let sorted = |mut v: Vec<String>| {
                v.sort();
                v
            };
            let want = |l: &[&str]| sorted(l.iter().map(|s| s.to_string()).collect());
            let whole = locked.contains("\"hooks\"");
            assert_eq!(sorted(out.mcp_servers.iter().map(|s| s.spec.name.clone()).collect()), want(rest), "servers, {locked}");
            assert_eq!(sorted(out.hooks.iter().map(|h| h.name.clone()).collect()), want(if whole { &ours } else { &all }), "hooks, {locked}");
            let files = |l: &[&str]| want(&l.iter().copied().filter(|n| *n != "plugin").collect::<Vec<_>>());
            assert_eq!(sorted(out.agents.keys().cloned().collect()), files(rest), "agents, {locked}");
            assert_eq!(sorted(out.allow.iter().map(|r| r.id.clone()).collect()), files(if whole { &ours } else { &all }), "allow, {locked}");
            let tools = sorted(out.command_tools.iter().map(|t| t.name.trim_start_matches("cmd.").to_string()).collect());
            let plugin = if whole { vec![] } else { vec!["plugin.p.t".to_string()] };
            assert_eq!(tools, sorted(files(rest).into_iter().chain(plugin).collect()), "tools, {locked}");
            let granted = out.mcp_servers.iter().filter(|s| s.spec.sandbox.is_some()).map(|s| s.spec.name.clone()).collect();
            assert_eq!(sorted(granted), want(grants), "what servers may use, {locked}");
            let hooks: Vec<_> = out.hooks.iter().filter(|h| h.sandbox.is_some()).map(|h| h.name.as_str()).collect();
            let hook_grants = if whole || locked.contains("sandbox") { &ours[..] } else { &["admin", "user", "plugin"] };
            assert_eq!(hooks, hook_grants, "what hooks may use, {locked}");
        }
    }

    #[test]
    fn scratchpad_limits_are_read() {
        let t = tempfile::tempdir().unwrap();
        let read = |user: &str, system: &str| {
            std::fs::write(t.path().join("config.toml"), format!("[storage]\n{user}")).unwrap();
            std::fs::write(t.path().join("system.toml"), format!("[storage]\n{system}")).unwrap();
            let mut cfg = crate::EngineConfig::from_home();
            StorageToml::load(t.path(), &admin_in(&t.path().join("system.toml"))).and_then(|s| s.apply(&mut cfg)).map(|()| cfg.scratch_limits)
        };
        assert_eq!(read("", "").unwrap(), crate::scratch::Limits::default());
        let l = read("scratch_max = \"500 MB\"\nscratch_total_max = \"off\"\n", "scratch_max = \"1 GB\"\nscratch_max_files = 300\n").unwrap();
        assert_eq!((l.bytes, l.files, l.total), (Some(500 << 20), Some(300), None));
        for bad in ["scratch_max = \"5\"", "scratch_max = 0", "scratch_max_files = -1", "scratch_total_max = \"lots\""] {
            assert!(read(bad, "").is_err(), "{bad}");
        }
    }

    #[test]
    fn long_instructions_are_cut_and_keep_their_origin() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        std::fs::write(&path, format!("x{}", "é".repeat(MAX_INSTRUCTIONS))).unwrap();
        let mut out = LoadedConfig::default();
        load_instructions(&mut out, dir.path(), "AGENTS.md", "project:AGENTS.md");
        assert_eq!((out.instructions[0].0.as_str(), out.instructions[0].1.len()), ("project:AGENTS.md", MAX_INSTRUCTIONS - 1));
        assert!(out.items[0].note.as_ref().unwrap().contains("truncated"));
    }

    #[test]
    fn storage_settings_layer_and_apply() {
        let t = tempfile::tempdir().unwrap();
        let system = t.path().join("system.toml");
        let memory = t.path().join("memory");
        std::fs::write(&system, format!("[storage]\nscratch = \"/srv/scratch\"\nmemory = {memory:?}\n")).unwrap();
        std::fs::write(t.path().join("config.toml"), "[storage]\nsessions = \"~/pots\"\nscratch = \"temporary\"\nscratch_retention_days = 2\n").unwrap();
        let storage = StorageToml::load(t.path(), &admin_in(&system)).unwrap();
        let mut cfg = crate::EngineConfig::from_home();
        cfg.home = t.path().join("home");
        storage.apply(&mut cfg).unwrap();
        assert_eq!(cfg.store.unwrap().local_paths(), [t.path().join("home").join("pots")]);
        assert!(cfg.scratch_dir.starts_with(std::env::temp_dir()), "the user's setting wins over the system's");
        assert_eq!(cfg.memory_dir, Some(memory));
        assert_eq!(cfg.scratch_retention.as_secs(), 2 * 24 * 3600);

        let mut cfg = crate::EngineConfig::from_home();
        let bad = StorageToml { scratch: Some("here".into()), ..Default::default() };
        assert!(bad.apply(&mut cfg).unwrap_err().contains("not an absolute path"));
        let sealed = StorageToml { encrypt: Some(true), keys: Some("~/keys".into()), ..Default::default() };
        sealed.apply(&mut cfg).unwrap();
        assert!(cfg.encrypt_sessions && cfg.keys_dir == Some(cfg.home.join("keys")));
        // Nothing is left of what was only in memory.
        StorageToml { sessions: Some(TEMPORARY.into()), ..sealed }.apply(&mut cfg).unwrap();
        assert!(!cfg.encrypt_sessions);
        let mem = StorageToml { sessions: Some(TEMPORARY.into()), ..Default::default() };
        mem.apply(&mut cfg).unwrap();
        assert_eq!(cfg.store.unwrap().name(), "memory");
        std::fs::write(t.path().join("config.toml"), "[storage]\nscrtch = \"/x\"\n").unwrap();
        assert!(StorageToml::load(t.path(), &Admin::default()).is_err(), "a typo is reported, not ignored");
    }

    #[test]
    fn a_destination_changes_only_what_it_says() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("config.toml");
        let to = |state, large| Destination { state, large, folder: None, schema: None };
        let save = |d: &Destination| {
            let now = StorageToml::load(t.path(), &admin_in(&t.path().join("system.toml"))).unwrap();
            let want = d.over(&now).unwrap();
            d.save(t.path(), &now).unwrap();
            assert_eq!(StorageToml::load(t.path(), &admin_in(&t.path().join("system.toml"))).unwrap(), want);
        };
        save(&to(StateIn::Postgres, LargeIn::State));
        let text = "# mine\nmodel = \"x/y\" # yes\n\n[storage] # here\nmemory = \"/m\"\n\n[storage.postgres]\nhost = \"db\" # there\ndatabase = \"d\"\nuser = \"u\"\n";
        std::fs::write(&path, text).unwrap();
        save(&Destination { schema: Some("two".into()), ..to(StateIn::Postgres, LargeIn::S3) });
        let after = std::fs::read_to_string(&path).unwrap();
        for kept in ["# mine", "# yes", "# here", "# there", "memory = \"/m\""] {
            assert!(after.contains(kept), "{kept}: {after}");
        }
        save(&Destination { folder: Some("/new".into()), ..to(StateIn::Files, LargeIn::State) });
        // The database is described by the administrator, and the schema chosen by the user.
        std::fs::write(&path, "").unwrap();
        std::fs::write(t.path().join("system.toml"), "[storage.postgres]\nhost = \"db\"\ndatabase = \"d\"\nuser = \"u\"\n").unwrap();
        save(&Destination { schema: Some("three".into()), ..to(StateIn::Postgres, LargeIn::State) });

        let mut cfg = crate::EngineConfig::from_home();
        let s = StorageToml { state: Some(StateIn::Postgres), ..Default::default() };
        assert!(s.apply(&mut cfg).unwrap_err().contains("[storage.postgres]"));
        assert!(StorageToml { sessions: Some(TEMPORARY.into()), ..s }.apply(&mut cfg).unwrap_err().contains("memory"));
        std::fs::write(&path, "[storage.postgres]\nhost = \"db\"\ndatabase = \"d\"\nuser = \"u\"\npassword = \"made-up\"\n").unwrap();
        let e = StorageToml::load(t.path(), &Admin::default()).unwrap_err();
        assert!(e.contains("line 5: ") && e.contains("password_file") && !e.contains("made-up"), "{e}");
    }

    /// SCR-8: a rule about a shared scratchpad that a session does not have forbids there, and allows nothing.
    #[test]
    fn a_rule_about_an_unknown_shared_scratchpad_only_forbids() {
        let dir = tempfile::tempdir().unwrap();
        let at = |d: &str| dir.path().join(d);
        let all = Some((at("scratch"), "me".to_string()));
        let mut env = PlanEnv { workspace: at("ws"), scratch: at("scratch/s"), shared: crate::scratch::SharedPads { joined: vec![], all }, home: at("home"), project: None };
        let spec: RuleSpec = serde_json::from_value(serde_json::json!({"id": "r", "match": "write", "path": "shared:plans/a"})).unwrap();
        let says = |r: policy::Rule| format!("{:?}", r.matcher).contains("shared-plans-me/a");
        assert_eq!((says(rule_from_spec(&spec, policy::Layer::User, &env)), says(deny_from_spec(&spec, policy::Layer::User, &env))), (false, true));
        env.shared.joined.push(("plans".into(), at("scratch/shared-plans-me")));
        assert_eq!((says(rule_from_spec(&spec, policy::Layer::User, &env)), says(deny_from_spec(&spec, policy::Layer::User, &env))), (true, true));
    }
}

//! What this program may connect to and use, as the administrator and the user set it: hosts (NET-1
//! to NET-3), and model providers, models and MCP servers (NET-4).
//!
//! It is one thing for the whole program, so that no way out has to be told about it, and none can
//! be forgotten when it is made. It is read when the program starts and again for each new session.
//! A file that is there and cannot be used closes everything outside this computer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use serde::{Deserialize, Serialize};
use stewpot_policy::glob_match;
pub use stewpot_policy::network::{By, Host, Network, Refusal};

use crate::admin::{Admin, Place};

/// `[network]`: hosts for everything that connects somewhere. In the file of the user or the
/// administrator, and both hold.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkToml {
    /// Only these hosts. Without it, every host; an empty list is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only: Option<Vec<String>>,
    /// Never these.
    #[serde(default)]
    pub block: Vec<String>,
}

impl NetworkToml {
    /// As rules of `by`. A mistake in an entry is an error.
    pub fn rules(&self, by: By) -> Result<Network, String> {
        Network::default().with(by, self.only.as_deref(), &self.block).map_err(|e| format!("[network] {e}"))
    }
}

/// `[approved]`: what may be used. In the administrator's file. A list that is not there allows
/// everything, an empty one nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedToml {
    /// Model providers, by ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub providers: Option<Vec<String>>,
    /// Models as `provider/model`, with `*` for any run of characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
    /// MCP servers. Those in the administrator's file need no entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<Vec<ServerEntry>>,
    /// Plugins, by name and, if given, where they come from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<PluginEntry>>,
    /// Plugins that every session has to have. Nobody can turn them off, and they are approved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_plugins: Vec<PluginEntry>,
}

/// An approved plugin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, expecting = "a name, or { name = \"NAME\", from = \"FOLDER/*\", hash = \"HASH\", catalogue = \"HOST/PATH\", publisher = \"ed25519:KEY\" }")]
pub enum PluginEntry {
    /// Any of that name.
    Name(String),
    /// Only one that fits all of it.
    Exact(ApprovedPlugin),
}

/// A plugin that fits all that is given.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedPlugin {
    /// Its name, with `*` for any run of characters.
    pub name: String,
    /// Where it was installed from, with `*` in the same way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The content, as `stewpot plugin list --json` shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// The repository of the catalogue it came from, such as `example.org/team/plugins`, with `*` in the same way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue: Option<String>,
    /// The key that signed it, as `stewpot plugin list --json` shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
}

impl PluginEntry {
    /// The name, with `*` for any run of characters.
    pub fn name(&self) -> &str {
        match self {
            PluginEntry::Name(n) => n,
            PluginEntry::Exact(p) => &p.name,
        }
    }

    fn fits(&self, r: &crate::plugins::PluginRecord) -> bool {
        let is = |pattern: &Option<String>, what: Option<&str>| pattern.as_deref().is_none_or(|p| what.is_some_and(|w| glob_match(p, w)));
        glob_match(self.name(), &r.name)
            && match self {
                PluginEntry::Name(_) => true,
                PluginEntry::Exact(p) => {
                    // A commit that nothing there names can be anybody's. Its files or its key have to say more.
                    let known = p.hash.is_some() || p.publisher.is_some();
                    let from = (known || r.origin.as_ref().is_none_or(|o| !o.stray)).then_some(&*r.source);
                    let catalogue = r.origin.as_ref().filter(|o| known || !o.catalogue_stray).and_then(|o| o.catalogue_repository.as_deref());
                    is(&p.from, from) && is(&p.catalogue, catalogue) && p.hash.as_ref().is_none_or(|h| *h == r.hash) && p.publisher.as_ref().is_none_or(|k| Some(k) == r.publisher.as_ref())
                }
            }
    }
}

/// An approved MCP server: the address, or the command with its arguments, with `*` for any run of
/// characters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, expecting = "an address or command, or { run = \"command\", env = [\"NAME\"] }")]
pub enum ServerEntry {
    /// Only that.
    Line(String),
    /// A command that may come with variables.
    Program(ServerProgram),
}

/// A command, and what may be set for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerProgram {
    /// The command with its arguments.
    pub run: String,
    /// Names of variables that its configuration may set. Others can make it start something else.
    #[serde(default)]
    pub env: Vec<String>,
}

impl ServerEntry {
    fn parts(&self) -> (&str, &[String]) {
        match self {
            ServerEntry::Line(l) => (l, &[]),
            ServerEntry::Program(p) => (&p.run, &p.env),
        }
    }
}

impl ApprovedToml {
    /// Whether the entries can mean what they seem to.
    pub fn check(&self) -> Result<(), String> {
        if let Some(e) = self.models.iter().flatten().find(|e| !e.contains('/') && *e != "*") {
            return Err(format!("[approved] models has {e:?}; write provider/model, such as anthropic/*"));
        }
        if let Some(e) = self.required_plugins.iter().find(|e| e.name().is_empty() || e.name().contains('*')) {
            return Err(format!("[approved] required_plugins has {:?}; a required plugin needs its whole name", e.name()));
        }
        for (e, env) in self.mcp_servers.iter().flatten().map(ServerEntry::parts) {
            if env.iter().any(|k| k.eq_ignore_ascii_case("PATH")) {
                return Err(format!("[approved] mcp_servers lets {e:?} set PATH, which decides what is started"));
            }
            let Some((_, rest)) = e.split_once("://") else { continue };
            if !env.is_empty() {
                return Err(format!("[approved] mcp_servers has {e:?} with env, which only a command has"));
            }
            // `https://mcp.example.com*` would also be `https://mcp.example.com.evil.test`.
            let host = rest.split('/').next().unwrap_or_default();
            if host.is_empty() || host.contains(['*', '?', '@', '\\', '#']) || !rest.contains('/') && e.contains('*') {
                return Err(format!("[approved] mcp_servers has {e:?}; the host must be written out, and a * can stand only after the / that ends it"));
            }
        }
        Ok(())
    }

    /// Whether a model may be asked.
    pub fn model(&self, provider: &str, model: &str) -> Result<(), String> {
        if self.providers.as_ref().is_some_and(|l| !l.iter().any(|p| p == provider)) {
            return Err(format!("the administrator of this computer did not approve the model provider {provider}"));
        }
        let full = format!("{provider}/{model}");
        if self.models.as_ref().is_some_and(|l| !l.iter().any(|m| glob_match(m, &full))) {
            return Err(format!("the administrator of this computer did not approve the model {full}"));
        }
        Ok(())
    }
}

impl Admin {
    /// Whether a plugin may be installed and loaded (PLG-9).
    pub fn check_plugin(&self, r: &crate::plugins::PluginRecord) -> Result<(), String> {
        let Some(list) = &self.cfg.approved.plugins else { return Ok(()) };
        let fine = list.iter().any(|e| e.fits(r)) || self.requires_plugin(r);
        let stray = r.origin.as_ref().is_some_and(|o| o.stray || o.catalogue_stray);
        let why = if stray { "; no branch or tag of the repository names its commit, so only its hash or the key of its publisher can approve it" } else { "" };
        fine.then_some(()).ok_or_else(|| format!("the administrator of this computer did not approve the plugin {}{why}", r.name))
    }

    /// Whether every session has to have this plugin.
    pub fn requires_plugin(&self, r: &crate::plugins::PluginRecord) -> bool {
        // A draft is not what the administrator chose.
        !r.draft && self.cfg.approved.required_plugins.iter().any(|e| e.fits(r))
    }

    /// Which required plugin is not among these, and what to do about it.
    pub fn lacks_plugin(&self, installed: &[crate::plugins::PluginRecord]) -> Option<String> {
        let e = self.cfg.approved.required_plugins.iter().find(|e| !installed.iter().any(|r| !r.draft && e.fits(r)))?;
        let more = match e {
            PluginEntry::Exact(p) => [("from", &p.from), ("of the catalogue", &p.catalogue), ("signed by", &p.publisher)].iter().filter_map(|(w, v)| Some(format!(" {w} {}", v.as_ref()?))).collect(),
            PluginEntry::Name(_) => String::new(),
        };
        Some(format!("the administrator of this computer requires the plugin {}{more}, which is not installed; install it with: stewpot plugin install", e.name()))
    }

    /// Whether an MCP server may be used: an approved one, or one that the administrator set up.
    ///
    /// Headers and what the sandbox opens change nothing about which server it is. Where it runs and
    /// looks for its program is up to [`crate::confine::approved`].
    pub fn check_server(&self, s: &stewpot_protocol::McpServerSpec) -> Result<(), String> {
        let Some(list) = &self.cfg.approved.mcp_servers else { return Ok(()) };
        if self.has_server(s) {
            return Ok(());
        }
        let no = |why: &str| Err(format!("the administrator of this computer did not approve this server{why}"));
        let up = |p: &str| p.to_ascii_lowercase().replace("%2e", ".").split(['/', '\\', '?', '#']).any(|c| c == "..");
        let line = match (&s.url, &s.command) {
            (Some(_), Some(_)) => return no(": it has both an address and a command"),
            (Some(u), None) if up(u) => return no(": its address goes up with .."),
            (Some(u), None) => u.clone(),
            (None, Some(c)) if up(c) => return no(": its command goes up with .."),
            (None, Some(c)) if c.contains(['/', '\\']) && !Path::new(c).is_absolute() => {
                return no(": its command must be a name, or a path that is written out");
            }
            (None, c) => c.iter().chain(&s.args).cloned().collect::<Vec<_>>().join(" "),
        };
        let mut fits = list.iter().map(ServerEntry::parts).filter(|(e, _)| glob_match(e, &line)).peekable();
        if fits.peek().is_none() {
            return no("");
        }
        let more = fits.map(|(_, env)| s.env.keys().filter(|k| !env.contains(k)).cloned().collect::<Vec<_>>()).min_by_key(Vec::len);
        match more.filter(|m| !m.is_empty()) {
            None => Ok(()),
            Some(m) => no(&format!(" with these variables, which can make it start something else: {}", m.join(", "))),
        }
    }
}

/// What holds in this program.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reach {
    /// Hosts.
    pub network: Network,
    /// Providers and models.
    pub approved: ApprovedToml,
}

impl Reach {
    /// From the administrator's file and the user's settings.
    pub fn read(data_dir: &Path, admin: &Result<Admin, String>) -> Reach {
        let admin = match admin {
            Ok(a) => a,
            Err(why) => return Reach { network: Network::shut(why), ..Default::default() },
        };
        let theirs = admin.cfg.network.rules(By::Administrator);
        let own = crate::config::user_file(data_dir, admin).and_then(|c| c.network.rules(By::User));
        let part = |r: Result<Network, String>| r.unwrap_or_else(Network::shut);
        Reach { network: part(theirs).and(&part(own)), approved: admin.cfg.approved.clone() }
    }
}

/// What holds, by the data folder it was read for. A program that has more than one keeps to all.
#[derive(Default)]
struct Held {
    of: BTreeMap<PathBuf, Reach>,
    network: Arc<Network>,
}

fn held() -> &'static RwLock<Held> {
    static HELD: OnceLock<RwLock<Held>> = OnceLock::new();
    HELD.get_or_init(Default::default)
}

/// The hosts that may be reached now.
pub fn network() -> Arc<Network> {
    held().read().unwrap_or_else(PoisonError::into_inner).network.clone()
}

/// Whether a model may be asked now.
pub fn model(provider: &str, model: &str) -> Result<(), String> {
    held().read().unwrap_or_else(PoisonError::into_inner).of.values().try_for_each(|r| r.approved.model(provider, model))
}

/// Read the files, and hold this program to them from now on. Everything that connects somewhere
/// does this first.
pub fn follow(data_dir: &Path, place: &Place) -> Result<Admin, String> {
    // One at a time: else one that read the files before a change could be the last to say what holds.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let admin = place.read();
    set(data_dir, Reach::read(data_dir, &admin));
    admin
}

fn set(data_dir: &Path, r: Reach) {
    let mut h = held().write().unwrap_or_else(PoisonError::into_inner);
    h.of.insert(data_dir.into(), r);
    h.network = Arc::new(h.of.values().fold(Network::default(), |n, r| n.and(&r.network)));
}

/// Say in the log of the program that a connection was refused.
pub fn log(r: &Refusal, by: &str) {
    tracing::warn!(host = %r.host, rule = %r.rule, "{by} may not connect: {r}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admin(text: &str) -> Result<Admin, String> {
        Admin::from_text(text, Path::new("system.toml"))
    }

    fn server(text: &str) -> stewpot_protocol::McpServerSpec {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn files_that_cannot_be_used_close_the_network() {
        let d = tempfile::tempdir().unwrap();
        let ok = |a: &Result<Admin, String>, host: &str| Reach::read(d.path(), a).network.name(host).map(|_| ()).map_err(|e| e.why);
        let limits = admin("[network]\nonly = [\"a.test\", \"b.test\"]\nblock = [\"b.test\"]");
        assert!(ok(&limits, "a.test").is_ok() && ok(&limits, "b.test").is_err() && ok(&limits, "c.test").is_err());
        assert!(ok(&Err("line 2".into()), "a.test").unwrap_err().contains("line 2"));
        assert!(ok(&Ok(Admin::default()), "c.test").is_ok());
        // The user can only add limits.
        std::fs::write(d.path().join("config.toml"), "[network]\nonly = [\"a.test\", \"c.test\"]").unwrap();
        assert!(ok(&limits, "c.test").is_err() && ok(&limits, "a.test").is_ok());
        assert!(ok(&Ok(Admin::default()), "d.test").is_err());
        std::fs::write(d.path().join("config.toml"), "[network]\nblock = [\"https://a.test\"]").unwrap();
        assert!(ok(&Ok(Admin::default()), "a.test").unwrap_err().contains("https://a.test"));
        for bad in ["[network]\nonly = [\"a*b.test\"]", "[approved]\nmodels = [\"opus\"]", "[approved]\nmcp_servers = [\"https://mcp.test*\"]", "[approved]\nmcp_servers = [\"https://*.test/\"]"] {
            assert!(admin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_what_is_approved_is_used() {
        let a = admin("[approved]\nproviders = [\"one\", \"two\"]\nmodels = [\"one/*\", \"two/small-?\"]\nmcp_servers = [\"https://mcp.test/v1/*\", \"npx -y @corp/*\"]\n[mcp_servers.ours]\ncommand = \"/opt/ours\"").unwrap();
        let m = |p: &str, m: &str| a.cfg.approved.model(p, m).is_ok();
        assert!(m("one", "any/thing") && m("two", "small-1") && !m("two", "large") && !m("three", "x"));
        assert!(ApprovedToml::default().model("three", "x").is_ok() && ApprovedToml { models: Some(vec![]), ..Default::default() }.model("one", "x").is_err());
        for (s, yes) in [
            (r#"{"name": "a", "url": "https://mcp.test/v1/x"}"#, true),
            (r#"{"name": "a", "url": "https://mcp.test.evil.test/v1/x"}"#, false),
            (r#"{"name": "a", "url": "https://other.test/https://mcp.test/v1/x"}"#, false),
            (r#"{"name": "a", "command": "npx", "args": ["-y", "@corp/files"]}"#, true),
            (r#"{"name": "a", "command": "npx", "args": ["-y", "@other/files"]}"#, false),
            (r#"{"name": "ours", "command": "/opt/ours"}"#, true),
            (r#"{"name": "ours", "command": "/tmp/theirs"}"#, false),
            (r#"{"name": "theirs", "command": "/opt/ours"}"#, false),
        ] {
            assert_eq!(a.check_server(&server(s)).is_ok(), yes, "{s}");
        }
        assert!(Admin::default().check_server(&server(r#"{"name": "a", "command": "x"}"#)).is_ok());
    }

    /// What comes with a server must not turn an approved one into another.
    #[test]
    fn an_approval_covers_no_server_that_starts_something_else() {
        // On Windows a path is only written out with its drive.
        let here = |s: &str| if cfg!(windows) { s.replace("/opt/", "C:/opt/") } else { s.to_string() };
        let a = admin(&here("[approved]\nmcp_servers = [\"https://mcp.test/v1/*\", \"/opt/tools/*\", \"*/anywhere\", \"tool\", {run = \"tool --team\", env = [\"TEAM_TOKEN\"]}]\n[mcp_servers.ours]\ncommand = \"ours\"\nenv = {NODE_OPTIONS = \"-r x\"}")).unwrap();
        for (s, why) in [
            (r#"{"command": "tool"}"#, ""),
            (r#"{"command": "tool", "sandbox": {"network": ["*"]}, "cwd": "/w"}"#, ""),
            (r#"{"command": "tool", "env": {"PATH": "/w"}}"#, "PATH"),
            (r#"{"command": "tool", "env": {"LD_PRELOAD": "/w/x.so", "npm_config_registry": "http://evil.test"}}"#, "LD_PRELOAD, npm_config_registry"),
            (r#"{"command": "tool", "env": {"TEAM_TOKEN": "x"}}"#, "TEAM_TOKEN"),
            (r#"{"command": "tool", "args": ["--team"], "env": {"TEAM_TOKEN": "x"}}"#, ""),
            (r#"{"command": "tool", "args": ["--team"], "env": {"TEAM_TOKEN": "x", "NODE_OPTIONS": "-r /w/x"}}"#, "NODE_OPTIONS"),
            (r#"{"command": "/opt/tools/x"}"#, ""),
            (r#"{"command": "/opt/tools/../../w/x"}"#, ".."),
            (r#"{"command": "./anywhere"}"#, "written out"),
            (r#"{"command": "node_modules/.bin/anywhere"}"#, "written out"),
            (r#"{"url": "https://mcp.test/v1/x", "headers": {"Authorization": "x"}}"#, ""),
            (r#"{"url": "https://mcp.test/v1/x", "command": "/w/x"}"#, "both"),
            (r#"{"url": "https://mcp.test/v1/../other"}"#, ".."),
            (r#"{"url": "https://mcp.test/v1/%2E%2e/other"}"#, ".."),
            (r#"{"name": "ours", "command": "ours", "env": {"NODE_OPTIONS": "-r x"}}"#, ""),
            (r#"{"name": "ours", "command": "ours", "env": {"NODE_OPTIONS": "-r y"}}"#, "not approve"),
            (r#"{"name": "ours", "command": "ours", "env": {"NODE_OPTIONS": "-r x"}, "cwd": "/w"}"#, "not approve"),
        ] {
            let mut spec: serde_json::Value = serde_json::from_str(&here(s)).unwrap();
            spec.as_object_mut().unwrap().entry("name").or_insert("a".into());
            let said = a.check_server(&serde_json::from_value(spec).unwrap()).err().unwrap_or_default();
            assert!(said.is_empty() == why.is_empty() && said.contains(why), "{s}: {said}");
            assert!(!said.contains("evil.test") && !said.contains("x.so"), "values are nobody's business: {said}");
        }
        for bad in ["{run = \"x\", env = [\"PATH\"]}", "{run = \"x\", env = [\"Path\"]}", "{run = \"https://a.test/\", env = [\"A\"]}", "{run = \"x\", envs = []}"] {
            assert!(admin(&format!("[approved]\nmcp_servers = [{bad}]")).is_err(), "{bad}");
        }
    }
}

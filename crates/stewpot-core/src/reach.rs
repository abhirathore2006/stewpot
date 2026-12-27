//! What this program may connect to and use, as the administrator and the user set it: hosts (NET-1
//! to NET-3), and model providers, models and MCP servers (NET-4).
//!
//! It is one thing for the whole program, so that no way out has to be told about it, and none can
//! be forgotten when it is made. It is read when the program starts and again for each new session.
//! A file that is there and cannot be used closes everything outside this computer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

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
    /// MCP servers: the address, or the command with its arguments, with `*` for any run of
    /// characters. Those in the administrator's file need no entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<Vec<String>>,
}

impl ApprovedToml {
    /// Whether the entries can mean what they seem to.
    pub fn check(&self) -> Result<(), String> {
        if let Some(e) = self.models.iter().flatten().find(|e| !e.contains('/') && *e != "*") {
            return Err(format!("[approved] models has {e:?}; write provider/model, such as anthropic/*"));
        }
        for e in self.mcp_servers.iter().flatten() {
            let Some((_, rest)) = e.split_once("://") else { continue };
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
    /// Whether an MCP server may be used: an approved one, or one that the administrator set up.
    pub fn check_server(&self, s: &stewpot_protocol::McpServerSpec) -> Result<(), String> {
        let Some(list) = &self.cfg.approved.mcp_servers else { return Ok(()) };
        let line = match (&s.url, &s.command) {
            (Some(u), _) => u.clone(),
            (None, c) => c.iter().chain(&s.args).cloned().collect::<Vec<_>>().join(" "),
        };
        match self.has_server(s) || list.iter().any(|e| glob_match(e, &line)) {
            true => Ok(()),
            false => Err("the administrator of this computer did not approve this server".into()),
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
}

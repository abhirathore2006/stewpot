//! The secrets broker (SEC-1) and redaction (SEC-2).

use std::collections::BTreeMap;
use std::sync::RwLock;

/// Hands credentials to tools by name. Values never enter the model context.
pub trait SecretsBroker: Send + Sync {
    /// Get a secret by name.
    fn get(&self, name: &str) -> Option<String>;

    /// Every value this broker could hand out, for redaction.
    fn known_values(&self) -> Vec<String>;
}

/// Secrets from environment variables, named by an explicit map from secret name
/// to variable name, plus values set directly.
#[derive(Default)]
pub struct EnvSecrets {
    names: BTreeMap<String, String>,
    direct: RwLock<BTreeMap<String, String>>,
}

impl EnvSecrets {
    /// A broker with no secrets.
    pub fn new() -> Self {
        Self::default()
    }

    /// Map a secret name to an environment variable.
    pub fn map(mut self, secret: &str, env_var: &str) -> Self {
        self.names.insert(secret.into(), env_var.into());
        self
    }

    /// Set a value directly.
    pub fn set(&self, name: &str, value: &str) {
        self.direct.write().unwrap().insert(name.into(), value.into());
    }
}

impl SecretsBroker for EnvSecrets {
    fn get(&self, name: &str) -> Option<String> {
        if let Some(v) = self.direct.read().unwrap().get(name) {
            return Some(v.clone());
        }
        self.names.get(name).and_then(|var| std::env::var(var).ok())
    }

    fn known_values(&self) -> Vec<String> {
        let mut v: Vec<String> = self.direct.read().unwrap().values().cloned().collect();
        v.extend(self.names.values().filter_map(|var| std::env::var(var).ok()));
        v.retain(|s| s.len() >= 6);
        v
    }
}

/// Replace every known secret value in `text` with `[REDACTED]`.
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    let mut sorted: Vec<&String> = secrets.iter().filter(|s| s.len() >= 6).collect();
    sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for s in sorted {
        if out.contains(s.as_str()) {
            out = out.replace(s.as_str(), "[REDACTED]");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_known_values() {
        let s = vec!["sk-abcdef123".to_string(), "short".to_string()];
        assert_eq!(redact("key=sk-abcdef123 short", &s), "key=[REDACTED] short");
    }

    #[test]
    fn broker_reads_direct_values() {
        let b = EnvSecrets::new();
        b.set("gh", "ghp_123456");
        assert_eq!(b.get("gh").as_deref(), Some("ghp_123456"));
        assert!(b.known_values().contains(&"ghp_123456".to_string()));
    }
}

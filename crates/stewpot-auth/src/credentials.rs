//! Credentials that agents' commands may use without having them, kept owner-only in
//! `<data_dir>/auth/`, which no tool can read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::files::{ensure_private_dir, read_json_or_default, write_json_atomic};
use crate::AuthError;

/// How the header is made from the value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialForm {
    /// The value, with this text before it, such as `Bearer `.
    After(String),
    /// HTTP Basic, with this user name and the value as the password.
    Basic(String),
}

/// A credential and exactly where it goes.
#[derive(Clone, Serialize, Deserialize)]
pub struct Credential {
    /// Made when it was stored.
    pub id: String,
    /// Exact hosts, each with its port.
    pub hosts: Vec<(String, u16)>,
    /// Methods; empty means all.
    #[serde(default)]
    pub methods: Vec<String>,
    /// Path it is for, with everything below.
    #[serde(default)]
    pub path: Option<String>,
    /// Header that carries it.
    pub header: String,
    /// How the header is made.
    pub form: CredentialForm,
    /// Variable that holds a placeholder.
    #[serde(default)]
    pub env: Option<String>,
    /// The hosts may be inside the network.
    #[serde(default)]
    pub allow_internal: bool,
    /// Certificate authorities to trust for the hosts, in PEM form.
    #[serde(default)]
    pub ca_pem: Option<String>,
    /// Use it without asking at the first use in a session.
    #[serde(default)]
    pub no_ask: bool,
    /// The secret itself.
    pub value: String,
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential").field("id", &self.id).field("hosts", &self.hosts).finish_non_exhaustive()
    }
}

impl Credential {
    /// The header's whole value.
    pub fn header_value(&self) -> String {
        match &self.form {
            CredentialForm::After(before) => format!("{before}{}", self.value),
            CredentialForm::Basic(user) => format!("Basic {}", self.basic(user)),
        }
    }

    fn basic(&self, user: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{}", self.value))
    }

    /// The secret in the forms in which it could turn up, longest first.
    pub fn forms(&self) -> Vec<String> {
        let std = base64::engine::general_purpose::STANDARD;
        let url = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let percent = |keep: fn(u8) -> bool| -> String {
            self.value.bytes().map(|b| if keep(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
        };
        let json = serde_json::to_string(&self.value).unwrap_or_default();
        let mut all = vec![
            self.value.clone(),
            percent(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b)),
            json.trim_matches('"').to_string(),
            std.encode(&self.value).trim_end_matches('=').to_string(),
            url.encode(&self.value),
        ];
        if let CredentialForm::Basic(user) = &self.form {
            all.push(self.basic(user).trim_end_matches('=').to_string());
        }
        all.retain(|s| s.len() >= 6);
        all.sort_by_key(|s| std::cmp::Reverse(s.len()));
        all.dedup();
        all
    }
}

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("auth").join("credentials.json")
}

/// All stored credentials by name.
pub fn credentials(data_dir: &Path) -> Result<BTreeMap<String, Credential>, AuthError> {
    read_json_or_default(&path(data_dir))
}

/// Store a new one. False when the name is taken: then nothing changes.
pub fn add_credential(data_dir: &Path, name: &str, new: Credential) -> Result<bool, AuthError> {
    ensure_private_dir(&data_dir.join("auth"))?;
    let mut all = credentials(data_dir)?;
    if all.contains_key(name) {
        return Ok(false);
    }
    all.insert(name.into(), new);
    write_json_atomic(&path(data_dir), &all)?;
    Ok(true)
}

/// Forget one. True when there was one.
pub fn remove_credential(data_dir: &Path, name: &str) -> Result<bool, AuthError> {
    let mut all = credentials(data_dir)?;
    let had = all.remove(name).is_some();
    if had {
        write_json_atomic(&path(data_dir), &all)?;
    }
    Ok(had)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(form: CredentialForm) -> Credential {
        Credential {
            id: "c1".into(),
            hosts: vec![("api.example.com".into(), 443)],
            methods: vec![],
            path: None,
            header: "Authorization".into(),
            form,
            env: None,
            allow_internal: false,
            ca_pem: None,
            no_ask: false,
            value: "made/up+secret".into(),
        }
    }

    #[test]
    fn credentials_are_private_and_can_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let c = one(CredentialForm::After("Bearer ".into()));
        assert!(!format!("{c:?}").contains("made/up"));
        assert!(add_credential(dir.path(), "x", c.clone()).unwrap());
        assert!(!add_credential(dir.path(), "x", c).unwrap(), "never replaced by accident");
        assert_eq!(credentials(dir.path()).unwrap()["x"].header_value(), "Bearer made/up+secret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(path(dir.path())).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(remove_credential(dir.path(), "x").unwrap());
        assert!(!remove_credential(dir.path(), "x").unwrap());
    }

    #[test]
    fn every_form_it_is_sent_in_is_known() {
        let c = one(CredentialForm::Basic("me".into()));
        assert_eq!(c.header_value(), "Basic bWU6bWFkZS91cCtzZWNyZXQ=");
        let f = c.forms();
        for want in ["made/up+secret", "made%2Fup%2Bsecret", "bWU6bWFkZS91cCtzZWNyZXQ"] {
            assert!(f.iter().any(|x| x == want), "{want}: {f:?}");
        }
    }
}

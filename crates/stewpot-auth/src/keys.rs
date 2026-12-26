//! Keys for model providers that the user gave to Stewpot instead of to its environment, kept
//! owner-only in `<data_dir>/auth/`, which no tool can read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::files::{ensure_private_dir, read_json_or_default, write_json_atomic};
use crate::AuthError;

/// A key and where to send it.
#[derive(Clone, Serialize, Deserialize)]
pub struct ModelKey {
    /// The key.
    pub key: String,
    /// Address of a compatible service, when it is not the provider's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

impl std::fmt::Debug for ModelKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelKey").field("base_url", &self.base_url).finish_non_exhaustive()
    }
}

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("auth").join("model-keys.json")
}

/// The stored key of a provider.
pub fn model_key(data_dir: &Path, provider: &str) -> Result<Option<ModelKey>, AuthError> {
    Ok(read_json_or_default::<BTreeMap<String, ModelKey>>(&path(data_dir))?.remove(provider))
}

/// Store, replace or (with `None`) forget the key of a provider. True when there was one.
pub fn set_model_key(data_dir: &Path, provider: &str, key: Option<ModelKey>) -> Result<bool, AuthError> {
    let path = path(data_dir);
    ensure_private_dir(&data_dir.join("auth"))?;
    let mut all: BTreeMap<String, ModelKey> = read_json_or_default(&path)?;
    let had = match key {
        Some(k) => all.insert(provider.into(), k),
        None => all.remove(provider),
    };
    write_json_atomic(&path, &all)?;
    Ok(had.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_private_and_can_be_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let key = ModelKey { key: "sk-secret".into(), base_url: None };
        assert!(!format!("{key:?}").contains("sk-secret"));
        assert!(!set_model_key(dir.path(), "openai", Some(key)).unwrap());
        assert_eq!(model_key(dir.path(), "openai").unwrap().unwrap().key, "sk-secret");
        assert!(model_key(dir.path(), "anthropic").unwrap().is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(path(dir.path())).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(set_model_key(dir.path(), "openai", None).unwrap());
        assert!(model_key(dir.path(), "openai").unwrap().is_none());
    }
}

//! Sign-ins of this computer to Stewpot on other computers (CLD-45), kept owner-only in
//! `<data_dir>/auth/`, which no tool can read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::files::{ensure_private_dir, read_json_or_default, write_json_atomic};
use crate::AuthError;

/// One Stewpot this computer is signed in to.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteLogin {
    /// Address: `http(s)://` for the web app's, `ws(s)://` for `--ws`.
    pub url: String,
    /// Name of the cookie the credential goes in. `None` sends it as a bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookie: Option<String>,
    /// The credential.
    pub credential: String,
    /// Folder on the other computer to work in unless another one is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Certificates (PEM) to trust for this address instead of the public ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca: Option<String>,
}

impl std::fmt::Debug for RemoteLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteLogin").field("url", &self.url).field("folder", &self.folder).finish_non_exhaustive()
    }
}

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("auth").join("remotes.json")
}

/// Every sign-in, by name.
pub fn remotes(data_dir: &Path) -> Result<BTreeMap<String, RemoteLogin>, AuthError> {
    read_json_or_default(&path(data_dir))
}

/// Store, replace or (with `None`) forget a sign-in. Returns the one that was there.
pub fn set_remote(data_dir: &Path, name: &str, login: Option<RemoteLogin>) -> Result<Option<RemoteLogin>, AuthError> {
    ensure_private_dir(&data_dir.join("auth"))?;
    let mut all = remotes(data_dir)?;
    let old = match login {
        Some(l) => all.insert(name.into(), l),
        None => all.remove(name),
    };
    write_json_atomic(&path(data_dir), &all)?;
    Ok(old)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_ins_are_private_and_can_be_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let l = RemoteLogin { url: "https://pot.example.com".into(), cookie: None, credential: "stp_secret".into(), folder: None, ca: None };
        assert!(!format!("{l:?}").contains("stp_secret"));
        assert!(set_remote(dir.path(), "pot", Some(l.clone())).unwrap().is_none());
        assert_eq!(remotes(dir.path()).unwrap()["pot"], l);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(path(dir.path())).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(set_remote(dir.path(), "pot", None).unwrap(), Some(l));
        assert!(remotes(dir.path()).unwrap().is_empty());
    }
}

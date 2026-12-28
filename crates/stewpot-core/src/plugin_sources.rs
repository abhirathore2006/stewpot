//! Where plugins come from besides a folder (PLG-19): a git repository, or a catalogue that lists some.
//!
//! - Getting one runs nothing of it. It is looked at as a folder is, and a person approves it.
//! - A catalogue is a `marketplace.json`, as Claude Code, Codex and others have them. Which ones there are is up
//!   to the user and the administrator; none is built in.
//! - A publisher can sign what a plugin is. The key counts from the first install on.
//! - No server is asked for updates by itself, only when somebody looks for them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use stewpot_protocol::{file_shown, PluginOrigin};

use crate::copies::git::is_hash;
use crate::plugins::{err, Accepted, PluginComparison, PluginError, PluginRecord, MAX_PLUGIN_BYTES, MAX_PLUGIN_FILES};
use crate::review::fetched::{self, Fetched, Most};
use crate::runtime::Runtime;

/// Where a catalogue is in its repository, first come, first served.
const CATALOGUES: [&str; 2] = [".agents/plugins/marketplace.json", ".claude-plugin/marketplace.json"];
const MAX_CATALOGUE: u64 = 4 << 20;
const MAX_ENTRIES: usize = 2000;
/// The signature of a plugin, in its folder. It is no part of what is installed or signed.
pub const SIGNATURE: &str = "stewpot-plugin.sig";
const ED25519: &str = "ed25519:";

/// A catalogue in the settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogueToml {
    /// The address of its git repository.
    pub repository: String,
    /// A tag, a branch or a commit there, if not what others start from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// A plugin that a project wants. Whoever opens the project is told; nothing is installed by that.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WantedToml {
    /// Its name.
    pub name: String,
    /// The address of its git repository.
    pub repository: String,
    /// Its folder there, if it is not the top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// The whole ID of the commit.
    pub commit: String,
    /// What its files must be, as `stewpot plugin list --json` shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

impl WantedToml {
    /// Whether it can mean what it seems to.
    pub(crate) fn check(&self) -> Result<(), String> {
        if !(is_hash(&self.commit) && self.commit.len() == 40) {
            return Err(format!("[[plugins.wanted]] {}: commit is no whole ID of a commit", file_shown(&self.name)));
        }
        Ok(())
    }

    /// Where to get it.
    pub fn from(&self) -> PluginFrom {
        PluginFrom::Git { repository: self.repository.clone(), folder: self.folder.clone(), at: Some(self.commit.clone()) }
    }
}

/// Where to get a plugin.
#[derive(Clone, Debug, PartialEq)]
pub enum PluginFrom {
    /// A folder of this computer.
    Folder(PathBuf),
    /// A git repository on a server.
    Git {
        /// Its address, https or ssh.
        repository: String,
        /// The folder of the plugin in it, if it is not the top.
        folder: Option<String>,
        /// A tag, a branch or a whole commit ID, if not what others start from.
        at: Option<String>,
    },
    /// One that a catalogue lists.
    Catalogue {
        /// The name of the plugin there.
        plugin: String,
        /// The name of the catalogue in the settings.
        catalogue: String,
    },
}

impl PluginFrom {
    /// What somebody wrote: an address, `NAME@CATALOGUE`, or else a folder. `at` and `folder` go with an address.
    pub fn parse(what: &str, at: Option<&str>, folder: Option<&str>) -> Result<PluginFrom, PluginError> {
        let own = |t: Option<&str>| t.map(String::from);
        // As in git@example.org:a/b. A folder can be written so too, but then with ./ before it.
        let ssh = what.split_once(':').is_some_and(|(place, path)| place.contains('@') && !place.contains('/') && !path.is_empty());
        if what.contains("://") || ssh {
            return Ok(PluginFrom::Git { repository: what.into(), folder: own(folder), at: own(at) });
        }
        if at.is_some() || folder.is_some() {
            return Err(err("a tag, branch, commit or folder of a repository goes with the address of one"));
        }
        let name = |n: &str| !n.is_empty() && n.starts_with(|c: char| c.is_ascii_alphanumeric()) && n.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
        match what.split_once('@') {
            Some((plugin, catalogue)) if name(plugin) && name(catalogue) => Ok(PluginFrom::Catalogue { plugin: plugin.into(), catalogue: catalogue.into() }),
            _ => Ok(PluginFrom::Folder(what.into())),
        }
    }

    /// Where a plugin came from, to look there again. `None` for a folder.
    pub fn again(name: &str, origin: Option<&PluginOrigin>) -> Option<PluginFrom> {
        let o = origin?;
        Some(match &o.catalogue {
            Some(c) => PluginFrom::Catalogue { plugin: name.into(), catalogue: c.clone() },
            None => PluginFrom::Git { repository: o.repository.clone(), folder: o.folder.clone(), at: o.at.clone() },
        })
    }
}

/// A plugin that lies in a folder now, whatever place it came from.
pub(crate) struct Got {
    pub dir: PathBuf,
    /// Which plugin this is, together with its name. `None`: the folder itself.
    pub source: Option<String>,
    pub origin: Option<PluginOrigin>,
    /// The name it has to have.
    name: Option<String>,
    /// Somebody tries it out while writing it.
    pub draft: Option<String>,
    /// Goes with this.
    _temporary: Option<tempfile_dir::Dir>,
}

impl Got {
    pub fn folder(dir: &Path) -> Got {
        Got { dir: dir.into(), source: None, origin: None, name: None, draft: None, _temporary: None }
    }

    /// One that is tried from its folder, by the ID of the try.
    pub fn draft(dir: &Path, id: &str) -> Got {
        Got { draft: Some(id.into()), ..Got::folder(dir) }
    }

    /// Whether the plugin is the one that was asked for.
    pub fn is(&self, name: &str) -> Result<(), PluginError> {
        match &self.name {
            Some(n) if n != name => Err(err(format!("the catalogue calls this plugin {}, and it calls itself {}", file_shown(n), file_shown(name)))),
            _ => Ok(()),
        }
    }
}

/// A folder that goes when this does.
mod tempfile_dir {
    pub struct Dir(pub std::path::PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn no(e: stewpot_protocol::RpcError) -> PluginError {
    err(e.message)
}

/// Get what is there. It waits for servers.
pub(crate) fn get(rt: &Runtime, admin: &crate::admin::Admin, from: &PluginFrom) -> Result<Got, PluginError> {
    match from {
        PluginFrom::Folder(p) => Ok(Got::folder(p)),
        PluginFrom::Git { repository, folder, at } => {
            let f = fetched::fetch(rt, repository, at.as_deref()).map_err(no)?;
            taken(rt, &f, repository, folder.as_deref(), at.clone())
        }
        PluginFrom::Catalogue { plugin, catalogue } => {
            let c = Catalogue::get(rt, admin, catalogue)?;
            let e = c.entries.iter().find(|e| e.name == *plugin).ok_or_else(|| err(format!("the catalogue {catalogue} has no plugin {plugin}")))?;
            let mut got = match e.at.as_ref().map_err(|why| err(format!("{plugin} in the catalogue {catalogue}: {why}")))? {
                Place::Here(folder) => taken(rt, &c.fetched, &c.of.repository, folder.as_deref(), c.of.at.clone())?,
                Place::Git { repository, folder, at } => {
                    let f = fetched::fetch(rt, repository, at.as_deref()).map_err(no)?;
                    taken(rt, &f, repository, folder.as_deref(), at.clone())?
                }
            };
            if let Some(o) = &mut got.origin {
                (o.catalogue, o.catalogue_repository) = (Some(catalogue.clone()), Some(c.fetched.place.clone()));
                // The administrator chose the commit of their own.
                o.catalogue_stray = c.fetched.stray && !admin.cfg.plugins.catalogues.contains_key(catalogue);
            }
            got.name = Some(plugin.clone());
            Ok(got)
        }
    }
}

/// Write one folder of a commit where it can be looked at.
fn taken(rt: &Runtime, f: &Fetched<'_>, repository: &str, folder: Option<&str>, at: Option<String>) -> Result<Got, PluginError> {
    let folder = folder.map(fetched::below).transpose().map_err(err)?.flatten();
    let top = rt.private_folder("plugin").map_err(|e| err(e.to_string()))?;
    let temporary = tempfile_dir::Dir(top.clone());
    let dir = top.join("plugin");
    f.write(folder.as_deref(), &dir, Most { files: MAX_PLUGIN_FILES, bytes: MAX_PLUGIN_BYTES }).map_err(no)?;
    let source = format!("{}{}", f.place, folder.as_ref().map_or(String::new(), |p| format!("#{p}")));
    let made = f.made.and_then(crate::ids::at_second);
    let origin = PluginOrigin { repository: repository.into(), folder, at, commit: f.commit.clone(), committed_at: made, stray: f.stray, catalogue: None, catalogue_repository: None, catalogue_stray: false };
    Ok(Got { dir, source: Some(source), origin: Some(origin), name: None, draft: None, _temporary: Some(temporary) })
}

/// Where a catalogue says that a plugin is.
#[derive(Clone, Debug, PartialEq)]
enum Place {
    /// A folder of its own repository.
    Here(Option<String>),
    Git { repository: String, folder: Option<String>, at: Option<String> },
}

#[derive(Debug, PartialEq)]
struct Entry {
    name: String,
    description: String,
    version: String,
    /// Or why Stewpot does not take it from there.
    at: Result<Place, String>,
}

struct Catalogue<'r> {
    of: CatalogueToml,
    fetched: Fetched<'r>,
    entries: Vec<Entry>,
}

/// The catalogues of the user and the administrator, whose own come before.
fn catalogues(rt: &Runtime, admin: &crate::admin::Admin) -> Result<BTreeMap<String, CatalogueToml>, PluginError> {
    let mut all = crate::config::user_file(&rt.cfg.data_dir, admin).map_err(|e| err(e.to_string()))?.plugins.catalogues;
    all.extend(admin.cfg.plugins.catalogues.clone());
    Ok(all)
}

impl<'r> Catalogue<'r> {
    fn get(rt: &'r Runtime, admin: &crate::admin::Admin, name: &str) -> Result<Catalogue<'r>, PluginError> {
        let of = catalogues(rt, admin)?.remove(name).ok_or_else(|| err(format!("there is no catalogue {0} in your settings; add it with: stewpot plugin catalogue add {0} ADDRESS", file_shown(name))))?;
        Catalogue::at(rt, name, of)
    }

    fn at(rt: &'r Runtime, name: &str, of: CatalogueToml) -> Result<Catalogue<'r>, PluginError> {
        let fetched = fetched::fetch(rt, &of.repository, of.at.as_deref()).map_err(no)?;
        for f in CATALOGUES {
            if let Some(b) = fetched.file(f, MAX_CATALOGUE).map_err(no)? {
                let entries = entries(&b).map_err(|why| err(format!("the catalogue {name} cannot be read: {f}: {why}")))?;
                return Ok(Catalogue { of, fetched, entries });
            }
        }
        Err(err(format!("{} has no catalogue: there is neither {}", fetched.place, CATALOGUES.join(" nor "))))
    }
}

/// The plugins of a `marketplace.json`. What is unknown in it is left out, as other programs add to it.
fn entries(json: &[u8]) -> Result<Vec<Entry>, String> {
    let all: Value = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    let list = all["plugins"].as_array().ok_or("it has no list of plugins")?;
    if list.len() > MAX_ENTRIES {
        return Err(format!("it has more than {MAX_ENTRIES} plugins"));
    }
    let root = all["metadata"]["pluginRoot"].as_str();
    let text = |v: &Value| v.as_str().unwrap_or_default().chars().take(500).collect::<String>();
    Ok(list.iter().map(|e| Entry { name: text(&e["name"]), description: text(&e["description"]), version: text(&e["version"]), at: place(&e["source"], root) }).collect())
}

fn place(source: &Value, root: Option<&str>) -> Result<Place, String> {
    let here = |p: &str| {
        // A bare name is below the folder that the catalogue names for all of them.
        let p = match root.filter(|_| !p.starts_with("./") && p != ".") {
            Some(r) => format!("{}/{p}", r.trim_end_matches('/')),
            None => p.into(),
        };
        fetched::below(&p).map(Place::Here)
    };
    if let Some(p) = source.as_str() {
        return here(p);
    }
    let text = |k: &str| source[k].as_str().map(String::from);
    let need = |k: &str| text(k).ok_or_else(|| format!("its source has no {k}"));
    let hub = |r: String| if r.contains(':') { r } else { format!("https://github.com/{r}") };
    let (repository, folder) = match source["source"].as_str() {
        Some("local") => return here(&need("path")?),
        Some("github") => (hub(need("repo")?), text("path")),
        Some("url") => (need("url")?, text("path")),
        Some("git-subdir") => (hub(need("url")?), Some(need("path")?)),
        Some(other) => return Err(format!("Stewpot gets no plugins from a source of the kind {}", file_shown(other))),
        None => return Err("it does not say where the plugin is".into()),
    };
    let folder = folder.map(|f| fetched::below(&f)).transpose()?.flatten();
    // A commit comes before the name of a branch or tag, which can be moved.
    let at = match text("sha") {
        Some(c) if is_hash(&c) && c.len() == 40 => Some(c),
        Some(_) => return Err("its sha is no whole ID of a commit".into()),
        None => text("ref"),
    };
    Ok(Place::Git { repository, folder, at })
}

/// A plugin of a catalogue, for a person to choose. None of this is checked.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CataloguePlugin {
    /// Its name.
    pub name: String,
    /// What the catalogue says about it.
    pub description: String,
    /// The version that the catalogue names.
    pub version: String,
    /// Why it cannot be installed.
    pub problem: Option<String>,
}

/// A catalogue of the settings.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CatalogueInfo {
    /// Its name.
    pub name: String,
    /// The address of its repository.
    pub repository: String,
    /// The tag, branch or commit.
    pub at: Option<String>,
    /// It is the administrator's.
    pub administrator: bool,
}

/// What looking for an update of one plugin found.
#[derive(Clone, Debug, Serialize)]
pub struct PluginUpdate {
    /// The plugin.
    pub name: String,
    /// The newer one, against the installed one.
    pub newer: Option<PluginComparison>,
    /// Why nobody knows.
    pub problem: Option<String>,
}

/// What a publisher signs: which plugin, which version, and its files.
fn signed(name: &str, version: &str, hash: &str) -> Vec<u8> {
    // No part can hold the end of a line, so none can pass for another.
    let line = |t: &str| t.replace(['\n', '\r'], " ");
    format!("stewpot plugin 1\n{}\n{}\n{}\n", line(name), line(version), line(hash)).into_bytes()
}

#[derive(Serialize, Deserialize)]
struct Signature {
    key: String,
    signature: String,
}

/// The key that signed the plugin of a folder. A signature that does not fit is an error, not none.
pub(crate) fn publisher(dir: &Path, name: &str, version: &str, hash: &str) -> Result<Option<String>, PluginError> {
    use base64::Engine as _;
    let wrong = |why: &str| err(format!("the signature of the plugin ({SIGNATURE}) {why}"));
    let root = crate::tree::Root::open(dir).map_err(|e| err(e.to_string()))?;
    let text = match root.meta(SIGNATURE).map_err(|e| err(e.to_string()))? {
        None => return Ok(None),
        Some(_) => root.read(SIGNATURE, 4096).ok().flatten().ok_or_else(|| wrong("cannot be read"))?.0,
    };
    let s: Signature = serde_json::from_slice(&text).map_err(|_| wrong("cannot be read"))?;
    let b64 = base64::engine::general_purpose::STANDARD;
    let key = s.key.strip_prefix(ED25519).and_then(|k| b64.decode(k).ok()).filter(|k| k.len() == 32).ok_or_else(|| wrong("names no Ed25519 key"))?;
    let signature = b64.decode(&s.signature).map_err(|_| wrong("cannot be read"))?;
    let of = ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &key);
    of.verify(&signed(name, version, hash), &signature).map_err(|_| wrong("does not fit its files, so somebody changed them after it was signed"))?;
    // Written anew, as the same key can be written in more than one way.
    Ok(Some(format!("{ED25519}{}", b64.encode(key))))
}

/// Make a key for a publisher: what to keep secret, and what others see.
pub fn new_publisher_key() -> Result<(String, String), PluginError> {
    use base64::Engine as _;
    let made = ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).map_err(|_| err("no key could be made"))?;
    let secret = base64::engine::general_purpose::STANDARD.encode(made.as_ref());
    let public = public(&pair(&secret)?);
    Ok((secret, public))
}

fn pair(secret: &str) -> Result<ring::signature::Ed25519KeyPair, PluginError> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(secret.trim()).map_err(|_| err("this is no key that Stewpot made"))?;
    ring::signature::Ed25519KeyPair::from_pkcs8(&bytes).map_err(|_| err("this is no key that Stewpot made"))
}

fn public(pair: &ring::signature::Ed25519KeyPair) -> String {
    use base64::Engine as _;
    use ring::signature::KeyPair;
    format!("{ED25519}{}", base64::engine::general_purpose::STANDARD.encode(pair.public_key().as_ref()))
}

impl crate::Engine {
    /// What installing a plugin from there would bring, against the version it would replace. This and what
    /// follows wait for servers: call them where waiting is allowed.
    pub fn plugin_compare_from(&self, from: &PluginFrom) -> Result<PluginComparison, PluginError> {
        let admin = crate::plugins::admin_now(self.config())?;
        self.plugin_compare_got(&get(&self.inner, &admin, from)?, &admin)
    }

    /// Install the plugin that is there, if it still is what was `shown` in a comparison. `accepted`: what the user
    /// saw a warning about in it, and wants.
    pub fn plugin_install_from(&self, by: Option<&str>, from: &PluginFrom, shown: &str, accepted: Accepted) -> Result<PluginRecord, PluginError> {
        let admin = crate::plugins::admin_now(self.config())?;
        self.plugin_install_got(by, &get(&self.inner, &admin, from)?, crate::plugins::Seen::All(shown), accepted, &admin)
    }

    /// Look for newer versions of the plugins that came from a server: of all, or of one.
    pub fn plugin_updates(&self, name: Option<&str>) -> Result<Vec<PluginUpdate>, PluginError> {
        let admin = crate::plugins::admin_now(self.config())?;
        let all = self.plugin_list();
        if let Some(n) = name.filter(|n| !all.iter().any(|r| r.name == *n)) {
            return Err(err(format!("no plugin named {} is installed", file_shown(n))));
        }
        let look = |r: &PluginRecord, from: &PluginFrom| -> Result<Option<PluginComparison>, PluginError> {
            // Of a plain repository the commit alone can say that nothing is new.
            if let (PluginFrom::Git { repository, at, .. }, Some(o)) = (from, &r.origin) {
                if fetched::now(&self.inner, repository, at.as_deref()).map_err(no)? == o.commit {
                    return Ok(None);
                }
            }
            let new = self.plugin_compare_got(&get(&self.inner, &admin, from)?, &admin)?;
            // The repository went on, but not the plugin.
            Ok(Some(new).filter(|n| n.plugin.hash != r.hash))
        };
        let wanted = all.iter().filter(|r| name.is_none_or(|n| r.name == n));
        Ok(wanted.filter_map(|r| Some((r, PluginFrom::again(&r.name, r.origin.as_ref())?))).map(|(r, from)| {
            let (newer, problem) = match look(r, &from) {
                Ok(n) => (n, None),
                Err(e) => (None, Some(e.to_string())),
            };
            PluginUpdate { name: r.name.clone(), newer, problem }
        }).collect())
    }

    /// The catalogues of the settings.
    pub fn plugin_catalogues(&self) -> Result<Vec<CatalogueInfo>, PluginError> {
        let admin = crate::plugins::admin_now(self.config())?;
        let all = catalogues(&self.inner, &admin)?;
        Ok(all.into_iter().map(|(name, c)| CatalogueInfo { administrator: admin.cfg.plugins.catalogues.contains_key(&name), name, repository: c.repository, at: c.at }).collect())
    }

    /// The plugins that a catalogue lists.
    pub fn plugin_catalogue(&self, name: &str) -> Result<Vec<CataloguePlugin>, PluginError> {
        let admin = crate::plugins::admin_now(self.config())?;
        let c = Catalogue::get(&self.inner, &admin, name)?;
        Ok(c.entries.into_iter().map(|e| CataloguePlugin { name: e.name, description: e.description, version: e.version, problem: e.at.err() }).collect())
    }

    /// Add a catalogue to the user's settings, or with `None` take one out.
    fn plugin_catalogue_set(&self, name: &str, to: Option<&CatalogueToml>) -> Result<(), PluginError> {
        if !crate::plugins::valid_name(name) {
            return Err(err("the name of a catalogue has lower case letters, digits, - and _"));
        }
        let admin = crate::plugins::admin_now(self.config())?;
        if admin.cfg.plugins.catalogues.contains_key(name) {
            return Err(err(format!("the catalogue {name} is the administrator's")));
        }
        crate::user_config::save_catalogue(&self.config().data_dir, name, to).map_err(|e| err(e.to_string()))
    }

    /// The same after a look at it, so that a mistake in the address is told now. Gives back how many plugins it lists.
    pub fn plugin_catalogue_change(&self, name: &str, to: Option<&CatalogueToml>) -> Result<usize, PluginError> {
        let Some(to) = to else { return self.plugin_catalogue_set(name, None).map(|()| 0) };
        let n = Catalogue::at(&self.inner, name, to.clone())?.entries.len();
        self.plugin_catalogue_set(name, Some(to)).map(|()| n)
    }

    /// Sign the plugin in a folder with a key from [`new_publisher_key`], and give back what others see of it.
    pub fn plugin_sign(&self, dir: &Path, secret: &str) -> Result<String, PluginError> {
        use base64::Engine as _;
        let pair = pair(secret)?;
        let r = crate::plugins::unsigned(&self.config().data_dir, dir)?;
        let s = pair.sign(&signed(&r.name, &r.version, &r.hash));
        let text = serde_json::to_string_pretty(&Signature { key: public(&pair), signature: base64::engine::general_purpose::STANDARD.encode(s.as_ref()) }).map_err(|e| err(e.to_string()))?;
        std::fs::write(dir.join(SIGNATURE), text + "\n").map_err(|e| err(e.to_string()))?;
        Ok(public(&pair))
    }

    /// The files of the plugin in a folder that are not in the index of its Git repository, or can be started in
    /// only one of the two, and which it is. Others would get another plugin. `None`: it is in no repository. Waits
    /// as the others do.
    pub fn plugin_unlike_git(&self, dir: &Path) -> Result<Option<Vec<(String, &'static str)>>, PluginError> {
        let all = crate::plugins::files_of(dir)?;
        let dir = std::fs::canonicalize(dir).map_err(|e| err(e.to_string()))?;
        let Some(top) = dir.ancestors().find(|d| d.join(".git").symlink_metadata().is_ok()) else { return Ok(None) };
        let known = fetched::in_index(&self.inner, top).map_err(no)?;
        let below = dir.strip_prefix(top).unwrap_or(Path::new(""));
        let wrong = |f: &Path| match known.get(below.join(f).as_os_str().as_encoded_bytes()) {
            // A link counts as what it leads to, which is there under its own name.
            Some(_) if dir.join(f).is_symlink() => None,
            Some(starts) if cfg!(unix) && *starts != crate::plugins::starts(&dir.join(f)) => Some(if *starts { "can be started in Git and not here" } else { "can be started here and not in Git" }),
            Some(_) => None,
            // Behind a link to a folder Git knows the link alone.
            None if below.join(f).ancestors().skip(1).any(|p| known.contains_key(p.as_os_str().as_encoded_bytes())) => None,
            None => Some("not in Git"),
        };
        Ok(Some(all.iter().filter(|f| *f != Path::new(SIGNATURE)).filter_map(|f| Some((f.display().to_string(), wrong(f)?))).collect()))
    }

    /// The plugins that the project in a folder wants and the user does not have so. Only of a trusted one.
    pub fn plugins_wanted(&self, workspace: &Path) -> Vec<WantedToml> {
        let rt: &Arc<Runtime> = &self.inner;
        rt.config_for(Some(&workspace.display().to_string())).wanted_plugins
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_names_a_folder_a_repository_or_a_catalogue() {
        let p = |t: &str| PluginFrom::parse(t, None, None).unwrap();
        for t in ["https://example.org/a/b", "git@example.org:a/b.git", "ssh://git@example.org/a"] {
            assert!(matches!(p(t), PluginFrom::Git { repository, .. } if repository == t), "{t}");
        }
        assert_eq!(p("acme@ours"), PluginFrom::Catalogue { plugin: "acme".into(), catalogue: "ours".into() });
        for t in ["./acme@ours", "acme", "/a/b", "../a:b", "a/b@c", "@a", "a@", "c:\\plugins\\x"] {
            assert!(matches!(p(t), PluginFrom::Folder(_)), "{t}");
        }
        assert!(PluginFrom::parse("./x", Some("v1"), None).is_err());
    }

    #[test]
    fn a_catalogue_of_others_is_understood() {
        let c = "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0";
        let git = |r: &str, f: Option<&str>, at: Option<&str>| Ok(Place::Git { repository: r.into(), folder: f.map(String::from), at: at.map(String::from) });
        let is = |s: Value| place(&s, None);
        assert_eq!(is("./plugins/x".into()), Ok(Place::Here(Some("plugins/x".into()))));
        assert_eq!(is(".".into()), Ok(Place::Here(None)));
        assert_eq!(is(serde_json::json!({"source": "local", "path": "./x"})), Ok(Place::Here(Some("x".into()))));
        assert_eq!(place(&"x".into(), Some("./plugins")), Ok(Place::Here(Some("plugins/x".into()))));
        assert_eq!(is(serde_json::json!({"source": "github", "repo": "a/b", "ref": "v2", "sha": c})), git("https://github.com/a/b", None, Some(c)), "the commit counts");
        assert_eq!(is(serde_json::json!({"source": "url", "url": "https://example.org/a.git", "ref": "main"})), git("https://example.org/a.git", None, Some("main")));
        assert_eq!(is(serde_json::json!({"source": "git-subdir", "url": "a/b", "path": "tools/x"})), git("https://github.com/a/b", Some("tools/x"), None));
        for bad in [serde_json::json!("../x"), serde_json::json!({"source": "npm", "package": "x"}), serde_json::json!({"source": "command", "command": "x"}), serde_json::json!({"source": "github", "repo": "a/b", "sha": "a1b2"}), serde_json::json!(null), serde_json::json!({"source": "git-subdir", "url": "a/b", "path": "../.."})] {
            assert!(is(bad.clone()).is_err(), "{bad}");
        }
        let all = entries(br#"{"name": "x", "owner": {}, "plugins": [{"name": "a", "source": "./a", "later": 1}, {"name": "b"}]}"#).unwrap();
        assert!(all.len() == 2 && all[0].at.is_ok() && all[1].at.is_err());
        assert!(entries(b"{}").is_err() && entries(b"[").is_err());
    }

    #[test]
    fn a_signature_is_of_one_plugin_and_its_files() {
        let t = tempfile::tempdir().unwrap();
        let (secret, shown) = new_publisher_key().unwrap();
        let p = pair(&secret).unwrap();
        let of = |n: &str, v: &str, h: &str| publisher(t.path(), n, v, h);
        assert_eq!(of("a", "1", "h").unwrap(), None);
        use base64::Engine as _;
        let put = |key: &str, s: &[u8]| std::fs::write(t.path().join(SIGNATURE), serde_json::json!({"key": key, "signature": base64::engine::general_purpose::STANDARD.encode(s)}).to_string()).unwrap();
        let s = p.sign(&signed("a", "1", "h"));
        put(&shown, s.as_ref());
        assert_eq!(of("a", "1", "h").unwrap().as_ref(), Some(&shown));
        for (n, v, h) in [("b", "1", "h"), ("a", "2", "h"), ("a", "1", "g")] {
            assert!(of(n, v, h).unwrap_err().0.contains("does not fit"), "{n} {v} {h}");
        }
        // Somebody else's key with this signature, and no key at all.
        put(&new_publisher_key().unwrap().1, s.as_ref());
        assert!(of("a", "1", "h").is_err());
        put("ed25519:", s.as_ref());
        assert!(of("a", "1", "h").is_err());
        std::fs::write(t.path().join(SIGNATURE), "x").unwrap();
        assert!(of("a", "1", "h").is_err(), "one that cannot be read is not none");
    }
}

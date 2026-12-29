//! The user's own settings in `config.toml`: changing them without losing comments or order, and
//! taking over what earlier versions kept in other files (CFG-1 to CFG-3).

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use toml_edit::{value, Array, DocumentMut, Item, Table, TableLike};

use crate::admin::Admin;
use crate::config::{parse_config, user_file, NotificationsToml, TelemetryToml};
use crate::store::{FileStore, Store};

/// Values of headers for telemetry, by name, in the `auth` folder.
const HEADERS: &str = "telemetry-headers.json";
/// Where telemetry settings were kept, with the values of headers.
const OLD_TELEMETRY: &str = "telemetry.json";

fn bad(e: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.into())
}

/// Change the user's `config.toml`, and leave everything else in there as it is. The result must be
/// valid, or nothing is written.
pub fn edit(data_dir: &Path, change: impl FnOnce(&mut DocumentMut) -> io::Result<()>) -> io::Result<()> {
    let path = path(data_dir);
    // A link stays one.
    rewrite(data_dir, &path.canonicalize().unwrap_or(path), || Ok(()), change, |_, _| Ok(()))
}

/// The user's file as it is; empty when there is none. A link, or anything else that is no plain file,
/// is an error: it would lead out of Stewpot's folder.
pub(crate) fn plain(path: &Path) -> io::Result<Vec<u8>> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if !m.is_file() => Err(io::Error::new(io::ErrorKind::Unsupported, "config.toml is a link or no plain file, so it is only changed on the computer itself")),
        Ok(_) => std::fs::read(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e),
    }
}

/// [`edit`] for a change that comes from elsewhere: the file must be a plain one in the data folder,
/// `seen` says whether it is the one that was read before, and `good` looks at the text before and after.
pub(crate) fn edit_plain<E: From<io::Error>>(data_dir: &Path, seen: impl Fn(&[u8]) -> Result<(), E>, change: impl FnOnce(&mut DocumentMut) -> Result<(), E>, good: impl FnOnce(&str, &str) -> Result<(), E>) -> Result<(), E> {
    let path = path(data_dir);
    let (at, before) = (path.clone(), std::cell::RefCell::new(None));
    let look = || {
        let now = plain(&at)?;
        seen(&now)?;
        // The second look is just before the file is replaced. An editor does not know our lock.
        if before.borrow_mut().replace(now.clone()).is_some_and(|b| b != now) {
            return Err(bad("config.toml was changed in the meantime").into());
        }
        Ok(())
    };
    rewrite(data_dir, &path, look, change, good)
}

fn rewrite<E: From<io::Error>>(data_dir: &Path, path: &Path, look: impl Fn() -> Result<(), E>, change: impl FnOnce(&mut DocumentMut) -> Result<(), E>, good: impl FnOnce(&str, &str) -> Result<(), E>) -> Result<(), E> {
    std::fs::create_dir_all(data_dir)?;
    if let Some(d) = path.parent().filter(|d| !d.exists()) {
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.recursive(true).create(d)?;
    }
    // Two commands at once would lose what one of them wrote.
    let _alone = crate::store::wait_lock(&FileStore::new(data_dir.join("auth")), "config")?;
    look()?;
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    // The error of the parser would show the line, which can hold a password.
    parse_config(&text, "config.toml").map_err(bad)?;
    let mut doc: DocumentMut = text.parse().map_err(|_| bad("config.toml is not TOML"))?;
    change(&mut doc)?;
    let new = doc.to_string();
    parse_config(&new, "config.toml").map_err(bad)?;
    good(&text, &new)?;
    replace(path, &new, look)
}

/// Put a file in the place of another one. `look` has the last word.
fn replace<E: From<io::Error>>(path: &Path, new: &str, look: impl Fn() -> Result<(), E>) -> Result<(), E> {
    let part = path.with_file_name(format!(".config.toml.{}", uuid::Uuid::now_v7().simple()));
    let write = || -> Result<(), E> {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&part)?;
        io::Write::write_all(&mut f, new.as_bytes())?;
        f.sync_all()?;
        if let Ok(m) = std::fs::metadata(path) {
            f.set_permissions(m.permissions())?;
        }
        drop(f);
        look()?;
        Ok(std::fs::rename(&part, path)?)
    };
    write().inspect_err(|_| _ = std::fs::remove_file(&part))
}

/// Bring a config file of an earlier version up to date (STB-9): what was changed. With `only_look` nothing is written.
/// The earlier file is kept beside it.
pub fn migrate(data_dir: &Path, path: &Path, only_look: bool) -> io::Result<Vec<String>> {
    let path = path.canonicalize()?;
    let _alone = crate::store::wait_lock(&FileStore::new(data_dir.join("auth")), "config")?;
    let text = std::fs::read_to_string(&path)?;
    let (new, did) = crate::renamed::migrate(&text).map_err(bad)?;
    parse_config(&new, &path.display().to_string()).map_err(bad)?;
    if did.is_empty() || only_look {
        return Ok(did);
    }
    let kept = path.with_extension("toml.before");
    replace(&kept, &text, || Ok::<(), io::Error>(()))?;
    replace(&path, &new, || if std::fs::read_to_string(&path)? == text { Ok(()) } else { Err(bad("the file was changed in the meantime")) })?;
    Ok(did)
}

/// The table `name`, made at the end when it is not there.
pub(crate) fn table<'a>(doc: &'a mut DocumentMut, name: &str) -> io::Result<&'a mut dyn TableLike> {
    doc.entry(name).or_insert(Item::Table(Table::new())).as_table_like_mut().ok_or_else(|| bad(format!("{name} in config.toml is not a table")))
}

/// Set or remove one value, and keep the comment behind it.
pub(crate) fn put(t: &mut dyn TableLike, key: &str, v: Option<Item>) {
    match (v, t.get_mut(key)) {
        (None, _) => _ = t.remove(key),
        (Some(mut v), Some(old)) => {
            if let (Some(v), Some(old)) = (v.as_value_mut(), old.as_value()) {
                *v.decor_mut() = old.decor().clone();
            }
            *old = v;
        }
        (Some(v), None) => _ = t.insert(key, v),
    }
}

fn list<'a>(v: impl IntoIterator<Item = &'a str>) -> Item {
    value(v.into_iter().collect::<Array>())
}

fn may_change(admin: &Admin, key: &str) -> io::Result<()> {
    if admin.locked(key) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("the administrator of this computer locked {key}")));
    }
    Ok(())
}

/// The user's telemetry, with the values of its headers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Telemetry {
    /// What `[telemetry]` says.
    pub set: TelemetryToml,
    /// The values of the headers it names.
    pub values: BTreeMap<String, String>,
}

/// As `telemetry.json` had it.
#[derive(Deserialize, Serialize)]
struct OldTelemetry {
    endpoint: String,
    #[serde(default)]
    allow_internal: bool,
    #[serde(default)]
    include_content: bool,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

/// An address without what may be a key: a user and password become the header that would be sent
/// for them. A query can hold a key too, and nothing else can stand for it.
fn without_keys(address: &str, headers: &mut BTreeMap<String, String>) -> Result<String, String> {
    let mut u = url::Url::parse(address.trim()).map_err(|_| "that is not a web address")?;
    if u.query().is_some() || u.fragment().is_some() {
        return Err("the address has a part after ? or #, which may be a key; use a header for keys".into());
    }
    if !u.username().is_empty() || u.password().is_some() {
        let plain = |s: &str| url::form_urlencoded::parse(format!("v={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default();
        let both = format!("{}:{}", plain(u.username()), plain(u.password().unwrap_or_default()));
        if headers.keys().any(|k| k.eq_ignore_ascii_case("authorization")) {
            return Err("the address has a password, and there is also a header named authorization".into());
        }
        headers.insert("authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(both)));
        let _ = (u.set_username(""), u.set_password(None));
    }
    // As it was written, when nothing had to go.
    Ok(if u.as_str().trim_end_matches('/') == address.trim().trim_end_matches('/') { address.trim().into() } else { u.to_string() })
}

/// Whether an address holds nothing that may be a key.
pub(crate) fn no_keys(address: &str) -> Result<(), String> {
    let mut found = BTreeMap::new();
    without_keys(address, &mut found)?;
    if found.is_empty() { Ok(()) } else { Err("endpoint has a password; put it into the headers_file".into()) }
}

impl Telemetry {
    /// What the administrator set for everybody (TEL-10). An error means that it cannot be sent as
    /// they want, and nothing starts.
    pub fn administrators(admin: &Admin, place: &crate::admin::Place) -> Result<Option<Telemetry>, String> {
        let mut set = admin.cfg.telemetry.clone();
        if set.endpoint.is_none() {
            return Ok(None);
        }
        let mut values = BTreeMap::new();
        if let Some(f) = &set.headers_file {
            let text = place.beside(f).map_err(|e| format!("the headers that the administrator set for telemetry cannot be used: {e}"))?;
            // A mistake is told by its line and not by what is there.
            for (i, l) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty() && !l.trim_start().starts_with('#')) {
                let (k, v) = l.split_once(':').ok_or_else(|| format!("{}: line {}: write name: value", f.display(), i + 1))?;
                values.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        set.headers = values.keys().cloned().collect();
        Ok(Some(Telemetry { set, values }))
    }

    /// What the user set, if anything. Settings of an earlier version are taken over first; as long
    /// as that is not possible they are used where they are.
    pub fn load(data_dir: &Path, admin: &Admin) -> io::Result<Option<Telemetry>> {
        if let Err(e) = take_over_telemetry(data_dir) {
            tracing::warn!("telemetry.json stays in use, because its settings could not be moved to config.toml: {e}");
        }
        let auth = FileStore::new(data_dir.join("auth"));
        let set = user_file(data_dir, admin).map_err(bad)?.telemetry;
        if set.endpoint.is_none() && set.plugin.is_none() {
            let old: Option<OldTelemetry> = auth.get(OLD_TELEMETRY)?.map(|b| serde_json::from_slice(&b)).transpose()?;
            return Ok(old.filter(|o| admin.check_telemetry(&o.endpoint).is_ok()).map(|o| Telemetry {
                set: TelemetryToml { endpoint: Some(o.endpoint), allow_internal: o.allow_internal, include_content: o.include_content && !admin.cfg.telemetry.forbid_content, headers: o.headers.keys().cloned().collect(), ..Default::default() },
                values: o.headers,
            }));
        }
        let kept: BTreeMap<String, String> = auth.get(HEADERS)?.map(|b| serde_json::from_slice(&b)).transpose()?.unwrap_or_default();
        let mut values = BTreeMap::new();
        for h in &set.headers {
            let v = kept.iter().find(|(k, _)| k.eq_ignore_ascii_case(h)).ok_or_else(|| bad(format!("[telemetry] names the header {h}, which has no value; set it with: stewpot telemetry send-to")))?;
            values.insert(h.clone(), v.1.clone());
        }
        Ok(Some(Telemetry { set, values }))
    }

    /// Put it into `config.toml`, and the values of headers into the `auth` folder.
    pub fn save(mut self, data_dir: &Path, admin: &Admin) -> io::Result<()> {
        let (address, plugin) = (self.set.endpoint.take(), self.set.plugin.clone());
        if address.is_some() == plugin.is_some() {
            return Err(bad("name an address or a plugin"));
        }
        let no = |why: &str| io::Error::new(io::ErrorKind::PermissionDenied, why);
        admin.check_telemetry(address.as_deref().unwrap_or_default()).map_err(|e| no(&e))?;
        if self.set.include_content && admin.cfg.telemetry.forbid_content {
            return Err(no("the administrator of this computer does not allow sending content"));
        }
        self.set.endpoint = address.map(|a| without_keys(&a, &mut self.values)).transpose().map_err(bad)?;
        self.set.headers = self.values.keys().cloned().collect();
        let auth = FileStore::new(data_dir.join("auth"));
        // First, so that config.toml never names a header without a value.
        match self.values.is_empty() {
            true => _ = auth.delete(HEADERS)?,
            false => auth.put(HEADERS, &serde_json::to_vec_pretty(&self.values)?)?,
        }
        let set = self.set;
        edit(data_dir, |doc| {
            let t = table(doc, "telemetry")?;
            put(t, "endpoint", set.endpoint.as_deref().map(value));
            put(t, "plugin", set.plugin.as_deref().map(value));
            put(t, "allow_internal", set.allow_internal.then(|| value(true)));
            put(t, "include_content", set.include_content.then(|| value(true)));
            put(t, "headers", (!set.headers.is_empty()).then(|| list(set.headers.iter().map(String::as_str))));
            let names = |s: &Vec<crate::config::Signal>| s.iter().map(|s| match s {
                crate::config::Signal::Traces => "traces",
                crate::config::Signal::Metrics => "metrics",
                crate::config::Signal::Logs => "logs",
            }).collect::<Vec<_>>();
            put(t, "signals", set.signals.as_ref().map(|s| list(names(s))));
            put(t, "encoding", (set.encoding == Some(crate::config::Encoding::Protobuf)).then(|| value("protobuf")));
            Ok(())
        })?;
        auth.delete(OLD_TELEMETRY)?;
        Ok(())
    }

    /// Forget the address and the headers. True when there was something to forget.
    pub fn forget(data_dir: &Path, admin: &Admin) -> io::Result<bool> {
        may_change(admin, "telemetry")?;
        let auth = FileStore::new(data_dir.join("auth"));
        let had = user_file(data_dir, admin).map_err(bad)?.telemetry;
        let had = had.endpoint.is_some() || had.plugin.is_some();
        if had {
            edit(data_dir, |doc| {
                let t = table(doc, "telemetry")?;
                for k in ["endpoint", "plugin", "allow_internal", "include_content", "headers", "signals", "encoding"] {
                    t.remove(k);
                }
                if t.is_empty() {
                    doc.remove("telemetry");
                }
                Ok(())
            })?;
        }
        Ok(auth.delete(HEADERS)? | auth.delete(OLD_TELEMETRY)? | had)
    }
}

/// Move `telemetry.json` into `config.toml`, once. It goes only when everything in it was read back
/// from its new place.
fn take_over_telemetry(data_dir: &Path) -> io::Result<()> {
    let auth = FileStore::new(data_dir.join("auth"));
    let Some(bytes) = auth.get(OLD_TELEMETRY)? else { return Ok(()) };
    let old: OldTelemetry = serde_json::from_slice(&bytes)?;
    // Nobody's lock counts here: this only moves what the user has.
    let nobody = Admin::default();
    let there = user_file(data_dir, &nobody).map_err(bad)?.telemetry;
    if there.endpoint.is_some() || there.plugin.is_some() {
        return Err(bad("config.toml already says where it goes, which is used; remove telemetry.json from the auth folder if you no longer need it"));
    }
    let mut values = old.headers;
    let endpoint = without_keys(&old.endpoint, &mut values).map_err(bad)?;
    let new = Telemetry {
        set: TelemetryToml { endpoint: Some(endpoint), allow_internal: old.allow_internal, include_content: old.include_content, headers: values.keys().cloned().collect(), ..Default::default() },
        values,
    };
    auth.put(HEADERS, &serde_json::to_vec_pretty(&new.values)?)?;
    let set = new.set.clone();
    edit(data_dir, |doc| {
        let t = table(doc, "telemetry")?;
        put(t, "endpoint", set.endpoint.as_deref().map(value));
        put(t, "allow_internal", set.allow_internal.then(|| value(true)));
        put(t, "include_content", set.include_content.then(|| value(true)));
        put(t, "headers", (!set.headers.is_empty()).then(|| list(set.headers.iter().map(String::as_str))));
        Ok(())
    })?;
    let kept: BTreeMap<String, String> = auth.get(HEADERS)?.map(|b| serde_json::from_slice(&b)).transpose()?.unwrap_or_default();
    if user_file(data_dir, &nobody).map_err(bad)?.telemetry != new.set || kept != new.values {
        return Err(bad("the settings read back differ"));
    }
    auth.delete(OLD_TELEMETRY)?;
    Ok(())
}

/// Write what the user wants to be told about.
pub(crate) fn save_notifications(data_dir: &Path, admin: &Admin, n: &NotificationsToml) -> io::Result<()> {
    let now = user_file(data_dir, &Admin::default()).map_err(bad)?.notifications;
    if now == *n {
        return Ok(());
    }
    for (key, changed) in [("notifications.web", now.web != n.web), ("notifications.kinds", now.kinds != n.kinds), ("notifications.channels", now.channels != n.channels)] {
        if changed {
            may_change(admin, key)?;
        }
    }
    edit(data_dir, |doc| {
        let t = table(doc, "notifications")?;
        put(t, "web", n.web.map(value));
        let names = n.kinds.iter().flatten().map(|k| serde_json::to_value(k).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default());
        put(t, "kinds", n.kinds.is_some().then(|| value(names.collect::<Array>())));
        put(t, "channels", n.channels.as_ref().map(|c| value(c.iter().collect::<Array>())));
        Ok(())
    })
}

/// Write one catalogue of plugins, or take it out.
pub(crate) fn save_catalogue(data_dir: &Path, name: &str, to: Option<&crate::plugin_sources::CatalogueToml>) -> io::Result<()> {
    edit(data_dir, |doc| {
        let plugins = table(doc, "plugins")?;
        let all = plugins.entry("catalogues").or_insert_with(|| toml_edit::Item::Table(Default::default()));
        let all = all.as_table_like_mut().ok_or_else(|| bad("[plugins] catalogues is no table"))?;
        match to {
            Some(c) => {
                let mut t = toml_edit::Table::new();
                t.insert("repository", value(&c.repository));
                if let Some(at) = &c.at {
                    t.insert("at", value(at));
                }
                all.insert(name, toml_edit::Item::Table(t));
            }
            None if all.remove(name).is_none() => return Err(bad(format!("there is no catalogue {name} in your settings"))),
            None => {}
        }
        Ok(())
    })
}

/// Write who keeps memory: a plugin, as `PLUGIN.NAME`, or files.
pub fn save_memory(data_dir: &Path, admin: &Admin, plugin: Option<&str>) -> io::Result<()> {
    may_change(admin, "memory.plugin")?;
    may_change(admin, "storage.memory")?;
    crate::plugin_memory::MemoryToml { plugin: plugin.map(String::from), ..Default::default() }.check().map_err(bad)?;
    edit(data_dir, |doc| {
        let t = table(doc, "memory")?;
        put(t, "plugin", plugin.map(value));
        if t.is_empty() {
            doc.remove("memory");
        }
        Ok(())
    })
}

/// The user's settings file. It is in the data folder, or in the config folder of the system's convention
/// (CFG-14).
pub fn path(data_dir: &Path) -> PathBuf {
    stewpot_protocol::folders::config_dir(data_dir).join(stewpot_protocol::folders::SETTINGS)
}

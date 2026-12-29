//! Settings in the web app (CFG-10 to CFG-13): what counts, and changing some of it.
//!
//! Only the user's own file is ever changed, and only settings that [`Setting::parse`] names. None of
//! them starts a program or names a file or folder. Everything else in that file, such as hooks, servers,
//! tools, keys and storage, is changed on the computer itself.
//!
//! A change is judged by what comes of it: the file is read as a session would read it, before and
//! after. What the administrator holds is refused. If less is protected after it than before, it says
//! so, and nothing is written until the person was shown exactly that.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stewpot_protocol::{MaskAction, MaskPlace, MaskRule, Mode, Scope, SettingChoice, SettingCounts, SettingKind, SettingShown, SettingsListParams, SettingsListResult};
use toml_edit::{value, Array, DocumentMut, Item, Table, TableLike};

use crate::admin::Admin;
use crate::config::ConfigFile;
use crate::detect::KINDS;
use crate::engine::ClientCtx;
use crate::guardrails::{Guards, Source, SETS};
use crate::masking::{Layer, Rules};
use crate::external_agents::Setup;
use crate::provider::PLUGIN_PREFIX;
use crate::runtime::Runtime;
use crate::tool::PlanEnv;
use crate::user_config::{edit_plain, plain, put, table};

/// One change.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    /// The setting, as `settings/list` names it.
    pub key: String,
    /// Its new value. Null takes it out of the user's file.
    pub value: Value,
    /// `version` of `settings/list`: the file that the person saw.
    pub version: String,
    /// What the person was told will no longer hold, word for word.
    #[serde(default)]
    pub confirmed: Vec<String>,
}

/// Why a setting was not changed. Nothing was written.
#[derive(Debug, thiserror::Error)]
pub enum Refused {
    /// The one who asks may not, or the administrator holds this setting.
    #[error("{0}")]
    Forbidden(String),
    /// It cannot be changed this way, or not to this value.
    #[error("{0}")]
    Wrong(String),
    /// The file is not the one that was shown.
    #[error("your settings were changed in the meantime; look at them again")]
    Changed,
    /// It takes protection away. A person has to agree to these first.
    #[error("this needs a clear yes, because something will no longer hold")]
    Confirm(Vec<String>),
    /// The file cannot be read or written.
    #[error("{0}")]
    File(#[from] io::Error),
}

/// Most hosts in one list, and the longest model name.
const MAX_HOSTS: usize = 500;
const MAX_MODEL: usize = 200;

/// The settings that can be changed this way, and no others.
#[derive(Clone, Debug, PartialEq)]
enum Setting {
    Model(Option<String>),
    Reviewer(Option<String>),
    Mode(Option<Mode>),
    Masking(String, Option<MaskAction>),
    Guardrails(String, bool),
    Only(Option<Vec<String>>),
    Block(Vec<String>),
    ExternalAgent(String, bool),
}

impl Setting {
    fn parse(key: &str, v: &Value) -> Result<Setting, Refused> {
        let wrong = |why: &str| Refused::Wrong(format!("{key}: {why}"));
        let model = || match v {
            Value::Null => Ok(None),
            Value::String(m) => {
                let m = m.trim();
                let whole = m.split_once('/').is_some_and(|(p, m)| !p.is_empty() && !m.is_empty());
                if !whole || m.len() > MAX_MODEL || m.contains(|c: char| c.is_whitespace() || c.is_control()) {
                    return Err(wrong("write provider/model"));
                }
                if crate::external_agents::name_in(m).is_some() {
                    return Err(wrong("an external agent is chosen for one session or agent, and not for all"));
                }
                Ok(Some(m.to_string()))
            }
            _ => Err(wrong("write provider/model")),
        };
        let hosts = || match v {
            Value::Null => Ok(None),
            Value::Array(a) if a.len() <= MAX_HOSTS => {
                let mut out: Vec<String> = vec![];
                for h in a {
                    let h = h.as_str().map(str::trim).filter(|h| !h.is_empty()).ok_or_else(|| wrong("it is a list of hosts"))?;
                    if !out.iter().any(|o| o == h) {
                        out.push(h.into());
                    }
                }
                Ok(Some(out))
            }
            Value::Array(_) => Err(wrong(&format!("it can have up to {MAX_HOSTS} hosts here"))),
            _ => Err(wrong("it is a list of hosts")),
        };
        let on = || v.as_bool().or(v.is_null().then_some(false)).ok_or_else(|| wrong("it is on or off"));
        match key {
            "model" => return Ok(Setting::Model(model()?)),
            "reviewer_model" => return Ok(Setting::Reviewer(model()?)),
            "mode" => {
                let m: Option<Mode> = serde_json::from_value(v.clone()).map_err(|_| wrong("there are plan, manual and auto"))?;
                if m == Some(Mode::Dangerous) {
                    return Err(wrong("settings never turn on dangerous mode; it is chosen for one session"));
                }
                return Ok(Setting::Mode(m));
            }
            "network.only" => return Ok(Setting::Only(hosts()?)),
            "network.block" => return Ok(Setting::Block(hosts()?.unwrap_or_default())),
            _ => {}
        }
        if let Some(kind) = key.strip_prefix("masking.kinds.").filter(|k| KINDS.contains(k)) {
            let a = serde_json::from_value(v.clone()).map_err(|_| wrong("there are off, report, stand_in, hide and refuse"))?;
            return Ok(Setting::Masking(kind.into(), a));
        }
        if let Some(set) = key.strip_prefix("guardrails.use.").filter(|k| SETS.iter().any(|s| s.0 == *k)) {
            return Ok(Setting::Guardrails(set.into(), on()?));
        }
        if let Some(name) = key.strip_prefix("external_agents.").and_then(|k| k.strip_suffix(".enabled")).filter(|n| agent_named(n)) {
            return Ok(Setting::ExternalAgent(name.into(), on()?));
        }
        Err(Refused::Wrong(format!("{key:?} cannot be changed here. Change it in config.toml, on the computer that runs Stewpot")))
    }

    /// Put it into the file, and leave the rest as it is.
    fn write(&self, doc: &mut DocumentMut) -> Result<(), Refused> {
        let word = |v: Value| value(v.as_str().unwrap_or_default());
        match self {
            Setting::Model(m) => put(doc.as_table_mut(), "model", m.as_deref().map(value)),
            Setting::Reviewer(m) => put(doc.as_table_mut(), "reviewer_model", m.as_deref().map(value)),
            Setting::Mode(m) => put(doc.as_table_mut(), "mode", m.map(|m| word(json!(m)))),
            Setting::Masking(kind, a) => {
                if a.is_none() && doc.get("masking").and_then(|m| m.get("kinds")).is_none() {
                    return Ok(());
                }
                put(below(doc, "masking", "kinds")?, kind, a.map(|a| word(json!(a))));
            }
            Setting::Guardrails(set, on) => {
                if !on && doc.get("guardrails").and_then(|g| g.get("use")).is_none() {
                    return Ok(());
                }
                let sets = entry_list(table(doc, "guardrails")?, "use")?;
                let mut want: Vec<String> = sets.iter().filter_map(|v| v.as_str()).filter(|s| s != set).map(String::from).collect();
                want.extend(on.then(|| set.clone()));
                sync(sets, &want);
            }
            Setting::Only(None) => {
                if let Some(t) = doc.get_mut("network").and_then(Item::as_table_like_mut) {
                    t.remove("only");
                }
            }
            Setting::Only(Some(hosts)) => sync(entry_list(table(doc, "network")?, "only")?, hosts),
            Setting::Block(hosts) if hosts.is_empty() && doc.get("network").and_then(|n| n.get("block")).is_none() => {}
            Setting::Block(hosts) => sync(entry_list(table(doc, "network")?, "block")?, hosts),
            Setting::ExternalAgent(name, on) => {
                let there = doc.get("external_agents").and_then(|o| o.get(name)).is_some();
                // Whether there is one of this name of a plugin was looked at before.
                if !there && !name.starts_with(PLUGIN_PREFIX) && !crate::external_agents::known().any(|k| k.0 == name) {
                    return Err(Refused::Wrong(format!("there is no external agent {name}. Set it up in config.toml, on the computer that runs Stewpot")));
                }
                if there || *on {
                    put(below(doc, "external_agents", name)?, "enabled", Some(value(*on)));
                }
            }
        }
        Ok(())
    }
}

/// An external agent: `NAME`, or `plugin.PLUGIN.NAME` for one of a plugin.
fn agent_named(n: &str) -> bool {
    match n.strip_prefix(PLUGIN_PREFIX) {
        Some(rest) => rest.split_once('.').is_some_and(|(p, n)| well_named(p) && well_named(n)),
        None => well_named(n),
    }
}

fn well_named(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}

fn not_a(what: &str, name: &str) -> Refused {
    Refused::Wrong(format!("{name} in config.toml is not a {what}"))
}

/// The table `[group.name]`, made when it is not there.
fn below<'a>(doc: &'a mut DocumentMut, group: &str, name: &str) -> Result<&'a mut dyn TableLike, Refused> {
    let mut parent = Table::new();
    parent.set_implicit(true);
    let g = doc.entry(group).or_insert(Item::Table(parent));
    let inline = g.is_inline_table();
    let g = g.as_table_like_mut().ok_or_else(|| not_a("table", group))?;
    let new = if inline { value(toml_edit::InlineTable::new()) } else { Item::Table(Table::new()) };
    g.entry(name).or_insert(new).as_table_like_mut().ok_or_else(|| not_a("table", &format!("{group}.{name}")))
}

fn entry_list<'a>(t: &'a mut dyn TableLike, name: &str) -> Result<&'a mut Array, Refused> {
    t.entry(name).or_insert(value(Array::new())).as_array_mut().ok_or_else(|| not_a("list", name))
}

/// Make a list hold these, and keep the place and the comments of those that stay.
fn sync(list: &mut Array, want: &[String]) {
    list.retain(|v| v.as_str().is_some_and(|v| want.iter().any(|w| w == v)));
    for w in want {
        if list.iter().any(|v| v.as_str() == Some(w)) {
            continue;
        }
        let end = list.trailing().as_str().unwrap_or_default().to_string();
        if !end.contains('\n') {
            list.push(w.as_str());
            continue;
        }
        // One in each line. A comment behind the last one stays there.
        let before = list.iter().last().and_then(|v| v.decor().prefix()).and_then(|p| p.as_str()).unwrap_or("\n    ");
        let indent = before.rsplit('\n').next().unwrap_or("    ").to_string();
        list.push_formatted(toml_edit::Value::from(w.as_str()).decorated(format!("{}\n{indent}", end.trim_end()), ""));
        list.set_trailing("\n");
        list.set_trailing_comma(true);
    }
}

/// What the user's file comes to, together with the administrator's.
struct Judged {
    /// Without what the administrator does not leave to the user.
    cfg: ConfigFile,
    /// What does not count, and why.
    held: Vec<(String, String)>,
    masking: Rules,
    masked: Vec<(String, String)>,
    agents: Setup,
    external: BTreeMap<String, String>,
}

/// Read a text as a session would. An error is a mistake with which no session starts.
fn judge(admin: &Admin, text: &str, home: &Path) -> Result<Judged, String> {
    let (cfg, held) = admin.hold_file(text, "config.toml")?;
    let mut floor = Rules::none();
    floor.add(&admin.cfg.masking, Layer::Administrator)?;
    let mut masking = Rules::default();
    masking.add(&admin.cfg.masking, Layer::Administrator)?;
    let masked = masking.add(&cfg.masking, Layer::User(&floor)).map_err(|e| format!("config.toml: {e}"))?;
    let mut guards = Guards::default();
    guards.add(&admin.cfg.guardrails, Source::Administrator)?;
    guards.add(&cfg.guardrails, Source::User).map_err(|e| format!("config.toml: {e}"))?;
    let mut agents = Setup::default();
    crate::external_agents::collect(&mut agents, admin.cfg.external_agents.clone(), home, true);
    let external = crate::external_agents::collect(&mut agents, cfg.external_agents.clone(), home, false);
    let external = external.into_iter().filter_map(|(n, r)| Some((n, r.err()?))).collect();
    Ok(Judged { cfg, held, masking, masked, agents, external })
}

impl Judged {
    fn mode(&self, admin: &Admin) -> Mode {
        self.cfg.mode.or(admin.cfg.mode).unwrap_or(Mode::Manual)
    }

    fn reviewer(&self, admin: &Admin) -> Option<String> {
        self.cfg.reviewer_model.clone().or_else(|| admin.cfg.reviewer_model.clone())
    }
}

/// A kind of sensitive information, at the beginning of a sentence.
fn kind_name(kind: &str) -> &str {
    match kind {
        "credentials" => "Keys, passwords and tokens",
        "email" => "Email addresses",
        "phone" => "Phone numbers",
        "card" => "Payment card numbers",
        "bank_account" => "Bank accounts",
        "national_id" => "National IDs",
        k => k,
    }
}

/// What of a kind happens in each place, the least over its forms.
fn actions(r: &Rules, kind: &str) -> Vec<(MaskPlace, MaskAction)> {
    let all = r.effective();
    let of = |get: fn(&stewpot_protocol::MaskEffective) -> MaskAction| all.iter().filter(|e| e.kind == kind).map(get).min().unwrap_or_default();
    vec![(MaskPlace::Model, of(|e| e.model)), (MaskPlace::Stored, of(|e| e.stored)), (MaskPlace::Telemetry, of(|e| e.telemetry)), (MaskPlace::Outside, of(|e| e.outside))]
}

/// What no longer holds when `new` takes the place of `old`, in plain words.
fn losses(admin: &Admin, old: &Judged, new: &Judged) -> Vec<String> {
    let mut out = vec![];
    match (old.mode(admin), new.mode(admin)) {
        (was, Mode::Auto) if was != Mode::Auto => out.push("New sessions no longer ask you before they change something. A second model looks at risky steps, and can be wrong.".into()),
        (Mode::Plan, Mode::Manual) => out.push("New sessions no longer only read and plan. They can change things, after asking you.".into()),
        _ => {}
    }
    let (was, is) = (old.reviewer(admin), new.reviewer(admin));
    if was != is {
        out.push(format!("In auto mode, another model decides what runs without asking you: {}.", is.as_deref().unwrap_or("the one the session itself uses")));
    }
    // By form, as one may have a rule of its own.
    let (before, after) = (old.masking.effective(), new.masking.effective());
    for kind in KINDS {
        let mut less: BTreeMap<MaskAction, Vec<&str>> = BTreeMap::new();
        type Place = (&'static str, fn(&stewpot_protocol::MaskEffective) -> MaskAction);
        let places: [Place; 4] = [("what models get", |e| e.model), ("what is stored and shown", |e| e.stored), ("telemetry", |e| e.telemetry), ("what calls send to servers and the network", |e| e.outside)];
        for (name, at) in places {
            let pairs = before.iter().zip(&after).filter(|(b, _)| b.kind == *kind);
            if let Some(a) = pairs.filter(|(b, a)| at(a) < at(b)).map(|(_, a)| at(a)).min() {
                less.entry(a).or_default().push(name);
            }
        }
        for (action, places) in less {
            let what = match action {
                MaskAction::Off => "are no longer looked for or hidden",
                MaskAction::Report => "are no longer hidden, only counted",
                MaskAction::StandIn => "are no longer hidden without a trace: the same value always gets the same stand-in",
                _ => "no longer stop a request or a call. They are hidden in it",
            };
            out.push(format!("{} {what}, in: {}.", kind_name(kind), places.join(", ")));
        }
    }
    let has = |j: &Judged, set: &str| j.cfg.guardrails.sets.iter().chain(&admin.cfg.guardrails.sets).any(|s| s == set);
    for (set, does) in SETS.iter().filter(|(s, _)| has(old, s) && !has(new, s)) {
        out.push(format!("The guardrails {set} no longer look at anything. Until now this set {does}."));
    }
    let gone = |a: &[String], b: &[String]| a.iter().filter(|h| !b.contains(h)).cloned().collect::<Vec<_>>().join(", ");
    match (&old.cfg.network.only, &new.cfg.network.only) {
        (Some(was), None) => out.push(format!("Stewpot and what it runs are no longer limited to your list of hosts, which was: {}.", if was.is_empty() { "none".into() } else { was.join(", ") })),
        (Some(was), Some(is)) if !gone(is, was).is_empty() => out.push(format!("These hosts are no longer closed by your list: {}.", gone(is, was))),
        _ => {}
    }
    let open = gone(&old.cfg.network.block, &new.cfg.network.block);
    if !open.is_empty() {
        out.push(format!("These hosts are no longer blocked: {open}."));
    }
    for (name, a) in new.agents.agents.iter().filter(|(n, _)| !old.agents.agents.contains_key(*n)) {
        let r = a.as_ref();
        out.push(match (r.protocol.as_str(), r.sandboxed) {
            ("a2a", _) => format!("The agent {name}, on another computer, can be given work. It gets the words of its task, and nothing here holds what it does with them."),
            (_, true) => format!("The program of {name} can be started. Your rules see only what it asks for. What it does by itself is held by the sandbox alone, without masking or guardrails, and what it reads can go to its maker."),
            _ => format!("The program of {name} can be started, without a sandbox. Your rules see only what it asks for, and nothing holds what it does by itself."),
        });
    }
    out
}

/// Why the administrator does not leave this change to the user, if that is so.
fn withheld(admin: &Admin, s: &Setting, old: &Judged, new: &Judged) -> Option<String> {
    let own = match s {
        // Also when the file had something looser before, which did not count either.
        Setting::Mode(Some(_)) if new.held.iter().any(|h| h.0 == "mode") => Some("the administrator set a stricter mode".into()),
        Setting::Masking(kind, Some(_)) if new.masked.iter().any(|(f, _)| !new.cfg.masking.kinds.contains_key(f) && new.masking.effective().iter().any(|e| e.form == *f && e.kind == *kind)) => {
            Some(format!("{kind}: the administrator set a stricter rule"))
        }
        Setting::Guardrails(set, false) if admin.cfg.guardrails.sets.contains(set) => Some(format!("{set}: the administrator uses this set for everybody")),
        Setting::ExternalAgent(name, on) if *on != new.agents.has(name) => Some(format!("{name}: {}", new.external.get(name).map_or("the administrator decides about this one", String::as_str))),
        _ => None,
    };
    let fresh = |now: &[(String, String)], before: &[(String, String)]| now.iter().find(|h| !before.contains(h)).map(|(k, why)| format!("{k}: {why}"));
    own.or_else(|| fresh(&new.held, &old.held)).or_else(|| fresh(&new.masked, &old.masked))
}

/// Stands for a text of the file. With this computer's key, as the file can hold words that are nobody's
/// business, and a plain checksum would let somebody try some.
fn version(rt: &Runtime, bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(rt.mask_key);
    h.update(b"settings\0");
    h.update(bytes);
    hex::encode(h.finalize())[..32].to_string()
}

/// Change one setting in the user's file. Everything is checked here, whatever the page showed.
pub(crate) fn change(rt: &Runtime, client: &ClientCtx, c: &Change) -> Result<(), Refused> {
    let no = |why: &str| Err(Refused::Forbidden(why.into()));
    if !client.has(Scope::Administer) {
        return no("changing settings needs the administer scope");
    }
    if client.sessions.is_some() || client.agent.is_some() {
        return no("this client is limited to some sessions");
    }
    let s = Setting::parse(&c.key, &c.value)?;
    // An error means that nobody knows what is locked.
    let admin = rt.cfg.admin.read().map_err(Refused::Forbidden)?;
    if admin.locked(&c.key) {
        return no(&format!("the administrator of this computer locked {}", c.key));
    }
    if let Setting::ExternalAgent(name, true) = &s {
        if name.starts_with(PLUGIN_PREFIX) && !crate::plugins::offered_agents(&rt.cfg.data_dir, &admin).iter().any(|o| o.0 == *name) {
            return Err(Refused::Wrong(format!("no plugin that is on has the external agent {name}")));
        }
    }
    if let Setting::Model(Some(m)) | Setting::Reviewer(Some(m)) = &s {
        // Elsewhere a name without its provider goes to the usual one. Here that would hide a typing mistake.
        let provider = m.split('/').next().unwrap_or_default();
        if rt.cfg.providers.resolve(m).is_none_or(|(p, _)| p.id() != provider) {
            return Err(Refused::Wrong(format!("there is no provider {provider} here")));
        }
        crate::dispatch::approved(rt, m).map_err(|e| Refused::Forbidden(e.message))?;
    }
    let mut looser = false;
    edit_plain(
        &rt.cfg.data_dir,
        |bytes| if version(rt, bytes) == c.version { Ok(()) } else { Err(Refused::Changed) },
        |doc| s.write(doc),
        |old, new| {
            let (old, new) = (judge(&admin, old, &rt.cfg.home).map_err(Refused::Wrong)?, judge(&admin, new, &rt.cfg.home).map_err(Refused::Wrong)?);
            if let Some(why) = withheld(&admin, &s, &old, &new) {
                return Err(Refused::Forbidden(why));
            }
            let lost = losses(&admin, &old, &new);
            looser = !lost.is_empty();
            if lost != c.confirmed && looser { Err(Refused::Confirm(lost)) } else { Ok(()) }
        },
    )?;
    // At the level that is logged unless somebody chose otherwise. The name only: a host can say much.
    tracing::warn!(setting = %c.key, by = %client.client_id, owner = %client.owner, looser, "a setting was changed in the web app");
    // The network lists hold for the whole service from here on.
    let _ = rt.admin();
    Ok(())
}

/// `settings/list`.
pub(crate) fn list(rt: &Runtime, p: SettingsListParams) -> SettingsListResult {
    let dir = &rt.cfg.data_dir;
    let mut out = SettingsListResult { file: crate::user_config::path(dir).display().to_string(), ..Default::default() };
    let mut fill = || -> Result<(), String> {
        let admin = rt.admin()?;
        out.administrator = admin.path.as_ref().map(|p| p.display().to_string());
        // A link is read like everywhere else. It is only never written through.
        let file = crate::user_config::path(dir);
        let bytes = plain(&file).or_else(|e| if e.kind() == io::ErrorKind::Unsupported { std::fs::read(&file) } else { Err(e) }).map_err(|e| format!("config.toml: {e}"))?;
        out.version = version(rt, &bytes);
        let j = judge(&admin, std::str::from_utf8(&bytes).map_err(|_| "config.toml is not text")?, &rt.cfg.home)?;
        // Without a folder: one in which there is no project.
        let workspace = p.workspace.as_ref().map_or_else(|| dir.clone(), |w| crate::paths::normalize(Path::new(w)));
        let e = crate::effective::effective(dir, &admin, &PlanEnv { workspace, scratch: rt.cfg.scratch_dir.clone(), shared: Default::default(), home: rt.cfg.home.clone(), project: None })?;
        // Whatever somebody wrote into the wrong place: known secrets and what looks like one stay here.
        let mask = crate::masking::Masker::new(rt.cfg.secrets.clone(), Rules::default(), rt.mask_key);
        let clean = |s: String| mask.at(MaskPlace::Stored).text(&s).into_owned();
        out.settings = e.settings.into_iter().map(|s| SettingShown { value: if says_too_much(&s.key) && s.value != "not set" { "set".into() } else { clean(s.value) }, key: s.key, from: s.from.into(), held: s.held.into() }).collect();
        // Without a folder there is no project that could be trusted or not.
        let here = format!("config {}:", dir.display());
        out.left_out = e.left_out.into_iter().filter(|l| p.workspace.is_some() || !l.starts_with(&here)).map(clean).collect();
        out.changeable = choices(dir, &admin, &j);
        Ok(())
    };
    out.problem = fill().err();
    out
}

/// Settings that are written out whole, with addresses, users, files or commands in them.
fn says_too_much(key: &str) -> bool {
    ["telemetry", "storage.postgres", "storage.s3", "approved.mcp_servers"].contains(&key)
}

fn choices(dir: &Path, admin: &Admin, j: &Judged) -> Vec<SettingChoice> {
    let mut out = vec![];
    let mut add = |key: String, kind, options: &[&str], now: Value, own: bool, admins: bool, about: Option<String>, counts| {
        // About an external agent that the administrator names, only the administrator decides.
        let held = if admin.locked(&key) || admins && key.starts_with("external_agents.") { "locked" } else if admins && admin.limited(&key) { "limited" } else { "" };
        let from = if own { "user" } else if admins { "administrator" } else { "built-in" };
        out.push(SettingChoice { key, kind, options: options.iter().map(|o| o.to_string()).collect(), now, own, from: from.into(), held: held.into(), about, counts });
    };
    use SettingCounts::{AtOnce, NewSessions, OpenedSessions};
    let (c, a) = (&j.cfg, &admin.cfg);
    add("model".into(), SettingKind::Model, &[], json!(c.model.as_ref().or(a.model.as_ref())), c.model.is_some(), a.model.is_some(), None, NewSessions);
    add("mode".into(), SettingKind::Choice, &["plan", "manual", "auto"], json!(j.mode(admin)), c.mode.is_some(), a.mode.is_some(), None, NewSessions);
    add("reviewer_model".into(), SettingKind::Model, &[], json!(j.reviewer(admin)), c.reviewer_model.is_some(), a.reviewer_model.is_some(), None, OpenedSessions);
    for kind in KINDS {
        let at = actions(&j.masking, kind);
        let same = j.masking.effective().iter().filter(|e| e.kind == *kind).all(|e| [e.model, e.stored, e.telemetry, e.outside].iter().all(|x| *x == at[0].1));
        let now = if same { json!(at[0].1) } else { json!("mixed") };
        let has = |k: &std::collections::BTreeMap<String, MaskRule>| k.contains_key(*kind);
        add(format!("masking.kinds.{kind}"), SettingKind::Choice, &["off", "report", "stand_in", "hide", "refuse"], now, has(&c.masking.kinds), has(&a.masking.kinds), None, OpenedSessions);
    }
    for (set, does) in SETS {
        let (own, admins) = (c.guardrails.sets.iter().any(|s| s == set), a.guardrails.sets.iter().any(|s| s == set));
        add(format!("guardrails.use.{set}"), SettingKind::Switch, &[], json!(own || admins), own, admins, Some(does.to_string()), OpenedSessions);
    }
    add("network.only".into(), SettingKind::Hosts, &[], json!(c.network.only), c.network.only.is_some(), a.network.only.is_some(), None, AtOnce);
    add("network.block".into(), SettingKind::Hosts, &[], json!(c.network.block), !c.network.block.is_empty(), !a.network.block.is_empty(), None, AtOnce);
    let mut agents: BTreeMap<String, Option<String>> = crate::external_agents::known().map(|(n, about)| (n.to_string(), Some(about.to_string()))).collect();
    for n in c.external_agents.keys().chain(a.external_agents.keys()).filter(|n| agent_named(n)) {
        agents.entry(n.clone()).or_default();
    }
    agents.extend(crate::plugins::offered_agents(dir, admin).into_iter().map(|(n, about)| (n, Some(about))));
    for (name, about) in agents {
        let (on, is_on) = (j.agents.agents.get(&name), j.agents.has(&name));
        let why = j.external.get(&name).map(|w| format!("Does not count: {w}"));
        let about = why.or_else(|| on.map(|a| a.description.clone())).or(about);
        add(format!("external_agents.{name}.enabled"), SettingKind::Switch, &[], json!(is_on), c.external_agents.contains_key(&name), a.external_agents.contains_key(&name), about, OpenedSessions);
    }
    out
}

#[cfg(test)]
mod tests;

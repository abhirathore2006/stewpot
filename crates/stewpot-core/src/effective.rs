//! Every setting that counts, where it comes from and whether users can change it (CFG-8).

use std::path::Path;

use serde::Serialize;
use toml::Value;

use crate::admin::{Admin, SETTINGS};
use crate::config::{Loader, LoadedConfig, StorageToml, Trust};
use crate::tool::PlanEnv;
use stewpot_protocol::ConfigSource;

/// One setting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Shown {
    /// Its name, as in the file.
    pub key: String,
    /// What it is, as TOML would write it.
    pub value: String,
    /// `administrator`, `user`, `project` or `built-in`.
    pub from: &'static str,
    /// `locked`, `limited`, or nothing.
    pub held: &'static str,
}

/// What a session in this folder gets, and what was left out of a file, with the reason.
pub struct Effective {
    /// Settings that somebody set, and those the administrator locked.
    pub settings: Vec<Shown>,
    /// What was left out.
    pub left_out: Vec<String>,
    /// Every feature, on or off.
    pub features: Vec<Feature>,
}

/// A feature that can be turned on and off.
#[derive(Serialize)]
pub struct Feature {
    /// Its name below `[flags]`.
    pub name: String,
    /// Whether a session in this folder has it.
    pub on: bool,
    /// How finished it is.
    pub stage: stewpot_protocol::FlagStage,
    /// What it does.
    pub about: String,
    /// Who decided, as for a setting.
    pub from: &'static str,
    /// `locked`, or nothing.
    pub held: &'static str,
}

fn table(path: &Path) -> toml::Table {
    std::fs::read_to_string(path).ok().and_then(|t| t.parse().ok()).unwrap_or_default()
}

fn at<'a>(t: &'a toml::Table, key: &str) -> Option<&'a Value> {
    match key.split_once('.') {
        None => t.get(key),
        Some((first, rest)) => at(t.get(first)?.as_table()?, rest),
    }
}

/// What to show of a list or table: names, not commands or addresses, which can hold keys.
fn names(v: &Value) -> String {
    match v {
        Value::Array(a) => a.iter().map(names).collect::<Vec<_>>().join(", "),
        Value::Table(t) => ["id", "name", "event", "server", "plugin", "run"].iter().find_map(|k| t.get(*k).map(names)).unwrap_or_else(|| "1 entry".into()),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// Settings that every file adds to.
const ADDED: [&str; 20] = ["attachments", "checks", "setup", "lsp_servers", "masking", "guardrails", "network.only", "network.block", "deny", "allow", "hooks", "mcp_servers", "agents", "external_agents", "tools", "skills.disabled", "plugins.disabled", "sandbox.network", "sandbox.write", "sandbox.allow"];

/// Look at the files as a session in `env.workspace` would.
pub fn effective(data_dir: &Path, admin: &Admin, env: &PlanEnv) -> Result<Effective, String> {
    let loaded: LoadedConfig = Loader { data_dir, admin, env }.load(&[ConfigSource::User, ConfigSource::Project]);
    if let Some(why) = loaded.broken.as_ref().or(loaded.unsafe_config.as_ref()) {
        return Err(why.clone());
    }
    let storage = StorageToml::load(data_dir, admin)?;
    let files = [
        ("project", if Trust::new(data_dir).is_trusted(&env.workspace) { crate::instructions::text_of(&env.workspace, ".stewpot/config.toml").ok().flatten().and_then(|(t, _)| t.parse().ok()).unwrap_or_default() } else { Default::default() }),
        ("user", table(&crate::user_config::path(data_dir))),
        ("administrator", admin.table.clone()),
    ];
    let mut settings = vec![];
    let held = |key: &str| match (admin.locked(key), admin.limited(key)) {
        (true, _) => "locked",
        // Worth saying only where the administrator set something.
        (_, true) if at(&files[2].1, key).is_some_and(|v| !matches!(v, Value::Array(a) if a.is_empty()) && *v != Value::Boolean(false)) => "limited",
        _ => "",
    };
    let mut push = |key: &str, value: Option<String>, from: &'static str| {
        let held = held(key);
        if value.is_some() || held == "locked" {
            settings.push(Shown { key: key.into(), from: if value.is_some() { from } else { "built-in" }, value: value.unwrap_or_else(|| "not set".into()), held });
        }
    };
    // Of settings with one value: the file that says what counts in the end.
    let from = |key: &str, now: &Value| files.iter().find(|(_, t)| at(t, key) == Some(now)).map(|f| f.0);
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    let one = |key: &str, now: Option<Value>| {
        let from = now.as_ref().and_then(|n| from(key, n)).or_else(|| files.iter().find(|(_, t)| at(t, key).is_some()).map(|f| f.0)).unwrap_or("built-in");
        (now.as_ref().map(text), from)
    };
    let mode = loaded.mode.and_then(|m| Value::try_from(m).ok());
    for (key, now) in [
        ("model", loaded.model.clone().map(Value::String)),
        ("reviewer_model", loaded.reviewer_model.clone().map(Value::String)),
        ("compaction_model", loaded.compaction_model.clone().map(Value::String)),
        ("compact_at", loaded.compact_at.map(|n| Value::from(n.get()))),
        ("fallback_models", (!loaded.fallback_models.is_empty()).then(|| Value::from(loaded.fallback_models.clone()))),
        ("mode", mode),
        ("after_untrusted", Value::try_from(loaded.after_untrusted).ok()),
        ("review_all", loaded.review_all.then_some(Value::Boolean(true))),
        ("own_copy", loaded.own_copy.then_some(Value::Boolean(true))),
        ("no_push", loaded.no_push.then_some(Value::Boolean(true))),
    ] {
        let (value, from) = one(key, now);
        push(key, value, from);
    }
    if !loaded.reviewer_guidance.is_empty() {
        push("reviewer_guidance", Some(format!("{} texts", loaded.reviewer_guidance.len())), if admin.locked("reviewer_guidance") { "administrator" } else { "user" });
    }
    let size = |key: &str, v: &Value| match v.as_integer() {
        _ if v.as_str() == Some("off") => "off".into(),
        Some(n) if key.ends_with("memory") || key.ends_with("scratch_max") || key.ends_with("scratch_total_max") => crate::limits::size(n as u64),
        _ => text(v),
    };
    let limits = loaded.command_limits();
    let limit = |t: &toml::Table| at(t, "limits").and_then(|v| v.clone().try_into::<crate::limits::LimitsToml>().ok()).unwrap_or_default();
    type Pick = fn(&crate::limits::LimitsToml) -> Option<u64>;
    let (subagents, depth) = loaded.subagent_limits();
    let picks: [(&str, Option<u64>, Pick); 6] = [
        ("limits.time", Some(limits.longest.as_secs()), |l| l.time),
        ("limits.subagents", Some(subagents).filter(|n| *n != crate::limits::OFF), |l| l.subagents),
        ("limits.subagent_depth", Some(depth as u64), |l| l.subagent_depth),
        ("limits.memory", limits.memory_bytes, |l| l.memory),
        ("limits.cpu", limits.cpu_secs, |l| l.cpu),
        ("limits.processes", limits.processes, |l| l.processes),
    ];
    for (key, now, pick) in picks {
        // Written as "6 GB" and kept as a number.
        if let Some((from, _)) = files.iter().find(|(_, t)| pick(&limit(t)).is_some_and(|n| n == now.unwrap_or(crate::limits::OFF))) {
            let now = now.map_or(Value::from("off"), |n| Value::Integer(i64::try_from(n).unwrap_or(i64::MAX)));
            push(key, Some(size(key, &now)), from);
        }
    }
    for (group, now) in [("budgets", Value::try_from(&loaded.budgets).ok()), ("storage", Value::try_from(&storage).ok())] {
        for (k, v) in now.as_ref().and_then(Value::as_table).into_iter().flatten() {
            let key = format!("{group}.{k}");
            let from = files.iter().find(|(who, t)| (*who != "project" || group == "budgets") && at(t, &key).is_some()).map_or("built-in", |f| f.0);
            let from = if admin.locked(&key) { "administrator" } else { from };
            let shown = match v {
                Value::Table(t) => t.iter().map(|(k, v)| format!("{k} = {}", text(v))).collect::<Vec<_>>().join(", "),
                v => size(&key, v),
            };
            push(&key, Some(shown), from);
        }
    }
    for key in ADDED {
        for (who, t) in files.iter().rev() {
            let list = match at(t, key) {
                // Names only: words and patterns can say what somebody wants to keep to themselves.
                Some(Value::Table(t)) if ["masking", "guardrails"].contains(&key) => {
                    let kinds = t.get("kinds").and_then(Value::as_table).into_iter().flatten().map(|(k, v)| match v {
                        Value::Table(r) => format!("{k} = {}", r.get("action").map(text).unwrap_or_default()),
                        v => format!("{k} = {}", text(v)),
                    });
                    let named = ["patterns", "use", "rule"].into_iter().filter_map(|k| t.get(k)).map(names).filter(|n| !n.is_empty());
                    kinds.chain(named).collect::<Vec<_>>().join(", ")
                }
                Some(Value::Table(t)) if key == "attachments" => t.iter().map(|(k, v)| match v {
                    Value::Array(a) if a.is_empty() => format!("{k} = nothing"),
                    Value::Table(t) => format!("{k} = {}", t.keys().cloned().collect::<Vec<_>>().join(" and ")),
                    v => format!("{k} = {}", names(v)),
                }).collect::<Vec<_>>().join(", "),
                Some(Value::Table(t)) => t.keys().cloned().collect::<Vec<_>>().join(", "),
                Some(v) => names(v),
                None => continue,
            };
            let mine = *who == "administrator" || !admin.locked(key);
            // A project has no say in these.
            let counts = *who != "project" || !key.starts_with("sandbox") && !key.starts_with("network") && key != "external_agents";
            if !list.is_empty() && mine && counts {
                push(key, Some(list), who);
            }
        }
        if admin.locked(key) && at(&files[2].1, key).is_none_or(|v| names(v).is_empty()) {
            push(key, None, "administrator");
        }
    }
    let mut settled = loaded.clone();
    let (flags, _) = settled.settle_flags(&loaded.flags);
    let known: Vec<_> = stewpot_protocol::flags::registry().into_iter().chain(loaded.plugin_flags.iter().map(|f| f.def.clone())).collect();
    let mut features = vec![];
    for f in &flags {
        let (name, on) = (&f.name, f.enabled);
        let key = format!("flags.{name}");
        let set = loaded.flags.iter().rev().find(|f| f.name == *name && f.enabled == on);
        let from = match set.map(|f| f.source) {
            Some(stewpot_protocol::FlagSource::System) => "administrator",
            Some(stewpot_protocol::FlagSource::User) => "user",
            Some(stewpot_protocol::FlagSource::Env) => "environment",
            Some(_) => "project",
            None => "built-in",
        };
        if set.is_some() || admin.locked(&key) {
            push(&key, Some(on.to_string()), from);
        }
        let about = known.iter().find(|d| d.name == *name).map(|d| d.description.clone()).unwrap_or_default();
        features.push(Feature { name: name.clone(), on, stage: f.stage, about, from, held: if f.locked { "locked" } else { "" } });
    }
    // Not its command or address, which can hold more than is to be shown.
    if let Ok(d) = crate::dictation::Dictation::load(data_dir, admin) {
        let model = d.set.model.as_ref().map(|m| format!(" ({m})")).unwrap_or_default();
        let from = if d.administrators { "administrator" } else { "user" };
        push("dictation", d.to().map(|t| format!("{t}{model}")), from);
    }
    let known = |key: &str| ADDED.contains(&key) || ["model", "reviewer_model", "reviewer_guidance", "compaction_model", "compact_at", "fallback_models", "mode", "after_untrusted", "review_all", "own_copy", "no_push", "limits", "budgets", "flags", "dictation"].contains(&key) || key.starts_with("storage.");
    // The rest have one value from the user, or else from the administrator.
    for (key, _) in SETTINGS.iter().filter(|(k, _)| !known(k)) {
        let only_theirs = key.starts_with("approved.") || key.starts_with("telemetry.");
        let (user, set) = (at(&files[1].1, key).filter(|_| !admin.locked(key) && !only_theirs), at(&files[2].1, key));
        let empty = |v: &&Value| !matches!(v, Value::Table(t) if t.is_empty());
        match (user.filter(empty), set.filter(empty)) {
            (Some(v), _) => push(key, Some(text(v)), "user"),
            (None, v) => push(key, v.map(text), "administrator"),
        }
    }
    let left_out = settled.skipped.iter().map(|i| format!("{} {}: {}", i.kind, i.name, i.note.as_deref().unwrap_or("left out"))).collect();
    Ok(Effective { settings, left_out, features })
}

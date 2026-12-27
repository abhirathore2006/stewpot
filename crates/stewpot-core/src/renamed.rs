//! Names that settings and tools had before Stewpot took the words other tools use.
//!
//! Settings with an old name are refused with the new one: passed over, a lock or a rule of the
//! administrator would be off and nobody would know. Sessions, agents and schedules that are stored
//! go on: their rules are read with the new name.

use stewpot_policy::glob_match;

use crate::config::ConfigFile;
use crate::hooks::shared_match;

/// Settings, the old name first.
const SETTINGS: [(&str, &str); 2] = [("notices", "notifications"), ("outside_agents", "external_agents")];
/// Tools, the old name first.
const TOOLS: [(&str, &str); 6] = [
    ("core.board", "core.shared_tasks"),
    ("outside.permission", "external.permission"),
    ("outside.read", "external.read"),
    ("outside.write", "external.write"),
    ("outside.reported", "external.reported"),
    ("outside.send", "external.send"),
];

/// The new name of a setting, also of one below it such as `notices.web`.
pub(crate) fn setting(key: &str) -> Option<String> {
    SETTINGS.iter().find_map(|(old, new)| key.strip_prefix(old).filter(|r| r.is_empty() || r.starts_with('.')).map(|r| format!("{new}{r}")))
}

/// Refuse a file with an old setting, or one that locks or limits it.
pub(crate) fn settings(text: &str) -> Result<(), String> {
    // What is not TOML is reported by whoever reads it for good.
    let Ok(file) = toml::from_str::<toml::Table>(text) else { return Ok(()) };
    if let Some((old, new)) = file.keys().find_map(|k| Some((k, setting(k)?))) {
        return Err(format!("[{old}] is now called [{new}]; change the name in this file"));
    }
    let admin = file.get("admin").and_then(toml::Value::as_table);
    for list in ["locked", "limited"] {
        let keys = admin.and_then(|a| a.get(list)).and_then(toml::Value::as_array);
        if let Some((old, new)) = keys.into_iter().flatten().filter_map(toml::Value::as_str).find_map(|k| Some((k, setting(k)?))) {
            return Err(format!("[admin] {list} names {old:?}, which is now called {new:?}; change the name in this file"));
        }
    }
    Ok(())
}

/// The new name of the tool that only the old one fits, by any way of comparing.
fn stale(fits: impl Fn(&str) -> bool) -> Option<(&'static str, &'static str)> {
    TOOLS.into_iter().find(|(old, new)| fits(old) && !fits(new))
}

/// Refuse rules, hooks and lists that name a tool by its old name.
pub(crate) fn tools(cfg: &ConfigFile) -> Result<(), String> {
    use stewpot_protocol::MatcherSpec;
    let glob = |place: &str, p: &str| match stale(|t| glob_match(p, t)) {
        Some((old, new)) => Err(format!("{place}: the tool {old} is now called {new}, and {p:?} does not fit it; change the name in this file")),
        None => Ok(()),
    };
    for (place, rules) in [("[[deny]]", &cfg.deny), ("[[allow]]", &cfg.allow)] {
        for r in rules {
            if let MatcherSpec::Tool { tool } = &r.matcher {
                glob(place, tool)?;
            }
        }
    }
    cfg.guardrails.rules.iter().flat_map(|r| &r.tools).try_for_each(|t| glob("[[guardrails.rule]]", t))?;
    cfg.agents.iter().try_for_each(|(name, a)| a.tools.iter().try_for_each(|t| glob(&format!("[agents.{name}]"), t)))?;
    for m in cfg.hooks.iter().filter_map(|h| h.matcher.as_deref()) {
        glob("[[hooks]]", m)?;
        // Hooks with shared names compare in another way, and also with the name as models see it.
        if let Some((old, new)) = stale(|t| shared_match(Some(m), &[t.to_string(), t.replace('.', "__")])) {
            return Err(format!("[[hooks]]: the tool {old} is now called {new}, and {m:?} does not fit it; change the name in this file"));
        }
    }
    Ok(())
}

/// What a stored rule or list says, with the new name of a tool.
pub(crate) fn tool(pattern: &str) -> String {
    match stale(|t| glob_match(pattern, t)) {
        // All of an external agent's tools moved together, so this also holds for `outside.*`.
        Some(_) if pattern.starts_with("outside.") => pattern.replacen("outside", "external", 1),
        Some((_, new)) => new.to_string(),
        None => pattern.to_string(),
    }
}

/// The model of a stored session, which for an external agent began with `outside/`.
pub(crate) fn model<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let m: String = serde::Deserialize::deserialize(d)?;
    Ok(match m.strip_prefix("outside/") {
        Some(name) => format!("{}{name}", crate::external_agents::PREFIX),
        None => m,
    })
}

#[cfg(test)]
mod tests {
    use crate::admin::Admin;
    use crate::config::parse_config;

    /// An old name is never passed over: the file is refused, and says what to write.
    #[test]
    fn old_names_in_a_config_file_are_refused_with_the_new_one() {
        for (old, new) in [
            ("[notices]\nweb = true", "[notifications]"),
            ("[outside_agents.codex]\nenabled = true", "[external_agents]"),
            ("[admin]\nlocked = [\"notices\"]", "\"notifications\""),
            ("[admin]\nlocked = [\"mode\", \"notices.kinds\"]", "\"notifications.kinds\""),
            ("[admin]\nlimited = [\"outside_agents\"]", "\"external_agents\""),
            ("[[deny]]\nid = \"a\"\nmatch = \"tool\"\ntool = \"core.board\"", "core.shared_tasks"),
            ("[[deny]]\nid = \"a\"\nmatch = \"tool\"\ntool = \"core.b*\"", "core.shared_tasks"),
            ("[[deny]]\nid = \"a\"\nmatch = \"tool\"\ntool = \"outside.*\"", "external.permission"),
            ("[[allow]]\nid = \"a\"\nmatch = \"tool\"\ntool = \"core.board\"", "core.shared_tasks"),
            ("[[guardrails.rule]]\nname = \"a\"\nat = [\"call\"]\ntools = [\"core.board\"]\nwords = [\"x\"]\nthen = \"refuse\"", "core.shared_tasks"),
            ("[agents.a]\ndescription = \"a\"\ntools = [\"core.board\"]", "core.shared_tasks"),
            ("[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"core__board|core__edit\"\ncommand = \"true\"", "core.shared_tasks"),
            ("[[hooks]]\nevent = \"tool.before\"\nmatcher = \"core.board\"\ncommand = \"true\"", "core.shared_tasks"),
        ] {
            let why = parse_config(old, "here").unwrap_err();
            assert!(why.starts_with("here: ") && why.contains("now called") && why.contains(new), "{old}: {why}");
            // For the administrator's file that is an error, so no session starts without its limits.
            assert!(Admin::from_text(old, std::path::Path::new("here")).unwrap_err().contains(new), "{old}");
        }
        for fine in ["[[deny]]\nid = \"a\"\nmatch = \"tool\"\ntool = \"core.*\"", "[[deny]]\nid = \"a\"\nmatch = \"tool\"\ntool = \"*\"", "[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"core.*\"\ncommand = \"true\"", "[admin]\nlocked = [\"notifications\"]"] {
            parse_config(fine, "here").unwrap();
        }
    }

    #[test]
    fn stored_rules_go_on_with_the_new_name() {
        for (old, new) in [("core.board", "core.shared_tasks"), ("core.bo*", "core.shared_tasks"), ("outside.*", "external.*"), ("outside.send", "external.send"), ("core.*", "core.*"), ("core.edit", "core.edit")] {
            assert_eq!(super::tool(old), new);
        }
    }
}

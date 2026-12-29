//! Names that settings and tools had before Stewpot took the words other tools use.
//!
//! Settings with an old name are refused with the new one: passed over, a lock or a rule of the
//! administrator would be off and nobody would know. Sessions, agents and schedules that are stored
//! go on: their rules are read with the new name.

use stewpot_policy::glob_match;
use toml_edit::{value, DocumentMut, Item, Key, Value};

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
        return Err(format!("[{old}] is now called [{new}]; change the name in this file, or run `stewpot config migrate`"));
    }
    let admin = file.get("admin").and_then(toml::Value::as_table);
    for list in ["locked", "limited"] {
        let keys = admin.and_then(|a| a.get(list)).and_then(toml::Value::as_array);
        if let Some((old, new)) = keys.into_iter().flatten().filter_map(toml::Value::as_str).find_map(|k| Some((k, setting(k)?))) {
            return Err(format!("[admin] {list} names {old:?}, which is now called {new:?}; change the name in this file, or run `stewpot config migrate`"));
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
        Some((old, new)) => Err(format!("{place}: the tool {old} is now called {new}, and {p:?} does not fit it; change the name in this file, or run `stewpot config migrate`")),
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
            return Err(format!("[[hooks]]: the tool {old} is now called {new}, and {m:?} does not fit it; change the name in this file, or run `stewpot config migrate`"));
        }
    }
    Ok(())
}

/// Put `new` where `old` stands alone. In `mcp__outside__send_mail` it is part of the name of another tool.
fn whole(text: &str, old: &str, new: &str) -> String {
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let (mut out, mut rest) = (String::new(), text);
    while let Some(i) = rest.find(old) {
        let (before, after) = (&rest[..i], &rest[i + old.len()..]);
        // In a regular expression, `\\b` before a name is not a letter of it.
        let bare = before.strip_suffix("\\b").or(before.strip_suffix("\\B")).filter(|b| !b.ends_with('\\'));
        let last = if bare.is_some() { None } else { before.chars().next_back().or(out.chars().next_back()) };
        // `mcp.outside.send` and, in a regular expression, `mcp\\.outside\\.send`. A `.*` ends in another character.
        let alone = !last.is_some_and(|c| part(c) || c == '.') && !after.starts_with(part);
        out.push_str(before);
        out.push_str(if alone { new } else { old });
        rest = after;
    }
    out + rest
}

/// A config file with the new names in place of old ones, and what was changed. Comments and order stay.
pub(crate) fn migrate(text: &str) -> Result<(String, Vec<String>), String> {
    // The error of the parser would show the line, which can hold a password.
    let mut doc: DocumentMut = text.parse().map_err(|_| "it is not TOML")?;
    let mut did = vec![];
    for (old, new) in SETTINGS {
        let Some((key, item)) = doc.remove_entry(old) else { continue };
        if doc.contains_key(new) {
            return Err(format!("it has both [{old}] and [{new}], which are the same now; put them together by hand"));
        }
        let key = Key::new(new).with_leaf_decor(key.leaf_decor().clone()).with_dotted_decor(key.dotted_decor().clone());
        doc.insert_formatted(&key, item);
        did.push(format!("[{old}] is now [{new}]"));
    }
    let mut change = |v: Option<&mut Value>, new: &dyn Fn(&str) -> Option<String>| {
        let texts: Vec<&mut Value> = match v {
            Some(Value::Array(a)) => a.iter_mut().collect(),
            Some(v) => vec![v],
            None => vec![],
        };
        for v in texts {
            let Some((old, new)) = v.as_str().and_then(|o| Some((o.to_string(), new(o)?))).filter(|(o, n)| o != n) else { continue };
            did.push(format!("{old:?} is now {new:?}"));
            let decor = v.decor().clone();
            *v = Value::from(new);
            *v.decor_mut() = decor;
        }
    };
    if let Some(admin) = doc.get_mut("admin").and_then(Item::as_table_like_mut) {
        for list in ["locked", "limited"] {
            change(admin.get_mut(list).and_then(Item::as_value_mut), &setting);
        }
    }
    let new_tool = |t: &str| Some(tool(t));
    // Names between other things, such as `core__board|core__edit`.
    let new_matcher = |m: &str| {
        let forms = |t: &str| [t.to_string(), t.replace('.', "__"), t.replace('.', "\\.")];
        Some(TOOLS.iter().fold(m.to_string(), |m, (old, new)| forms(old).iter().zip(forms(new)).fold(m, |m, (o, n)| whole(&m, o, &n))))
    };
    for (list, field) in [("deny", "tool"), ("allow", "tool"), ("hooks", "matcher")] {
        for t in doc.get_mut(list).and_then(Item::as_array_of_tables_mut).into_iter().flat_map(|a| a.iter_mut()) {
            change(t.get_mut(field).and_then(Item::as_value_mut), if field == "tool" { &new_tool } else { &new_matcher });
        }
    }
    let rules = doc.get_mut("guardrails").and_then(Item::as_table_like_mut).and_then(|g| g.get_mut("rule")).and_then(Item::as_array_of_tables_mut);
    for t in rules.into_iter().flat_map(|a| a.iter_mut()) {
        change(t.get_mut("tools").and_then(Item::as_value_mut), &new_tool);
    }
    for (_, a) in doc.get_mut("agents").and_then(Item::as_table_like_mut).into_iter().flat_map(|t| t.iter_mut()) {
        change(a.as_table_like_mut().and_then(|a| a.get_mut("tools")).and_then(Item::as_value_mut), &new_tool);
    }
    if !did.is_empty() && doc.contains_key("version") {
        doc["version"] = value(i64::from(crate::config::CONFIG_VERSION));
    }
    Ok((doc.to_string(), did))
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

    /// STB-9: a file of an earlier version is brought up to date, and nothing else in it changes.
    #[test]
    fn a_config_file_is_migrated_with_its_comments() {
        let old = "# mine\nversion = 1 \nmodel = \"a/b\" # fast\n\n# told\n[notices]\nweb = true # yes\n\n[admin]\nlocked = [\"mode\", \"notices.kinds\"]\n\n[[deny]]\nid = \"a\" # first\nmatch = \"tool\"\ntool = \"outside.*\" # all\n\n[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"core__board|core__edit\"\ncommand = \"true\"\n\n[agents.a]\ndescription = \"a\"\ntools = [\"core.read\", \"core.board\"]\n\n[[guardrails.rule]]\nname = \"a\"\nat = [\"call\"]\ntools = [\"core.board\"]\nwords = [\"x\"]\nthen = \"refuse\"\n";
        assert!(parse_config(old, "t").unwrap_err().contains("stewpot config migrate"));
        let (new, did) = super::migrate(old).unwrap();
        let wanted = old.replace("version = 1 ", "version = 2 ").replace("[notices]", "[notifications]").replace("notices.kinds", "notifications.kinds").replace("outside.*", "external.*").replace("core__board", "core__shared_tasks").replace("core.board", "core.shared_tasks");
        assert_eq!((new.replace("version = 2\n", "version = 2 \n"), did.len()), (wanted, 6), "{did:?}");
        parse_config(&new, "t").unwrap();
        assert_eq!(super::migrate(&new).unwrap(), (new.clone(), vec![]));
        for m in ["mcp__outside__send_mail", "mcp__outside__send", "mcp.outside.send", "core__board_two", "mcp__core__board"] {
            let text = format!("[[hooks]]\nevent = \"PreToolUse\"\nmatcher = \"{m}\"\ncommand = \"c\"\n");
            assert_eq!(super::migrate(&text).unwrap(), (text, vec![]));
        }
        assert_eq!(super::whole(r"\bcore__board\b", "core__board", "x"), r"\bx\b");
        assert_eq!(super::whole("a|core__board|core__board.*", "core__board", "x"), "a|x|x.*");
        assert!(super::migrate("[notices]\nweb = true\n[notifications]\nweb = false").unwrap_err().contains("by hand"));
        assert!(!super::migrate("password = \"hunter2").unwrap_err().contains("hunter2"));
    }

    #[test]
    fn stored_rules_go_on_with_the_new_name() {
        for (old, new) in [("core.board", "core.shared_tasks"), ("core.bo*", "core.shared_tasks"), ("outside.*", "external.*"), ("outside.send", "external.send"), ("core.*", "core.*"), ("core.edit", "core.edit")] {
            assert_eq!(super::tool(old), new);
        }
    }
}

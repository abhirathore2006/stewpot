//! `/limits` and `/rules`: the budgets and rules of the session itself, shown and changed while it goes on.

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use stewpot_protocol::{ConfigGetResult, RuleSpec};

use crate::schedules::{parse_rule, rule};

/// What each limit is called here, and what one and more of it are.
const LIMITS: &[(&str, &str, [&str; 2])] = &[
    ("cost", "max_cost_usd", ["US dollar", "US dollars"]),
    ("tokens", "max_tokens", ["token", "tokens"]),
    ("turns", "max_turns", ["turn", "turns"]),
    ("steps", "max_steps_per_turn", ["step in a turn", "steps in a turn"]),
    ("seconds", "max_wall_secs", ["second for a turn", "seconds for a turn"]),
];

pub fn limit_rows(now: &ConfigGetResult) -> Result<Vec<(String, String)>> {
    let b = serde_json::to_value(&now.budgets)?;
    Ok(LIMITS.iter().map(|(name, key, unit)| (name.to_string(), b.get(*key).map_or("no limit".into(), |v| said(v, unit)))).collect())
}

/// The number as people write it: `3 US dollars` and not `3.0`.
fn said(v: &Value, [one, more]: &[&str; 2]) -> String {
    let n = v.as_f64().map_or_else(|| v.to_string(), |n| n.to_string());
    format!("{n} {}", if n == "1" { one } else { more })
}

/// The budgets after `cost=5 tokens=none`. What it does not name stays.
pub fn new_limits(now: &ConfigGetResult, arg: &str) -> Result<Value> {
    let mut b = serde_json::to_value(&now.budgets)?;
    for part in arg.split_whitespace() {
        let known = || anyhow!("write it like /limits cost=5 tokens=200000, or none to lift one. There are {}", LIMITS.iter().map(|l| l.0).collect::<Vec<_>>().join(", "));
        let (name, value) = part.split_once('=').ok_or_else(known)?;
        let (_, key, _) = LIMITS.iter().find(|l| l.0 == name).ok_or_else(known)?;
        b[*key] = match value {
            "none" => Value::Null,
            v if *key == "max_cost_usd" => json!(v.trim_start_matches('$').parse::<f64>().ok().filter(|v| *v > 0.0 && v.is_finite()).ok_or_else(known)?),
            v => json!(v.replace(['_', ','], "").parse::<u32>().ok().filter(|v| *v > 0).ok_or_else(known)?),
        };
    }
    Ok(b)
}

pub fn rule_rows(now: &ConfigGetResult) -> Vec<(String, String)> {
    let all = now.deny.iter().map(|r| ("never", r)).chain(now.allow.iter().map(|r| ("without asking", r)));
    all.enumerate().map(|(i, (kind, r))| (format!("{}. {kind}", i + 1), rule(r))).collect()
}

/// The rules after `deny read:workspace/*.env`, `allow command:cargo test` or `remove 2`: which list, and all that is in it.
pub fn new_rules(now: &ConfigGetResult, arg: &str) -> Result<(&'static str, Vec<RuleSpec>)> {
    let (what, rest) = arg.split_once(' ').map_or((arg, ""), |(a, b)| (a, b.trim()));
    let (mut deny, mut allow) = (now.deny.clone(), now.allow.clone());
    let id = || (1..).map(|n| format!("session.{n}")).find(|id| deny.iter().chain(&allow).all(|r| r.id != *id)).unwrap_or_default();
    match what {
        "deny" => {
            deny.push(parse_rule(id(), rest)?);
            Ok(("deny", deny))
        }
        "allow" => {
            allow.push(parse_rule(id(), rest)?);
            Ok(("allow", allow))
        }
        "remove" => match rest.parse::<usize>().ok().and_then(|n| n.checked_sub(1)) {
            Some(n) if n < deny.len() => {
                deny.remove(n);
                Ok(("deny", deny))
            }
            Some(n) if n < deny.len() + allow.len() => {
                allow.remove(n - deny.len());
                Ok(("allow", allow))
            }
            _ => bail!("say which one, by its number in /rules"),
        },
        _ => bail!("write it like /rules deny read:workspace/*.env, /rules allow command:cargo test or /rules remove 1"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> ConfigGetResult {
        serde_json::from_value(json!({"sources": [], "mode": "manual", "model": "a/b", "flags": [], "budgets": {"max_tokens": 9, "max_age_secs": 60},
            "deny": [{"id": "session.1", "match": "read", "path": "/x"}], "allow": [{"id": "session.3", "match": "tool", "tool": "core.edit"}]})).unwrap()
    }

    #[test]
    fn a_limit_is_changed_and_the_others_stay() {
        assert_eq!(new_limits(&now(), "cost=$2.5 turns=1_000").unwrap(), json!({"max_tokens": 9, "max_age_secs": 60, "max_cost_usd": 2.5, "max_turns": 1000}));
        assert_eq!(new_limits(&now(), "tokens=none").unwrap()["max_tokens"], Value::Null);
        for bad in ["cost", "cost=0", "cost=-1", "cost=inf", "tokens=1.5", "money=3"] {
            assert!(new_limits(&now(), bad).unwrap_err().to_string().contains("cost=5"), "{bad}");
        }
        assert_eq!(limit_rows(&now()).unwrap()[..2], [("cost".to_string(), "no limit".to_string()), ("tokens".into(), "9 tokens".into())]);
        let mut p = now();
        (p.budgets.max_cost_usd, p.budgets.max_steps_per_turn) = (Some(3.0), Some(1));
        let rows = limit_rows(&p).unwrap();
        assert_eq!((rows[0].1.as_str(), rows[3].1.as_str()), ("3 US dollars", "1 step in a turn"));
        p.budgets.max_cost_usd = Some(0.25);
        assert_eq!(limit_rows(&p).unwrap()[0].1, "0.25 US dollars");
    }

    #[test]
    fn rules_are_added_and_taken_away_by_number() {
        assert_eq!(rule_rows(&now()), [("1. never".to_string(), "read:/x".to_string()), ("2. without asking".into(), "tool:core.edit".into())]);
        let (list, rules) = new_rules(&now(), "deny command:git push").unwrap();
        assert_eq!((list, rules.len(), rules[1].id.as_str(), rule(&rules[1]).as_str()), ("deny", 2, "session.2", "command:git push"));
        let (list, rules) = new_rules(&now(), "allow host:example.com").unwrap();
        assert_eq!((list, rules.len()), ("allow", 2));
        assert_eq!((new_rules(&now(), "remove 1").unwrap(), new_rules(&now(), "remove 2").unwrap()), (("deny", vec![]), ("allow", vec![])));
        for bad in ["remove 0", "remove 3", "remove", "deny", "deny git push", "git"] {
            assert!(new_rules(&now(), bad).is_err(), "{bad}");
        }
    }
}

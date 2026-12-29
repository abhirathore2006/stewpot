//! Which function of the SDKs calls which method. The names follow from the names of the methods, so a new
//! method has its function in all three SDKs as soon as `cargo xtask sdk` runs.
//!
//! `schedule/create` is `client.schedules.create(...)`. A method that needs a `session_id` is there a second time
//! on a session, which fills it in: `task/cancel` is `client.tasks.cancel(...)` and `session.tasks.cancel(...)`.

use anyhow::{ensure, Result};
use std::collections::BTreeSet;

use super::{Field, MethodDef, Model, Shape, Ty};

/// Methods without a function of their own, and what does their work.
pub const LEFT_OUT: &[(&str, &str)] = &[
    ("initialize", "`spawn` and `connect` do it, and keep the result as `info`"),
    ("events/subscribe", "`session.events()` does it, and gives a stream"),
    ("tool/register", "`session.registerTool()` does it, and then answers the calls"),
    ("tool/result", "the SDK sends it when the function of a tool is done"),
    ("hook/register", "`session.addHook()` does it, and then asks your function"),
    ("hook/unregister", "`session.removeHook()` does it, and forgets your function"),
    ("hook/result", "the SDK sends it when the function of a hook is done"),
    ("program/serve", "`client.serve()` does it, and then asks your functions"),
];

/// Written by hand on the client, because they return a session to work with and not its description.
pub const BY_HAND_ON_CLIENT: &[&str] = &["session/create", "session/resume", "session/fork"];

/// Written by hand on a session, because they do more than the call: they keep its description up to date,
/// end its streams, or take a file.
pub const BY_HAND_ON_SESSION: &[&str] =
    &["turn/send", "turn/steer", "turn/interrupt", "mode/set", "session/close", "session/delete", "session/fork", "session/set_model"];

/// Names that would not read well.
const NAMES: &[(&str, &str)] = &[
    ("turn/send", "sessions.send"),
    ("turn/steer", "sessions.steer"),
    ("turn/interrupt", "sessions.interrupt"),
    ("mode/set", "sessions.set_mode"),
    ("events/read", "sessions.read_events"),
    // `try` is a word of two of the languages.
    ("guardrails/try", "guardrails.check"),
    ("masking/try", "masking.check"),
];

/// Namespaces that have no plural.
const ONE: &[&str] = &["memory", "policy", "config", "telemetry", "mcp", "review", "untrusted", "scratch", "masking", "usage", "context", "inbox", "dictation"];

/// A function of the SDKs.
#[derive(Clone, Debug)]
pub struct Func {
    /// `schedules`, in snake case. `sessions` for what is on a session itself.
    pub group: String,
    /// `set_lead`, in snake case.
    pub name: String,
    pub method: MethodDef,
    /// Its parameters, without `idempotency_key`.
    pub fields: Vec<Field>,
    /// It takes an `idempotency_key`.
    pub key: bool,
    /// It needs a session, so it is on a session too.
    pub on_session: bool,
}

impl Func {
    pub fn void(&self) -> bool {
        self.method.result == "Empty"
    }

    /// Parameters for the function of a session.
    pub fn without_session(&self) -> Vec<Field> {
        self.fields.iter().filter(|f| f.name != "session_id").cloned().collect()
    }

    pub fn by_hand_on_client(&self) -> bool {
        BY_HAND_ON_CLIENT.contains(&self.method.name.as_str())
    }

    pub fn by_hand_on_session(&self) -> bool {
        BY_HAND_ON_SESSION.contains(&self.method.name.as_str())
    }

    /// `client.schedules.create` or `session.schedules.create`, without the first word.
    pub fn path(&self, on_session: bool, case: fn(&str) -> String) -> String {
        match on_session && self.group == "sessions" {
            true => case(&self.name),
            false => format!("{}.{}", case(&self.group), case(&self.name)),
        }
    }

    /// The one sentence, the scope and the wire name.
    pub fn words(&self) -> Vec<String> {
        let mut out: Vec<String> = self.method.about.clone().into_iter().collect();
        let scope = self.method.scope.as_deref().unwrap_or("no");
        out.push(format!("`{}`, needs the `{scope}` scope.", self.method.name));
        out
    }
}

/// The one parameter that has to be given, if it is a text: then the function also takes it alone.
pub fn alone<'a>(m: &Model, fields: &'a [Field]) -> Option<&'a Field> {
    let mut needed = fields.iter().filter(|f| f.required);
    match (needed.next(), needed.next()) {
        (Some(f), None) if is_text(m, &f.ty) => Some(f),
        _ => None,
    }
}

fn is_text(m: &Model, t: &Ty) -> bool {
    match t {
        Ty::Str => true,
        Ty::Ref(r) => matches!(m.def(r).map(|d| &d.shape), Some(Shape::Enum(_) | Shape::Alias(Ty::Str))),
        _ => false,
    }
}

/// `external_agent` is `external_agents`, `copy` is `copies`, and what ends in `s` stays.
fn plural(ns: &str) -> String {
    match ns.strip_suffix('y') {
        _ if ONE.contains(&ns) || ns.ends_with('s') => ns.to_owned(),
        Some(stem) => format!("{stem}ies"),
        None => format!("{ns}s"),
    }
}

/// `set_lead` as `setLead`.
pub fn camel(s: &str) -> String {
    let mut out = String::new();
    for (i, part) in s.split('_').enumerate() {
        match part.split_at_checked(1).filter(|_| i > 0) {
            Some((first, rest)) => out += &(first.to_uppercase() + rest),
            None => out += part,
        }
    }
    out
}

pub fn snake(s: &str) -> String {
    s.to_owned()
}

/// Every function, by group and in the order of the schema.
pub fn functions(m: &Model) -> Result<Vec<Func>> {
    let mut out = vec![];
    let mut seen = BTreeSet::new();
    for (name, _) in LEFT_OUT {
        ensure!(m.methods.iter().any(|x| x.name == *name), "{name} is left out of the SDKs, but there is no such method");
    }
    for me in m.methods.iter().filter(|me| !LEFT_OUT.iter().any(|(n, _)| *n == me.name)) {
        let (group, name) = match NAMES.iter().find(|(n, _)| *n == me.name) {
            Some((_, path)) => path.split_once('.').map(|(g, n)| (g.to_owned(), n.to_owned())).expect("a group and a name"),
            None => me.name.split_once('/').map(|(ns, verb)| (plural(ns), verb.to_owned())).unwrap_or_else(|| ("sessions".into(), me.name.clone())),
        };
        ensure!(seen.insert((group.clone(), name.clone())), "two methods would be {group}.{name}: give {} a name in api.rs", me.name);
        let Some(Shape::Object(fields)) = m.def(&me.params).map(|d| &d.shape) else { anyhow::bail!("{}: its parameters are not an object", me.name) };
        let key = me.keyed || fields.iter().any(|f| f.name == "idempotency_key");
        let fields: Vec<Field> = fields.iter().filter(|f| f.name != "idempotency_key").cloned().collect();
        let on_session = fields.iter().any(|f| f.name == "session_id" && f.required);
        out.push(Func { group, name, method: me.clone(), fields, key, on_session });
    }
    out.sort_by(|a, b| a.group.cmp(&b.group));
    Ok(out)
}

/// The groups, each with its functions.
pub fn groups(all: &[Func]) -> Vec<(&str, Vec<&Func>)> {
    let mut out: Vec<(&str, Vec<&Func>)> = vec![];
    for f in all {
        match out.last_mut() {
            Some((g, list)) if *g == f.group => list.push(f),
            _ => out.push((&f.group, vec![f])),
        }
    }
    out
}

/// A group as the name of a type: `SharedTasks`.
pub fn type_name(group: &str) -> String {
    super::pascal(group)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_from_the_methods() {
        assert_eq!(["schedule", "copy", "memory", "flags", "external_agent", "policy"].map(plural), ["schedules", "copies", "memory", "flags", "external_agents", "policy"]);
        assert_eq!(["set_lead", "list", "external_agents"].map(camel), ["setLead", "list", "externalAgents"]);
    }

    #[test]
    fn every_method_has_a_function_or_a_reason() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let doc = serde_json::from_str(&std::fs::read_to_string(root.join("schema/stewpot.schema.json")).unwrap()).unwrap();
        let m = super::super::parse(&doc).unwrap();
        let all = functions(&m).unwrap();
        assert_eq!(all.len() + LEFT_OUT.len(), m.methods.len());
        for n in BY_HAND_ON_CLIENT.iter().chain(BY_HAND_ON_SESSION).chain(NAMES.iter().map(|(n, _)| n)) {
            assert!(all.iter().any(|f| f.method.name == *n), "there is no method {n}");
        }
        assert!(all.iter().any(|f| f.on_session && f.path(true, camel) == "tasks.cancel" && f.path(false, camel) == "tasks.cancel"));
        assert!(all.iter().any(|f| f.on_session && f.path(true, camel) == "setMode" && f.path(false, camel) == "sessions.setMode"));
    }
}

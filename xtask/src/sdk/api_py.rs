//! `_api.py`: a class with typed functions for each group of methods.

use std::collections::BTreeSet;
use std::fmt::Write;

use anyhow::Result;

use super::api::{self, alone, snake, Func, LEFT_OUT};
use super::py::{docstring, is_ident, lit, ty};
use super::{Field, Model, Ty};

/// The name of a parameter: `from` is a word of the language.
fn arg(name: &str) -> String {
    if is_ident(name) { name.to_owned() } else { format!("{name}_") }
}

fn function(out: &mut String, m: &Model, f: &Func, on_session: bool, used: &mut BTreeSet<String>) {
    let fields: Vec<Field> = if on_session { f.without_session() } else { f.fields.clone() };
    fields.iter().for_each(|x| x.ty.refs(used));
    let one = alone(m, &fields).map(|f| f.name.clone());
    let mut args = vec!["self".to_owned()];
    args.extend(fields.iter().filter(|f| Some(&f.name) == one.as_ref()).map(|f| format!("{}: {}", arg(&f.name), ty(&f.ty, false))));
    let mut named: Vec<String> = fields.iter().filter(|f| f.required && Some(&f.name) != one.as_ref()).map(|f| format!("{}: {}", arg(&f.name), ty(&f.ty, false))).collect();
    named.extend(fields.iter().filter(|f| !f.required).map(|f| {
        let t = match &f.ty {
            t @ (Ty::Nullable(_) | Ty::Any) => ty(t, false),
            t => format!("Optional[{}]", ty(t, false)),
        };
        format!("{}: {t} = None", arg(&f.name))
    }));
    if f.key {
        named.push("idempotency_key: Optional[str] = None".into());
    }
    if !named.is_empty() {
        args.push("*".into());
        args.extend(named);
    }
    let result = if f.void() { "None" } else { f.method.result.as_str() };
    if !f.void() {
        used.insert(f.method.result.clone());
    }
    let name = if is_ident(&f.name) { f.name.clone() } else { format!("{}_", f.name) };
    let head = format!("    async def {name}({}) -> {result}:", args.join(", "));
    if head.len() <= 140 {
        let _ = writeln!(out, "{head}");
    } else {
        let _ = writeln!(out, "    async def {name}(\n        {},\n    ) -> {result}:", args.join(",\n        "));
    }
    docstring(out, &Some(f.words().join("\n")), "        ");
    // What has to be given is sent as it is, and what is optional only when it was given.
    let mut given: Vec<String> = if on_session { vec!["\"session_id\": self._id".into()] } else { vec![] };
    given.extend(fields.iter().filter(|f| f.required).map(|f| format!("{}: {}", lit(&f.name), arg(&f.name))));
    let mut maybe: Vec<String> = fields.iter().filter(|f| !f.required).map(|f| format!("{}: {}", lit(&f.name), arg(&f.name))).collect();
    if f.key {
        maybe.push("\"idempotency_key\": idempotency_key".into());
    }
    let mut params = format!("{{{}}}", given.join(", "));
    if !maybe.is_empty() {
        params = match given.is_empty() {
            true => format!("_given({{{}}})", maybe.join(", ")),
            false => format!("{{{}, **_given({{{}}})}}", given.join(", "), maybe.join(", ")),
        };
    }
    let call = format!("await self._client.request({}, {params})", lit(&f.method.name));
    let _ = match f.void() {
        true => writeln!(out, "        {call}\n"),
        false => writeln!(out, "        return cast({result}, {call})\n"),
    };
}

fn end(out: &mut String) {
    out.truncate(out.trim_end().len());
    out.push_str("\n\n\n");
}

pub fn render(m: &Model) -> Result<String> {
    let all = api::functions(m)?;
    let groups = api::groups(&all);
    let mut used = BTreeSet::new();
    let mut body = String::new();
    for (group, list) in &groups {
        let name = api::type_name(group);
        // `client.sessions` gets the functions that return a session by hand, in client.py.
        let class = if *group == "sessions" { "SessionsBase".to_owned() } else { name.clone() };
        let _ = writeln!(body, "class {class}:\n    \"\"\"``client.{group}``\"\"\"\n\n    def __init__(self, client: Caller) -> None:\n        self._client = client\n");
        for f in list.iter().filter(|f| !f.by_hand_on_client()) {
            function(&mut body, m, f, false, &mut used);
        }
        end(&mut body);
        let own: Vec<_> = list.iter().filter(|f| f.on_session && *group != "sessions").collect();
        if !own.is_empty() {
            let _ = writeln!(body, "class Session{name}:\n    \"\"\"``session.{group}``\"\"\"\n\n    def __init__(self, client: Caller, session_id: str) -> None:\n        self._client = client\n        self._id = session_id\n");
            for f in own {
                function(&mut body, m, f, true, &mut used);
            }
            end(&mut body);
        }
    }

    body.push_str("class ClientApi:\n    \"\"\"The groups of a client.\"\"\"\n\n    def _groups(self, client: Caller) -> None:\n");
    for (group, _) in groups.iter().filter(|(g, _)| *g != "sessions") {
        let _ = writeln!(body, "        self.{group} = {}(client)", api::type_name(group));
    }
    body.push_str("\n\nclass SessionApi:\n    \"\"\"What a session can do, besides what ``Session`` adds.\"\"\"\n\n    _client: Caller\n    _id: str\n\n");
    body.push_str("    def _groups(self, client: Caller, session_id: str) -> None:\n");
    for (group, _) in groups.iter().filter(|(g, l)| *g != "sessions" && l.iter().any(|f| f.on_session)) {
        let _ = writeln!(body, "        self.{group} = Session{}(client, session_id)", api::type_name(group));
    }
    body.push('\n');
    for f in all.iter().filter(|f| f.group == "sessions" && f.on_session && !f.by_hand_on_session()) {
        function(&mut body, m, f, true, &mut used);
    }
    end(&mut body);

    body.push_str("#: The function of each method: on a client, and on a session for those that need one.\nFUNCTIONS: Dict[str, Tuple[str, Optional[str]]] = {\n");
    for f in &all {
        let session = if f.on_session { lit(&f.path(true, snake)) } else { "None".into() };
        let _ = writeln!(body, "    {}: ({}, {session}),", lit(&f.method.name), lit(&f.path(false, snake)));
    }
    body.push_str("}\n\n#: Methods without a function of their own, and what does their work.\nLEFT_OUT: Dict[str, str] = {\n");
    for (n, why) in LEFT_OUT {
        let _ = writeln!(body, "    {}: {},", lit(n), lit(why));
    }
    body.push_str("}\n");

    let mut out = String::from("# Generated by `cargo xtask sdk` from schema/stewpot.schema.json. Do not edit.\n\"\"\"Typed functions for every method, by group.\"\"\"\n\nfrom __future__ import annotations\n\n");
    out.push_str("from typing import Any, Dict, List, Mapping, Optional, Protocol, Tuple, cast\n\nfrom ._generated import (\n");
    for n in &used {
        let _ = writeln!(out, "    {n},");
    }
    out.push_str(")\n\n\nclass Caller(Protocol):\n    \"\"\"Something that can call methods.\"\"\"\n\n    async def request(self, method: Any, params: Any = None) -> Any: ...\n\n\n");
    out.push_str("def _given(params: Mapping[str, Any]) -> Dict[str, Any]:\n    \"\"\"The optional parameters that were given.\"\"\"\n    return {k: v for k, v in params.items() if v is not None}\n\n\n");
    Ok(out + &body)
}

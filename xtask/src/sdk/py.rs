//! Python renderer: `TypedDict` classes and `Literal` unions, importable on
//! Python 3.9+ with the standard library only.
//!
//! Optional keys use the split-class idiom (`class X(_XRequired, total=False)`)
//! because `NotRequired` needs Python 3.11. A field whose name is not a Python
//! identifier (such as `from`) goes in a functional-syntax `TypedDict` part that
//! the class inherits from.

use std::fmt::Write;

use anyhow::{ensure, Result};

use super::{Def, Field, Model, Shape, Ty};

const KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or",
    "pass", "raise", "return", "try", "while", "with", "yield",
];

/// Names the generated module defines or imports itself.
const RESERVED: &[&str] = &[
    "Any", "Dict", "List", "Literal", "NamedTuple", "Optional", "Tuple", "TypedDict", "Union", "overload", "MethodSpec",
    "METHODS", "NOTIFICATIONS", "TypedRequests", "PROTOCOL_VERSION", "EVENT_TYPES", "EventType",
];

pub(super) fn lit(s: &str) -> String {
    serde_json::to_string(s).expect("strings serialise")
}

pub(super) fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
        && !KEYWORDS.contains(&s)
}

/// Render a type. `quote` wraps references in quotes, for expressions that are
/// evaluated at import time (aliases), where later definitions are not yet bound.
pub(super) fn ty(t: &Ty, quote: bool) -> String {
    match t {
        Ty::Any => "Any".into(),
        Ty::Null => "None".into(),
        Ty::Bool => "bool".into(),
        Ty::Int => "int".into(),
        Ty::Num => "float".into(),
        Ty::Str => "str".into(),
        Ty::Lit(s) => format!("Literal[{}]", lit(s)),
        Ty::Ref(r) if quote => lit(r),
        Ty::Ref(r) => r.clone(),
        Ty::Array(inner) => format!("List[{}]", ty(inner, quote)),
        Ty::Map(inner) => format!("Dict[str, {}]", ty(inner, quote)),
        Ty::Union(ts) if ts.iter().all(|t| matches!(t, Ty::Lit(_))) => {
            let vals: Vec<String> = ts.iter().map(|t| if let Ty::Lit(s) = t { lit(s) } else { unreachable!() }).collect();
            format!("Literal[{}]", vals.join(", "))
        }
        Ty::Union(ts) => format!("Union[{}]", ts.iter().map(|t| ty(t, quote)).collect::<Vec<_>>().join(", ")),
        Ty::Nullable(inner) => format!("Optional[{}]", ty(inner, quote)),
    }
}

pub(super) fn docstring(out: &mut String, doc: &Option<String>, indent: &str) {
    let Some(d) = doc else { return };
    let d = d.replace('\\', "\\\\").replace("\"\"\"", "\\\"\\\"\\\"");
    let lines: Vec<&str> = d.lines().collect();
    if lines.len() == 1 {
        let _ = writeln!(out, "{indent}\"\"\"{}\"\"\"", lines[0]);
    } else {
        let _ = writeln!(out, "{indent}\"\"\"{}", lines[0]);
        for l in &lines[1..] {
            if l.is_empty() {
                out.push('\n');
            } else {
                let _ = writeln!(out, "{indent}{l}");
            }
        }
        let _ = writeln!(out, "{indent}\"\"\"");
    }
}

fn comment(out: &mut String, doc: &Option<String>, indent: &str, marker: &str) {
    if let Some(d) = doc {
        for l in d.lines() {
            let _ = writeln!(out, "{indent}{marker}{}{l}", if l.is_empty() { "" } else { " " });
        }
    }
}

/// A `TypedDict` part in functional syntax, for keys that are not identifiers.
fn functional_part(out: &mut String, name: &str, fields: &[Field], total: bool) {
    let _ = writeln!(out, "{name} = TypedDict(\n    {},\n    {{", lit(name));
    for f in fields {
        comment(out, &f.doc, "        ", "#");
        let _ = writeln!(out, "        {}: {},", lit(&f.name), lit(&ty(&f.ty, false)));
    }
    let _ = writeln!(out, "    }},{}\n)\n\n", if total { "" } else { "\n    total=False," });
}

fn class_part(out: &mut String, name: &str, fields: &[Field], total: bool) {
    let _ = writeln!(out, "class {name}(TypedDict{}):", if total { "" } else { ", total=False" });
    class_fields(out, fields);
    out.push_str("\n\n");
}

fn class_fields(out: &mut String, fields: &[Field]) {
    for (i, f) in fields.iter().enumerate() {
        if i > 0 && f.doc.is_some() {
            out.push('\n');
        }
        comment(out, &f.doc, "    ", "#:");
        let _ = writeln!(out, "    {}: {}", f.name, ty(&f.ty, false));
    }
}

/// Emit a `TypedDict` named `name` with `bases`, required and optional fields.
fn typed_dict(out: &mut String, name: &str, doc: &Option<String>, bases: &[String], fields: &[Field]) {
    let required: Vec<Field> = fields.iter().filter(|f| f.required).cloned().collect();
    let optional: Vec<Field> = fields.iter().filter(|f| !f.required).cloned().collect();
    let groups: Vec<(Vec<Field>, bool)> =
        [(required, true), (optional, false)].into_iter().filter(|(fs, _)| !fs.is_empty()).collect();
    // The first group whose keys are all identifiers goes in the class body; the
    // others become parts the class inherits from.
    let body = groups.iter().position(|(fs, _)| fs.iter().all(|f| is_ident(&f.name)));
    let mut all_bases: Vec<String> = bases.to_vec();
    for (i, (fs, total)) in groups.iter().enumerate() {
        if Some(i) == body {
            continue;
        }
        let part = format!("_{name}{}", if *total { "Required" } else { "Optional" });
        if fs.iter().all(|f| is_ident(&f.name)) {
            class_part(out, &part, fs, *total);
        } else {
            functional_part(out, &part, fs, *total);
        }
        all_bases.push(part);
    }
    if all_bases.is_empty() {
        all_bases.push("TypedDict".into());
    }
    let total_kw = match body {
        Some(i) if !groups[i].1 => ", total=False",
        _ => "",
    };
    let _ = writeln!(out, "class {name}({}{total_kw}):", all_bases.join(", "));
    docstring(out, doc, "    ");
    match body {
        Some(i) => {
            if doc.is_some() {
                out.push('\n');
            }
            class_fields(out, &groups[i].0);
        }
        None if doc.is_none() => out.push_str("    pass\n"),
        None => {}
    }
    out.push_str("\n\n");
}

fn def(out: &mut String, d: &Def) {
    match &d.shape {
        Shape::Alias(t) => {
            comment(out, &d.doc, "", "#");
            let _ = writeln!(out, "{} = {}\n\n", d.name, ty(t, true));
        }
        Shape::Enum(values) => {
            comment(out, &d.doc, "", "#");
            let _ = writeln!(out, "{} = Literal[", d.name);
            for (v, vdoc) in values {
                let c = vdoc.as_ref().map(|c| format!("  # {}", c.lines().next().unwrap_or(""))).unwrap_or_default();
                let _ = writeln!(out, "    {},{c}", lit(v));
            }
            let _ = writeln!(out, "]\n\n");
        }
        Shape::Object(fs) => typed_dict(out, &d.name, &d.doc, &[], fs),
        Shape::Tagged { tag, base, variants } => {
            let bases = if base.is_empty() {
                vec![]
            } else {
                typed_dict(out, &d.base_name(), &Some(format!("Fields every ``{}`` carries.", d.name)), &[], base);
                vec![d.base_name()]
            };
            for v in variants {
                let mut fields =
                    vec![Field { name: tag.clone(), ty: Ty::Lit(v.tag_value.clone()), required: true, doc: None, format: None, default: None }];
                fields.extend(v.fields.iter().cloned());
                typed_dict(out, &v.name, &v.doc, &bases, &fields);
            }
            comment(out, &d.doc, "", "#");
            let _ = writeln!(out, "{} = Union[", d.name);
            for v in variants {
                let _ = writeln!(out, "    {},", lit(&v.name));
            }
            let _ = writeln!(out, "]\n\n");
        }
    }
}

pub fn render(m: &Model) -> Result<String> {
    for d in &m.defs {
        ensure!(!RESERVED.contains(&d.name.as_str()), "definition {} clashes with a name the Python module uses", d.name);
    }
    let mut out = String::new();
    out.push_str("# Generated by `cargo xtask sdk` from schema/stewpot.schema.json. Do not edit.\n");
    out.push_str("\"\"\"Protocol types for the Stewpot client protocol.\"\"\"\n\n");
    out.push_str("from __future__ import annotations\n\n");
    out.push_str(
        "from typing import Any, Dict, List, Literal, NamedTuple, Optional, Tuple, TypedDict, Union, overload\n\n",
    );
    let _ = writeln!(out, "#: Protocol version these types describe (SDK-10).");
    let _ = writeln!(out, "PROTOCOL_VERSION = {}\n\n", lit(&m.protocol_version));
    for d in &m.defs {
        def(&mut out, d);
    }

    let _ = writeln!(out, "#: Every event type this protocol version defines. Unknown types must be skipped (PROTO-4).");
    let _ = writeln!(out, "EVENT_TYPES: Tuple[str, ...] = (");
    for t in &m.event_types {
        let _ = writeln!(out, "    {},", lit(t));
    }
    let _ = writeln!(out, ")\n");
    let _ = writeln!(out, "#: An event's ``type`` tag.");
    let _ = writeln!(out, "EventType = Literal[");
    for t in &m.event_types {
        let _ = writeln!(out, "    {},", lit(t));
    }
    let _ = writeln!(out, "]\n\n");

    out.push_str("class MethodSpec(NamedTuple):\n");
    out.push_str("    \"\"\"A method's parameter type, result type and required scope.\"\"\"\n\n");
    out.push_str("    params: str\n    result: str\n    scope: Optional[str]\n\n\n");
    let _ = writeln!(out, "#: Every method, by wire name.");
    let _ = writeln!(out, "METHODS: Dict[str, MethodSpec] = {{");
    for me in &m.methods {
        let scope = me.scope.as_deref().map(lit).unwrap_or_else(|| "None".into());
        let _ = writeln!(out, "    {}: MethodSpec({}, {}, {scope}),", lit(&me.name), lit(&me.params), lit(&me.result));
    }
    let _ = writeln!(out, "}}\n");
    let _ = writeln!(out, "#: Parameter type of every notification the core sends.");
    let _ = writeln!(out, "NOTIFICATIONS: Dict[str, str] = {{");
    for (n, p) in &m.notifications {
        let _ = writeln!(out, "    {}: {},", lit(n), lit(p));
    }
    let _ = writeln!(out, "}}\n\n");

    out.push_str("class TypedRequests:\n");
    out.push_str("    \"\"\"Typed overloads of ``request``. A client subclass implements ``_request``.\"\"\"\n\n");
    out.push_str("    async def _request(self, method: str, params: Any) -> Any:\n");
    out.push_str("        raise NotImplementedError\n\n");
    for me in &m.methods {
        let optional = m.def(&me.params).is_some_and(Def::all_optional);
        let param = if optional { format!("Optional[{}] = None", me.params) } else { me.params.clone() };
        let _ = writeln!(out, "    @overload");
        let _ = writeln!(out, "    async def request(");
        let _ = writeln!(out, "        self, method: Literal[{}], params: {param}", lit(&me.name));
        let _ = writeln!(out, "    ) -> {}: ...\n", me.result);
    }
    out.push_str("    @overload\n");
    out.push_str("    async def request(self, method: str, params: Any = None) -> Any: ...\n\n");
    out.push_str("    async def request(self, method: str, params: Any = None) -> Any:\n");
    out.push_str("        \"\"\"Call ``method``; ``METHODS`` lists each method's parameter and result types.\"\"\"\n");
    out.push_str("        return await self._request(method, params)\n");
    Ok(out)
}

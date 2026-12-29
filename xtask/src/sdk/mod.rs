//! `cargo xtask sdk`: generate the TypeScript and Python SDK types from
//! `schema/stewpot.schema.json` (PROTO-1, SDK-1).
//!
//! The schema is the only input. It is parsed into a small model ([`Model`]) of
//! named definitions, then rendered by [`ts`] and [`py`]. The parser understands
//! exactly what schemars 1.x emits for the protocol crate and fails loudly on
//! anything else, so a new kind of type is noticed instead of silently mistyped.

mod api;
mod api_py;
mod api_rs;
mod api_ts;
mod py;
mod reference;
mod ts;

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{Map, Value};

/// A type as it appears in a field, array item, map value or alias.
#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    /// Any JSON value (`true`, `{}`, or a schema with only annotations).
    Any,
    Null,
    Bool,
    /// `integer`, with any integer `format`.
    Int,
    /// `number`.
    Num,
    Str,
    /// A string constant.
    Lit(String),
    /// A `$defs` reference.
    Ref(String),
    Array(Box<Ty>),
    /// An object with `additionalProperties`: string keys to values.
    Map(Box<Ty>),
    /// Any of these (never contains `Null`; see `Nullable`).
    Union(Vec<Ty>),
    /// The type or `null`.
    Nullable(Box<Ty>),
}

impl Ty {
    /// Every definition this type mentions.
    fn refs(&self, out: &mut BTreeSet<String>) {
        match self {
            Ty::Ref(r) => {
                out.insert(r.clone());
            }
            Ty::Array(t) | Ty::Map(t) | Ty::Nullable(t) => t.refs(out),
            Ty::Union(ts) => ts.iter().for_each(|t| t.refs(out)),
            _ => {}
        }
    }
}

/// An object property.
#[derive(Clone, Debug)]
pub struct Field {
    pub name: String,
    pub ty: Ty,
    pub required: bool,
    pub doc: Option<String>,
    /// The schema's `format`, such as `uint32`.
    pub format: Option<String>,
    /// What it is when it is absent.
    pub default: Option<Value>,
}

/// One variant of an internally tagged union.
#[derive(Clone, Debug)]
pub struct Variant {
    /// Generated type name: the union's name plus the tag value in PascalCase.
    pub name: String,
    /// Value of the tag property.
    pub tag_value: String,
    pub doc: Option<String>,
    /// Fields other than the tag.
    pub fields: Vec<Field>,
}

/// String enum values, each with its doc.
pub type EnumValues = Vec<(String, Option<String>)>;

/// The shape of a named definition.
#[derive(Clone, Debug)]
pub enum Shape {
    /// A plain alias: `SessionId = string`, `RequestId = int | string`.
    Alias(Ty),
    /// A string enum, each value with its doc.
    Enum(EnumValues),
    /// An object with known properties.
    Object(Vec<Field>),
    /// An internally tagged union (`oneOf` of objects sharing a `const` tag
    /// property). `base` holds envelope fields common to every variant: schemars
    /// emits them when an enum is `#[serde(flatten)]`ed into a struct (`Event`,
    /// `RuleSpec`).
    Tagged { tag: String, base: Vec<Field>, variants: Vec<Variant> },
}

/// A named definition from `$defs`.
#[derive(Clone, Debug)]
pub struct Def {
    pub name: String,
    pub doc: Option<String>,
    pub shape: Shape,
}

impl Def {
    /// Name of the envelope type generated for a tagged union with a base.
    pub fn base_name(&self) -> String {
        format!("{}Base", self.name)
    }

    /// True when `{}` is a valid value (no required fields), so callers may omit it.
    pub fn all_optional(&self) -> bool {
        matches!(&self.shape, Shape::Object(fields) if fields.iter().all(|f| !f.required))
    }
}

/// One protocol method.
#[derive(Clone, Debug)]
pub struct MethodDef {
    pub name: String,
    pub params: String,
    pub result: String,
    pub scope: Option<String>,
    /// Takes an `idempotency_key` next to its parameters.
    pub keyed: bool,
    /// What it does, in a sentence.
    pub about: Option<String>,
}

/// Everything the renderers need.
#[derive(Clone, Debug)]
pub struct Model {
    pub protocol_version: String,
    pub defs: Vec<Def>,
    pub methods: Vec<MethodDef>,
    /// Notification name to the definition of its params.
    pub notifications: Vec<(String, String)>,
    pub event_types: Vec<String>,
    /// Name of the event definition (`Event`).
    pub event: String,
}

impl Model {
    pub fn def(&self, name: &str) -> Option<&Def> {
        self.defs.iter().find(|d| d.name == name)
    }
}

// ------------------------------------------------------------------ parsing

/// Annotation keywords that carry no type information and are ignored.
const ANNOTATIONS: &[&str] = &["description", "default", "title", "examples", "deprecated", "readOnly", "writeOnly"];
/// Numeric validation keywords: ignored, the SDK types do not narrow numbers.
const NUMERIC: &[&str] = &["minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum"];
const INT_FORMATS: &[&str] = &["int8", "int16", "int32", "int64", "uint8", "uint16", "uint32", "uint64", "int", "uint"];
const NUM_FORMATS: &[&str] = &["float", "double"];

fn obj<'a>(v: &'a Value, at: &str) -> Result<&'a Map<String, Value>> {
    v.as_object().ok_or_else(|| anyhow!("{at}: expected a schema object, found {v}"))
}

fn doc(o: &Map<String, Value>) -> Option<String> {
    o.get("description").and_then(Value::as_str).map(str::to_owned)
}

/// Fail on any keyword outside `allowed`, annotations and numeric validation.
fn check_keys(o: &Map<String, Value>, allowed: &[&str], at: &str) -> Result<()> {
    for k in o.keys() {
        let k = k.as_str();
        ensure!(
            allowed.contains(&k) || ANNOTATIONS.contains(&k) || NUMERIC.contains(&k),
            "{at}: unsupported schema keyword `{k}`"
        );
    }
    Ok(())
}

fn ref_name(r: &str, at: &str) -> Result<String> {
    r.strip_prefix("#/$defs/").map(str::to_owned).ok_or_else(|| anyhow!("{at}: unsupported $ref `{r}`"))
}

/// Parse a schema in type position (field, item, alias body).
fn parse_ty(v: &Value, at: &str) -> Result<Ty> {
    if v == &Value::Bool(true) {
        return Ok(Ty::Any);
    }
    let o = obj(v, at)?;
    if let Some(r) = o.get("$ref") {
        check_keys(o, &["$ref"], at)?;
        return Ok(Ty::Ref(ref_name(r.as_str().context("$ref must be a string")?, at)?));
    }
    if let Some(any) = o.get("anyOf") {
        check_keys(o, &["anyOf"], at)?;
        let items = any.as_array().ok_or_else(|| anyhow!("{at}: anyOf must be an array"))?;
        let tys = items
            .iter()
            .enumerate()
            .map(|(i, s)| parse_ty(s, &format!("{at}/anyOf/{i}")))
            .collect::<Result<Vec<_>>>()?;
        return Ok(union(tys));
    }
    if let Some(one) = o.get("oneOf") {
        // In type position only string enums are expected.
        check_keys(o, &["oneOf"], at)?;
        let values = string_consts(one, at)?.ok_or_else(|| anyhow!("{at}: inline oneOf must be string constants"))?;
        return Ok(union(values.into_iter().map(|(v, _)| Ty::Lit(v)).collect()));
    }
    if let Some(e) = o.get("enum") {
        check_keys(o, &["enum", "type"], at)?;
        let values = e.as_array().ok_or_else(|| anyhow!("{at}: enum must be an array"))?;
        let tys = values
            .iter()
            .map(|x| match x {
                Value::String(s) => Ok(Ty::Lit(s.clone())),
                Value::Null => Ok(Ty::Null),
                _ => Err(anyhow!("{at}: only string and null enum values are supported, found {x}")),
            })
            .collect::<Result<Vec<_>>>()?;
        return Ok(union(tys));
    }
    if let Some(c) = o.get("const") {
        check_keys(o, &["const", "type"], at)?;
        let s = c.as_str().ok_or_else(|| anyhow!("{at}: only string constants are supported, found {c}"))?;
        return Ok(Ty::Lit(s.to_owned()));
    }
    let Some(t) = o.get("type") else {
        // Only annotations: any value.
        check_keys(o, &[], at)?;
        return Ok(Ty::Any);
    };
    check_keys(o, &["type", "format", "items", "additionalProperties"], at)?;
    let names: Vec<&str> = match t {
        Value::String(s) => vec![s.as_str()],
        Value::Array(a) => a.iter().map(|x| x.as_str().ok_or_else(|| anyhow!("{at}: bad type {x}"))).collect::<Result<_>>()?,
        _ => bail!("{at}: bad type {t}"),
    };
    let tys = names.iter().map(|n| primitive(n, o, at)).collect::<Result<Vec<_>>>()?;
    Ok(union(tys))
}

/// One member of a `type` keyword.
fn primitive(name: &str, o: &Map<String, Value>, at: &str) -> Result<Ty> {
    let format = o.get("format").and_then(Value::as_str);
    let format_ok = |allowed: &[&str]| -> Result<()> {
        match format {
            Some(f) if !allowed.contains(&f) => bail!("{at}: unsupported format `{f}` for {name}"),
            _ => Ok(()),
        }
    };
    Ok(match name {
        "null" => Ty::Null,
        "boolean" => Ty::Bool,
        "string" => {
            format_ok(&[])?;
            Ty::Str
        }
        "integer" => {
            format_ok(INT_FORMATS)?;
            Ty::Int
        }
        "number" => {
            format_ok(NUM_FORMATS)?;
            Ty::Num
        }
        "array" => Ty::Array(Box::new(match o.get("items") {
            Some(i) => parse_ty(i, &format!("{at}/items"))?,
            None => Ty::Any,
        })),
        "object" => match o.get("additionalProperties") {
            Some(Value::Bool(false)) => bail!("{at}: closed inline object; give it a named type"),
            Some(ap) => Ty::Map(Box::new(parse_ty(ap, &format!("{at}/additionalProperties"))?)),
            None => Ty::Map(Box::new(Ty::Any)),
        },
        other => bail!("{at}: unsupported type `{other}`"),
    })
}

/// Combine alternatives: pull `null` out into `Nullable`, flatten nested unions.
fn union(tys: Vec<Ty>) -> Ty {
    let mut nullable = false;
    let mut out: Vec<Ty> = vec![];
    for t in tys {
        match t {
            Ty::Null => nullable = true,
            Ty::Nullable(inner) => {
                nullable = true;
                push_flat(&mut out, *inner);
            }
            other => push_flat(&mut out, other),
        }
    }
    let base = match out.len() {
        0 => Ty::Null,
        1 => out.pop().unwrap(),
        _ => Ty::Union(out),
    };
    if nullable && base != Ty::Null {
        Ty::Nullable(Box::new(base))
    } else {
        base
    }
}

fn push_flat(out: &mut Vec<Ty>, t: Ty) {
    match t {
        Ty::Union(ts) => ts.into_iter().for_each(|t| push_flat(out, t)),
        t if !out.contains(&t) => out.push(t),
        _ => {}
    }
}

/// `oneOf` of `{const: "x", type: "string"}` entries: the values and docs, or `None`
/// when some entry is not a string constant.
fn string_consts(one: &Value, at: &str) -> Result<Option<EnumValues>> {
    let items = one.as_array().ok_or_else(|| anyhow!("{at}: oneOf must be an array"))?;
    let mut out = vec![];
    for item in items {
        let Some(o) = item.as_object() else { return Ok(None) };
        match (o.get("const").and_then(Value::as_str), o.get("type").and_then(Value::as_str)) {
            (Some(c), Some("string") | None) => {
                check_keys(o, &["const", "type"], at)?;
                out.push((c.to_owned(), doc(o)));
            }
            _ => return Ok(None),
        }
    }
    Ok(Some(out))
}

/// The `properties` and `required` of an object schema, in schema order with
/// required fields first (as schemars lists them in `required`).
fn parse_fields(o: &Map<String, Value>, at: &str) -> Result<Vec<Field>> {
    let required: Vec<&str> = match o.get("required") {
        Some(r) => r
            .as_array()
            .ok_or_else(|| anyhow!("{at}: required must be an array"))?
            .iter()
            .map(|x| x.as_str().ok_or_else(|| anyhow!("{at}: bad required entry")))
            .collect::<Result<_>>()?,
        None => vec![],
    };
    let props = match o.get("properties") {
        Some(p) => p.as_object().ok_or_else(|| anyhow!("{at}: properties must be an object"))?.clone(),
        None => Map::new(),
    };
    for r in &required {
        ensure!(props.contains_key(*r), "{at}: required property `{r}` is not defined");
    }
    let mut fields = vec![];
    // Required first in their declared order, then the rest alphabetically.
    let mut names: Vec<&String> = required.iter().map(|r| props.get_key_value(*r).unwrap().0).collect();
    names.extend(props.keys().filter(|k| !required.contains(&k.as_str())));
    for name in names {
        let schema = &props[name];
        let fat = format!("{at}/properties/{name}");
        if let Some(po) = schema.as_object() {
            ensure!(
                !po.contains_key("properties"),
                "{fat}: inline object types are not supported; give it a named type"
            );
        }
        fields.push(Field {
            name: name.clone(),
            ty: parse_ty(schema, &fat)?,
            required: required.contains(&name.as_str()),
            doc: schema.as_object().and_then(doc),
            format: schema.get("format").and_then(Value::as_str).map(str::to_owned),
            default: schema.get("default").cloned(),
        });
    }
    Ok(fields)
}

/// `session.started` -> `SessionStarted`, `tool_use` -> `ToolUse`.
pub fn pascal(s: &str) -> String {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut c = p.chars();
            c.next().map(|f| f.to_ascii_uppercase().to_string() + c.as_str()).unwrap_or_default()
        })
        .collect()
}

/// Parse an internally tagged union: every `oneOf` entry is an object and one
/// property is a string `const` in all of them.
fn parse_tagged(name: &str, o: &Map<String, Value>, at: &str) -> Result<Shape> {
    check_keys(o, &["oneOf", "properties", "required", "type"], at)?;
    if let Some(t) = o.get("type") {
        ensure!(t == "object", "{at}: tagged union with type {t}");
    }
    let items = o["oneOf"].as_array().ok_or_else(|| anyhow!("{at}: oneOf must be an array"))?;
    let variants_raw: Vec<&Map<String, Value>> = items
        .iter()
        .enumerate()
        .map(|(i, v)| obj(v, &format!("{at}/oneOf/{i}")))
        .collect::<Result<_>>()?;
    // The tag: a property that is a string const in every variant.
    let first = variants_raw.first().ok_or_else(|| anyhow!("{at}: empty oneOf"))?;
    let tag = first
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|p| p.keys())
        .find(|k| {
            variants_raw.iter().all(|v| {
                v.get("properties").and_then(|p| p.get(k.as_str())).and_then(|p| p.get("const")).is_some_and(Value::is_string)
            })
        })
        .cloned()
        .ok_or_else(|| anyhow!("{at}: oneOf of objects without a common const tag property"))?;
    let base = parse_fields(o, at)?;
    let mut variants = vec![];
    let mut seen = BTreeSet::new();
    for (i, v) in variants_raw.iter().enumerate() {
        let vat = format!("{at}/oneOf/{i}");
        check_keys(v, &["type", "properties", "required"], &vat)?;
        ensure!(v.get("type").is_some_and(|t| t == "object"), "{vat}: variant must be an object");
        let tag_value = v["properties"][&tag]["const"].as_str().unwrap().to_owned();
        ensure!(seen.insert(tag_value.clone()), "{vat}: duplicate tag value `{tag_value}`");
        let mut fields: Vec<Field> = parse_fields(v, &vat)?.into_iter().filter(|f| f.name != tag).collect();
        // A variant field with an envelope field's name is a protocol defect: on
        // the wire there is one key, which the envelope owns when decoding. Keep
        // the envelope's field and say so loudly.
        fields.retain(|f| {
            let clash = base.iter().any(|b| b.name == f.name);
            if clash {
                eprintln!(
                    "warning: {vat}: field `{}` of `{tag_value}` clashes with the envelope field of the same name; \
                     generating the envelope's field only. Rename it in the protocol.",
                    f.name
                );
            }
            !clash
        });
        variants.push(Variant { name: format!("{name}{}", pascal(&tag_value)), tag_value, doc: doc(v), fields });
    }
    Ok(Shape::Tagged { tag, base, variants })
}

fn parse_def(name: &str, v: &Value) -> Result<Def> {
    let at = format!("#/$defs/{name}");
    let o = obj(v, &at)?;
    let shape = if let Some(one) = o.get("oneOf") {
        match string_consts(one, &at)? {
            Some(values) => {
                check_keys(o, &["oneOf"], &at)?;
                Shape::Enum(values)
            }
            None => parse_tagged(name, o, &at)?,
        }
    } else if let (Some(Value::Array(values)), true) = (o.get("enum"), o.get("type").filter(|t| *t != "string").is_none()) {
        check_keys(o, &["enum", "type"], &at)?;
        Shape::Enum(
            values
                .iter()
                .map(|x| x.as_str().map(|s| (s.to_owned(), None)).ok_or_else(|| anyhow!("{at}: non-string enum value {x}")))
                .collect::<Result<_>>()?,
        )
    } else if o.get("type").is_some_and(|t| t == "object") && o.get("additionalProperties").is_none_or(|a| a == false) {
        // `false`: the server refuses fields it does not know. The types name the known ones anyway.
        check_keys(o, &["type", "properties", "required", "additionalProperties"], &at)?;
        Shape::Object(parse_fields(o, &at)?)
    } else {
        Shape::Alias(parse_ty(v, &at)?)
    };
    Ok(Def { name: name.to_owned(), doc: doc(o), shape })
}

/// What is there only with a flag says so in the words of each SDK (FLG-8).
fn with_flag(words: &str, flag: Option<&str>) -> String {
    flag.map_or_else(|| words.to_owned(), |f| format!("{words} Only while the feature `{f}` is on."))
}

fn parse_method(name: &str, v: &Value) -> Result<MethodDef> {
    let at = format!("methods/{name}");
    let o = obj(v, &at)?;
    check_keys(o, &["params", "result", "scope", "keyed", "about", "flag"], &at)?;
    let get_ref = |k: &str| -> Result<String> {
        match parse_ty(o.get(k).ok_or_else(|| anyhow!("{at}: missing {k}"))?, &format!("{at}/{k}"))? {
            Ty::Ref(r) => Ok(r),
            other => bail!("{at}/{k}: method types must be named definitions, found {other:?}"),
        }
    };
    let scope = match o.get("scope") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => bail!("{at}/scope: expected a string or null, found {other}"),
    };
    let about = o.get("about").and_then(Value::as_str).map(|a| with_flag(a, o.get("flag").and_then(Value::as_str)));
    Ok(MethodDef { name: name.to_owned(), params: get_ref("params")?, result: get_ref("result")?, scope, keyed: o.get("keyed") == Some(&Value::Bool(true)), about })
}

/// Parse the whole schema document.
pub fn parse(doc: &Value) -> Result<Model> {
    let root = obj(doc, "#")?;
    let known_top = [
        "$schema", "$id", "title", "protocolVersion", "methods", "notifications", "event", "eventTypes", "eventFlags", "jsonrpc",
        "errorCode", "hooks", "sandboxRequest", "flags", "$defs",
    ];
    for k in root.keys() {
        ensure!(known_top.contains(&k.as_str()), "#: unknown top-level key `{k}`");
    }
    let protocol_version =
        root.get("protocolVersion").and_then(Value::as_str).context("#: missing protocolVersion")?.to_owned();
    let mut defs = root
        .get("$defs")
        .and_then(Value::as_object)
        .context("#: missing $defs")?
        .iter()
        .map(|(k, v)| parse_def(k, v))
        .collect::<Result<Vec<_>>>()?;
    let methods = root
        .get("methods")
        .and_then(Value::as_object)
        .context("#: missing methods")?
        .iter()
        .map(|(k, v)| parse_method(k, v))
        .collect::<Result<Vec<_>>>()?;
    let mut notifications = vec![];
    for (k, v) in root.get("notifications").and_then(Value::as_object).context("#: missing notifications")? {
        let at = format!("notifications/{k}");
        check_keys(obj(v, &at)?, &["params"], &at)?;
        match parse_ty(&v["params"], &at)? {
            Ty::Ref(r) => notifications.push((k.clone(), r)),
            other => bail!("{at}: params must be a named definition, found {other:?}"),
        }
    }
    // What command hooks get and print: only types, which the SDKs have like all others.
    for (kind, v) in root.get("hooks").and_then(Value::as_object).into_iter().flatten() {
        for (way, ty) in obj(v, &format!("hooks/{kind}"))? {
            let at = format!("hooks/{kind}/{way}");
            let named = matches!(parse_ty(ty, &at)?, Ty::Ref(r) if defs.iter().any(|d| d.name == r));
            ensure!(named, "{at}: must be a named definition");
        }
    }
    if let Some(ty) = root.get("sandboxRequest") {
        ensure!(matches!(parse_ty(ty, "sandboxRequest")?, Ty::Ref(r) if defs.iter().any(|d| d.name == r)), "sandboxRequest: must be a named definition");
    }
    let event = match parse_ty(root.get("event").context("#: missing event")?, "event")? {
        Ty::Ref(r) => r,
        other => bail!("event: must be a named definition, found {other:?}"),
    };
    let event_types = root
        .get("eventTypes")
        .and_then(Value::as_array)
        .context("#: missing eventTypes")?
        .iter()
        .map(|x| x.as_str().map(str::to_owned).context("eventTypes: expected strings"))
        .collect::<Result<Vec<_>>>()?;
    let flags = root.get("eventFlags").and_then(Value::as_object).cloned().unwrap_or_default();
    if let Some(Shape::Tagged { variants, .. }) = defs.iter_mut().find(|d| d.name == event).map(|d| &mut d.shape) {
        for v in variants {
            v.doc = v.doc.as_deref().map(|d| with_flag(d, flags.get(&v.tag_value).and_then(Value::as_str)));
        }
    }
    let model = Model { protocol_version, defs, methods, notifications, event_types, event };
    validate(&model)?;
    Ok(model)
}

/// Every reference resolves, generated names do not collide, and the event
/// union's tags match `eventTypes`.
fn validate(m: &Model) -> Result<()> {
    let mut names = BTreeSet::new();
    for d in &m.defs {
        ensure!(names.insert(d.name.clone()), "duplicate definition {}", d.name);
    }
    for d in &m.defs {
        if let Shape::Tagged { base, variants, .. } = &d.shape {
            if !base.is_empty() {
                ensure!(names.insert(d.base_name()), "generated name {} collides with a definition", d.base_name());
            }
            for v in variants {
                ensure!(names.insert(v.name.clone()), "generated name {} collides with a definition", v.name);
            }
        }
    }
    let mut refs = BTreeSet::new();
    for d in &m.defs {
        match &d.shape {
            Shape::Alias(t) => t.refs(&mut refs),
            Shape::Enum(_) => {}
            Shape::Object(fs) => fs.iter().for_each(|f| f.ty.refs(&mut refs)),
            Shape::Tagged { base, variants, .. } => {
                base.iter().chain(variants.iter().flat_map(|v| &v.fields)).for_each(|f| f.ty.refs(&mut refs))
            }
        }
    }
    for me in &m.methods {
        refs.insert(me.params.clone());
        refs.insert(me.result.clone());
    }
    refs.insert(m.event.clone());
    refs.extend(m.notifications.iter().map(|(_, r)| r.clone()));
    for r in refs {
        ensure!(m.def(&r).is_some(), "reference to undefined definition {r}");
    }
    match m.def(&m.event).map(|d| &d.shape) {
        Some(Shape::Tagged { tag, variants, .. }) => {
            ensure!(tag == "type", "event union is tagged by `{tag}`, expected `type`");
            let tags: BTreeSet<&str> = variants.iter().map(|v| v.tag_value.as_str()).collect();
            let listed: BTreeSet<&str> = m.event_types.iter().map(String::as_str).collect();
            ensure!(tags == listed, "eventTypes does not match the event union's variants");
        }
        _ => bail!("event definition {} is not a tagged union", m.event),
    }
    Ok(())
}

// ------------------------------------------------------------------ files

pub const TS_OUT: &str = "sdk/typescript/src/generated.ts";
pub const PY_OUT: &str = "sdk/python/stewpot/_generated.py";
pub const TS_API: &str = "sdk/typescript/src/api.ts";
pub const PY_API: &str = "sdk/python/stewpot/_api.py";
pub const RS_API: &str = "crates/stewpot/src/api.rs";
/// The scenarios are data, and Rust cannot find a function by its name.
pub const RS_CALLS: &str = "crates/stewpot-cli/tests/sdk/calls.rs";
pub const REFERENCE: &str = "docs/sdk-reference.md";

/// Generate the files, or with `check` fail when one is stale.
pub fn run(root: &Path, check: bool) -> Result<()> {
    let schema_path = root.join("schema/stewpot.schema.json");
    let text = std::fs::read_to_string(&schema_path).with_context(|| format!("reading {}", schema_path.display()))?;
    let doc: Value = serde_json::from_str(&text).context("parsing the schema")?;
    let model = parse(&doc)?;
    let examples = reference::EXAMPLES.iter().map(|(lang, f, _)| Ok((*lang, std::fs::read_to_string(root.join(f)).with_context(|| format!("reading {f}"))?))).collect::<Result<Vec<_>>>()?;
    let outputs = [
        (TS_OUT, ts::render(&model)?),
        (PY_OUT, py::render(&model)?),
        (TS_API, api_ts::render(&model)?),
        (PY_API, api_py::render(&model)?),
        (RS_API, api_rs::render(&model)?),
        (RS_CALLS, api_rs::calls(&model)?),
        (REFERENCE, reference::render(&model, &examples)?),
    ];
    let mut stale = vec![];
    for (rel, content) in &outputs {
        let path = root.join(rel);
        if check {
            if std::fs::read_to_string(&path).unwrap_or_default() != *content {
                stale.push(*rel);
            }
        } else {
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&path, content)?;
            println!("wrote {}", path.display());
        }
    }
    if check {
        ensure!(stale.is_empty(), "{} stale: run `cargo xtask sdk`", stale.join(" and "));
        println!("SDK types are up to date");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc_with(defs: Value) -> Value {
        json!({
            "protocolVersion": "0.1",
            "methods": {},
            "notifications": {},
            "event": {"$ref": "#/$defs/Event"},
            "eventTypes": ["a.b"],
            "$defs": merge(defs, json!({"Event": {"oneOf": [
                {"type": "object", "properties": {"type": {"const": "a.b", "type": "string"}}, "required": ["type"]}
            ]}})),
        })
    }

    fn merge(mut a: Value, b: Value) -> Value {
        a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
        a
    }

    #[test]
    fn parses_the_real_schema() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let doc: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join("schema/stewpot.schema.json")).unwrap()).unwrap();
        let m = parse(&doc).unwrap();
        assert!(m.methods.iter().any(|x| x.name == "initialize" && x.scope.is_none()));
        let Shape::Tagged { base, variants, .. } = &m.def("Event").unwrap().shape else { panic!() };
        assert!(base.iter().any(|f| f.name == "seq" && f.required));
        assert!(variants.iter().any(|v| v.name == "EventModelDelta"));
        // Hooks have types too (HOOK-6).
        assert!(matches!(&m.def("HookInput").unwrap().shape, Shape::Tagged { tag, .. } if tag == "hook_event_name"));
        assert!(matches!(&m.def("HookOutput").unwrap().shape, Shape::Object(f) if f.iter().any(|f| f.name == "hookSpecificOutput")));
    }

    #[test]
    fn nullable_and_unions() {
        assert_eq!(parse_ty(&json!({"type": ["string", "null"]}), "x").unwrap(), Ty::Nullable(Box::new(Ty::Str)));
        assert_eq!(
            parse_ty(&json!({"anyOf": [{"$ref": "#/$defs/A"}, {"type": "null"}]}), "x").unwrap(),
            Ty::Nullable(Box::new(Ty::Ref("A".into())))
        );
        assert_eq!(
            parse_ty(&json!({"anyOf": [{"type": "integer", "format": "int64"}, {"type": "string"}]}), "x").unwrap(),
            Ty::Union(vec![Ty::Int, Ty::Str])
        );
        assert_eq!(parse_ty(&json!(true), "x").unwrap(), Ty::Any);
        assert_eq!(parse_ty(&json!({"description": "d"}), "x").unwrap(), Ty::Any);
        assert_eq!(
            parse_ty(&json!({"type": "object", "additionalProperties": {"type": "string"}}), "x").unwrap(),
            Ty::Map(Box::new(Ty::Str))
        );
    }

    #[test]
    fn fails_loudly_on_unknown_things() {
        assert!(parse_ty(&json!({"type": "string", "pattern": "x"}), "x").is_err());
        assert!(parse_ty(&json!({"type": "string", "format": "uuid"}), "x").is_err());
        assert!(parse_ty(&json!({"allOf": []}), "x").is_err());
        assert!(parse_ty(&json!({"$ref": "http://elsewhere"}), "x").is_err());
        assert!(parse(&doc_with(json!({"X": {"type": "object", "properties": {"a": {"type": "object", "properties": {}}}}}))).is_err());
        assert!(parse(&doc_with(json!({"X": {"$ref": "#/$defs/Missing"}}))).is_err());
        let mut hooks = doc_with(json!({}));
        hooks["hooks"] = json!({"own": {"input": {"$ref": "#/$defs/Missing"}}});
        assert!(parse(&hooks).is_err());
        assert!(parse(&doc_with(json!({"X": {"oneOf": [{"type": "object", "properties": {"a": {"type": "string"}}}]}}))).is_err());
    }

    #[test]
    fn enum_keyword_and_kind_tag() {
        let m = parse(&doc_with(json!({
            "E": {"type": "string", "enum": ["x", "y"]},
            "K": {"oneOf": [
                {"type": "object", "properties": {"kind": {"const": "one", "type": "string"}}, "required": ["kind"]},
                {"type": "object", "properties": {"kind": {"const": "two", "type": "string"}, "n": {"type": "integer"}}, "required": ["kind"]}
            ]}
        })))
        .unwrap();
        assert!(matches!(&m.def("E").unwrap().shape, Shape::Enum(v) if v.len() == 2));
        let Shape::Tagged { tag, variants, .. } = &m.def("K").unwrap().shape else { panic!() };
        assert_eq!(tag, "kind");
        assert_eq!(variants[1].name, "KTwo");
        assert!(!variants[1].fields[0].required);
    }
}

//! `core.lsp`: ask the project's language servers. One tool for all questions: the model pays for each
//! description in every request, and these differ in a word.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, ToolKind, ToolSpec};

use super::client::{Can, Client, Finding};
use super::text::{self, Encoding};
use super::{cut, Slot};
use crate::session::Session;
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};
use crate::tools::{str_arg, u64_arg};

pub(super) const NAME: &str = "core.lsp";
/// How long a call waits for a server to have read the project, and for an answer.
const READY: Duration = Duration::from_secs(30);
const ANSWER: Duration = Duration::from_secs(20);
/// What is shown at most.
const MAX_PLACES: usize = 50;
const MAX_SYMBOLS: usize = 200;
const MAX_HOVER: usize = 4000;
const MAX_LINE: usize = 200;
/// What is said when a server says nothing.
const SILENT: [&str; 5] = ["It says nothing about this place.", "It defines nothing.", "No errors and no warnings.", "Nothing so far.", "It found nothing."];

/// `core.lsp`.
pub struct LspTool;

#[async_trait]
impl Tool for LspTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Ask the project's language server. definition, references and hover are about a name: give path, and symbol as it \
                          stands in the file, with line if it is there more than once. document_symbol lists what a file defines, \
                          workspace_symbol finds names by query, diagnostics gives the errors and warnings of a file. More exact than a search for \
                          text. New errors after your changes are told without asking."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "operation": {"type": "string", "enum": ["definition", "references", "hover", "document_symbol", "workspace_symbol", "diagnostics"]},
                    "path": {"type": "string", "description": "File in the project"},
                    "line": {"type": "integer", "minimum": 1, "description": "Line from 1"},
                    "symbol": {"type": "string", "description": "The name to ask about"},
                    "query": {"type": "string", "description": "For workspace_symbol: a name or part of it"}
                },
                "required": ["operation"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl { fs_read: vec!["/".into()], timeout_ms: Some(90_000), max_output: Some(64 * 1024), ..CapabilityDecl::read_only() },
            role: None,
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let operation = str_arg(input, "operation").ok_or_else(|| ToolError::InvalidInput("operation is required".into()))?;
        let mut reads = vec![env.workspace.clone()];
        let mut what = str_arg(input, "query").or(str_arg(input, "symbol")).unwrap_or_default().to_string();
        if let Some(p) = str_arg(input, "path") {
            let p = env.resolve(p);
            if !p.starts_with(&env.workspace) {
                return Err(ToolError::InvalidInput(format!("{} is not in the project, and a language server is only asked about that", p.display())));
            }
            what = format!("{what} {}", p.display());
            reads.push(p);
        } else if operation != "workspace_symbol" {
            return Err(ToolError::InvalidInput("path is required".into()));
        }
        Ok(CallPlan { summary: format!("language server: {operation} {}", what.trim()), reads, effect: Some(Effect::ReadOnly), ..Default::default() })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let cancel = ctx.cancel.clone();
        tokio::select! {
            r = answer(&input, &ctx) => r,
            _ = cancel.cancelled() => Err(ToolError::Cancelled),
        }
    }
}

async fn answer(input: &Value, ctx: &ToolContext) -> Result<ToolResult, ToolError> {
    let h = crate::extras::current().ok_or_else(|| ToolError::Failed("only a session has language servers".into()))?;
    let s = &h.session;
    let operation = str_arg(input, "operation").unwrap_or_default();
    let path = str_arg(input, "path").map(|p| ctx.env.resolve(p));
    let slots: Vec<Arc<Slot>> = s.lsp.slots.iter().filter(|x| path.as_ref().is_none_or(|p| x.server.is_for(p))).cloned().collect();
    if slots.is_empty() {
        return Ok(ToolResult::error("No language server is set up for this kind of file."));
    }
    let mut out = vec![];
    for slot in &slots {
        // Each finds other things in a file. For the rest, the first that knows it is enough.
        match one(&h.rt, s, slot, operation, path.as_deref(), input, ctx).await {
            Ok(text) => {
                out.push(text);
                if !matches!(operation, "diagnostics" | "workspace_symbol") {
                    break;
                }
            }
            Err(ToolError::Failed(why)) if slots.len() > 1 => out.push(format!("[{}: {why}]", slot.server.name)),
            Err(e) => return Err(e),
        }
    }
    Ok(ToolResult::ok(out.join("\n")))
}

/// Ask one server.
async fn one(rt: &crate::runtime::Runtime, s: &Session, slot: &Slot, operation: &str, path: Option<&Path>, input: &Value, ctx: &ToolContext) -> Result<String, ToolError> {
    let failed = |c: Option<&Client>, why: &str| {
        super::heard(rt, s, slot, None);
        ToolError::Failed(format!("The language server {} cannot be used: {}", slot.server.name, slot.trouble(s, c, why)))
    };
    let c = slot.ensure(rt, s).await.map_err(|e| failed(None, &e))?;
    let until = Instant::now() + READY;
    let can = c.up(until).await.map_err(|e| failed(Some(&c), &e.to_string()))?;
    let able = match operation {
        "definition" => can.definition,
        "references" => can.references,
        "hover" => can.hover,
        "document_symbol" => can.symbols,
        "workspace_symbol" => can.search,
        _ => true,
    };
    if !able {
        return Err(ToolError::Failed(format!("The language server {} does not offer {operation}.", slot.server.name)));
    }
    let ready = c.ready(until).await;
    let text = {
        let _order = c.order.lock().await;
        // Its answers are about the files as they are now, whoever changed them.
        let text = match path {
            Some(p) => {
                ctx.check_read(p)?;
                let text = super::read(p).await.ok_or_else(|| ToolError::Failed(format!("{} is not a text file of up to 1 MB", p.display())))?;
                Some(text)
            }
            None => None,
        };
        super::to_disk(s, slot, &c, &can, &path.map(Path::to_path_buf).into_iter().collect::<Vec<_>>()).await;
        text
    };
    let mut out = match (operation, path, text) {
        ("workspace_symbol", ..) => {
            let query = str_arg(input, "query").filter(|q| !q.trim().is_empty()).ok_or_else(|| ToolError::InvalidInput("query is required".into()))?;
            let v = c.ask("workspace/symbol", json!({"query": query}), ANSWER).await.map_err(|e| failed(Some(&c), &e.to_string()))?;
            symbols_found(&v, ctx, s).await
        }
        ("diagnostics", Some(p), Some(text)) => {
            let out = diagnostics(s, &c, &can, p, &text).await;
            slot.unwell(s).map_or(out.clone(), |w| format!("{out}\n[The language server says that something does not work, so there may be more: {w}]"))
        }
        ("document_symbol", Some(p), Some(_)) => {
            let v = c.ask("textDocument/documentSymbol", json!({"textDocument": {"uri": text::uri(p)}}), ANSWER).await.map_err(|e| failed(Some(&c), &e.to_string()))?;
            let mut lines = vec![];
            outline(&v, 0, &|t| s.clean(t), &mut lines);
            let more = lines.len().saturating_sub(MAX_SYMBOLS);
            lines.truncate(MAX_SYMBOLS);
            listed(lines, more, SILENT[1])
        }
        (_, Some(p), Some(text)) => {
            let (line, byte) = place(&text, u64_arg(input, "line"), str_arg(input, "symbol")).map_err(ToolError::InvalidInput)?;
            let column = can.encoding.column(text.lines().nth(line).unwrap_or_default(), byte);
            let mut ask = json!({"textDocument": {"uri": text::uri(p)}, "position": {"line": line, "character": column}});
            let method = match operation {
                "definition" => "textDocument/definition",
                "references" => {
                    ask["context"] = json!({"includeDeclaration": true});
                    "textDocument/references"
                }
                _ => "textDocument/hover",
            };
            let v = c.ask(method, ask, ANSWER).await.map_err(|e| failed(Some(&c), &e.to_string()))?;
            match operation {
                "hover" => {
                    let said = cut(&s.clean(hover(&v["contents"], 0).trim()), MAX_HOVER);
                    if said.is_empty() { SILENT[0].into() } else { said }
                }
                _ => places(&v, can.encoding, ctx, s).await,
            }
        }
        _ => return Err(ToolError::InvalidInput("path is required".into())),
    };
    // Places come with their files, and the lines there are read by Stewpot. The rest is what it says.
    let known = matches!(operation, "definition" | "references") || SILENT.contains(&out.as_str());
    super::heard(rt, s, slot, known.then_some(&*out));
    if !ready {
        out.push_str(&format!("\n[The language server {} has not read the whole project yet, so this may be incomplete.]", slot.server.name));
    }
    Ok(out)
}

/// The place that a call means: line from 0, and byte in the line.
fn place(text: &str, line: Option<u64>, symbol: Option<&str>) -> Result<(usize, usize), String> {
    let symbol = symbol.map(str::trim).filter(|s| !s.is_empty());
    match (line, symbol) {
        (Some(n), symbol) => {
            let i = (n as usize).saturating_sub(1);
            let l = text.lines().nth(i).ok_or(format!("the file has no line {n}"))?;
            match symbol {
                Some(name) => text::word(l, name).map(|b| (i, b)).ok_or(format!("{name} is not in line {n}, which is: {}", cut(l.trim(), MAX_LINE))),
                None => Ok((i, l.len() - l.trim_start().len())),
            }
        }
        (None, Some(name)) => text.lines().enumerate().find_map(|(i, l)| Some((i, text::word(l, name)?))).ok_or(format!("{name} is not in the file")),
        (None, None) => Err("symbol or line is required".into()),
    }
}

/// A finding in a line, for people and the model.
pub(super) fn line_of(f: &Finding, text: &str, encoding: Encoding, path: &str) -> String {
    let what = ["error", "warning", "information", "hint"][usize::from(f.severity.clamp(1, 4)) - 1];
    let column = encoding.chars(text.lines().nth(f.line as usize).unwrap_or_default(), f.column) + 1;
    let code = f.code.as_ref().map(|c| format!("[{c}]")).unwrap_or_default();
    format!("{path}{}:{column}: {what}{code}: {}", f.line.saturating_add(1), f.message)
}

async fn diagnostics(s: &Session, c: &Arc<Client>, can: &Can, p: &Path, text: &str) -> String {
    if can.pull && !c.answered(p) {
        c.pull(can, p);
    }
    let done = c.settled(&[p.to_path_buf()], Instant::now() + READY).await;
    let found = c.findings(p).map(|f| f.0).unwrap_or_default();
    // Hints are for an editor to show in grey.
    let all: Vec<&Finding> = found.iter().filter(|f| f.severity <= 2).collect();
    let lines = all.iter().take(MAX_PLACES).map(|f| cut(&s.clean(&line_of(f, text, can.encoding, "")), 600)).collect();
    let out = listed(lines, all.len().saturating_sub(MAX_PLACES), if done { SILENT[2] } else { SILENT[3] });
    if done { out } else { format!("{out}\n[The language server did not say in time that it is done with this file.]") }
}

fn listed(lines: Vec<String>, more: usize, none: &str) -> String {
    match (lines.is_empty(), more) {
        (true, _) => none.into(),
        (_, 0) => lines.join("\n"),
        _ => format!("{}\n… and {more} more", lines.join("\n")),
    }
}

/// Files that answers point to, each read once.
struct Sources<'a> {
    ctx: &'a ToolContext,
    s: &'a Session,
    texts: BTreeMap<PathBuf, Option<Arc<str>>>,
}

/// Where something is.
enum Spot {
    /// In a file that the session may not read.
    Closed,
    /// Not a place on this computer.
    Nowhere,
    At(String),
}

impl Sources<'_> {
    /// A place with the line that is there. Of a file outside the project only its name, and of one that
    /// is closed nothing.
    async fn show(&mut self, uri: &Value, range: &Value, encoding: Option<Encoding>) -> Spot {
        let Some(p) = uri.as_str().and_then(text::path) else { return Spot::Nowhere };
        let p = crate::paths::normalize(&p);
        let line = range["start"]["line"].as_u64().unwrap_or(0).min(u32::MAX.into()) as usize;
        let column = range["start"]["character"].as_u64().unwrap_or(0).min(u32::MAX.into()) as u32;
        if crate::tool::denied(&self.ctx.profile, &p, false) {
            return Spot::Closed;
        }
        let Some(rel) = crate::shared::relative(&self.ctx.env.workspace, &p) else {
            return Spot::At(self.s.clean(&format!("{}:{} (outside the project)", p.display(), line + 1)));
        };
        if self.ctx.check_read(&p).is_err() {
            return Spot::Closed;
        }
        if !self.texts.contains_key(&p) {
            self.texts.insert(p.clone(), super::read(&p).await);
        }
        let text = self.texts.get(&p).and_then(|t| t.as_deref()).unwrap_or_default().lines().nth(line).unwrap_or_default();
        let column = encoding.map(|e| format!(":{}", e.chars(text, column) + 1)).unwrap_or_default();
        Spot::At(format!("{rel}:{}{column}: {}", line + 1, cut(&self.s.clean(text.trim()), MAX_LINE)))
    }
}

/// `n` places could not be shown, and why.
fn closed(n: usize) -> String {
    if n == 0 { String::new() } else { format!("\n[{n} more in files that you may not read]") }
}

async fn places(v: &Value, encoding: Encoding, ctx: &ToolContext, s: &Session) -> String {
    let all: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        Value::Object(_) => vec![v],
        _ => vec![],
    };
    let mut from = Sources { ctx, s, texts: BTreeMap::new() };
    let (mut lines, mut shut, mut more) = (vec![], 0, 0);
    // A server can send as many as fit into a message.
    for l in all.iter().take(100 * MAX_PLACES) {
        if lines.len() >= MAX_PLACES {
            more = all.len() - lines.len() - shut;
            break;
        }
        // A link names the whole definition, and in it the name.
        let (uri, range) = if l["targetUri"].is_string() { (&l["targetUri"], &l["targetSelectionRange"]) } else { (&l["uri"], &l["range"]) };
        match from.show(uri, range, Some(encoding)).await {
            Spot::At(line) if !lines.contains(&line) => lines.push(line),
            Spot::Closed => shut += 1,
            _ => {}
        }
    }
    listed(lines, more, SILENT[4]) + &closed(shut)
}

async fn symbols_found(v: &Value, ctx: &ToolContext, s: &Session) -> String {
    let all = v.as_array().map(Vec::as_slice).unwrap_or_default();
    let mut from = Sources { ctx, s, texts: BTreeMap::new() };
    let (mut lines, mut shut, mut more) = (vec![], 0, 0);
    for x in all.iter().take(100 * MAX_PLACES) {
        if lines.len() >= MAX_PLACES {
            more = all.len() - lines.len() - shut;
            break;
        }
        match from.show(&x["location"]["uri"], &x["location"]["range"], None).await {
            Spot::At(at) => lines.push(format!("{} {}: {at}", kind(&x["kind"]), cut(&s.clean(x["name"].as_str().unwrap_or("?")), MAX_LINE))),
            Spot::Closed => shut += 1,
            Spot::Nowhere => {}
        }
    }
    listed(lines, more, SILENT[4]) + &closed(shut)
}

/// What a file defines, one in a line, the inner ones further in. Not more than can be shown is kept.
fn outline(v: &Value, depth: usize, clean: &dyn Fn(&str) -> String, out: &mut Vec<String>) {
    for x in v.as_array().into_iter().flatten() {
        if out.len() >= 10 * MAX_SYMBOLS {
            return;
        }
        // An older form is a plain list with a place in each.
        let range = if x["selectionRange"].is_object() { &x["selectionRange"] } else { &x["location"]["range"] };
        let line = range["start"]["line"].as_u64().unwrap_or(0).saturating_add(1);
        let detail = x["detail"].as_str().filter(|d| !d.trim().is_empty()).map(|d| format!(" {}", cut(&clean(d.trim()), 100))).unwrap_or_default();
        out.push(format!("{}{line}: {} {}{detail}", "  ".repeat(depth.min(8)), kind(&x["kind"]), cut(&clean(x["name"].as_str().unwrap_or("?")), MAX_LINE)));
        outline(&x["children"], depth + 1, clean, out);
    }
}

/// The text of a hover, which can have four forms.
fn hover(v: &Value, depth: u8) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => o.get("value").and_then(Value::as_str).unwrap_or_default().into(),
        Value::Array(a) if depth == 0 => a.iter().map(|x| hover(x, 1)).collect::<Vec<_>>().join("\n\n"),
        _ => String::new(),
    }
}

fn kind(v: &Value) -> &'static str {
    const KINDS: [&str; 26] = [
        "file", "module", "namespace", "package", "class", "method", "property", "field", "constructor", "enum", "interface", "function", "variable", "constant", "string", "number", "boolean", "array",
        "object", "key", "null", "enum member", "struct", "event", "operator", "type parameter",
    ];
    v.as_u64().and_then(|k| KINDS.get((k as usize).wrapping_sub(1))).copied().unwrap_or("symbol")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_found_by_name_and_line() {
        let text = "fn a() {}\n  a_b(a);\n";
        assert_eq!(place(text, None, Some("a")), Ok((0, 3)));
        assert_eq!(place(text, Some(2), Some("a")), Ok((1, 6)));
        assert_eq!(place(text, Some(2), None), Ok((1, 2)));
        for (line, symbol) in [(Some(9), None), (Some(1), Some("b")), (None, Some("c")), (None, None), (None, Some(" "))] {
            assert!(place(text, line, symbol).is_err(), "{line:?} {symbol:?}");
        }
    }

    #[test]
    fn an_outline_has_an_end() {
        let one = json!({"name": "x", "kind": 12, "selectionRange": {"start": {"line": 4, "character": 0}}, "children": [{"name": "y", "kind": 99, "location": {"range": {"start": {"line": 5}}}}]});
        let mut out = vec![];
        outline(&json!([one]), 0, &|t| t.into(), &mut out);
        assert_eq!(out, ["5: function x", "  6: symbol y"]);
        let mut out = vec![];
        outline(&json!(vec![one; 9000]), 0, &|t| t.into(), &mut out);
        assert!(out.len() <= 10 * MAX_SYMBOLS + 1);
    }

    #[test]
    fn a_hover_has_several_forms() {
        for v in [json!("x"), json!({"kind": "markdown", "value": "x"}), json!({"language": "rust", "value": "x"}), json!([{"value": "x"}])] {
            assert_eq!(hover(&v, 0), "x");
        }
        assert_eq!(hover(&json!([[["x"]]]), 0), "");
    }
}

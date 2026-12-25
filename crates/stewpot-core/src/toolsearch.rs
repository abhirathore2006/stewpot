//! Tool search (TOOL-12): keep large catalogues out of the context until they are needed.
//!
//! With the flag on and more than [`THRESHOLD`] tools from outside the core (MCP servers,
//! clients, plugins), those tools are left out of the model's list. The model finds them with
//! `core.tool_search`, which adds what it returns to the list for the rest of the session.
//! This only changes what is shown: whether a call may run is still decided by policy alone.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, Provenance, ToolKind, ToolSpec};

use crate::provider::{wire_name, ToolDef};
use crate::session::{lock, Live};
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// The tool's name.
const NAME: &str = "core.tool_search";
/// Outside tools a session may have before they are hidden.
const THRESHOLD: usize = 20;
/// Most tools one search returns.
const MAX_RESULTS: usize = 8;

/// Finds hidden tools.
pub(crate) struct ToolSearch;

/// True for tools a search can reveal.
fn outside(spec: &ToolSpec) -> bool {
    spec.kind != ToolKind::Builtin
}

/// The tools a session may use now. Plan mode offers read-only tools only (TOOL-8).
fn usable(live: &Live) -> Vec<ToolSpec> {
    let plan = live.policy.mode() == stewpot_policy::Mode::Plan;
    live.tools.values().map(|t: &Arc<dyn Tool>| t.spec()).filter(|s| !plan || s.capabilities.effect == Effect::ReadOnly).collect()
}

/// The tools to show the model.
pub(crate) fn shown(live: &Live) -> Vec<ToolDef> {
    let mut specs = usable(live);
    let hide = live.tools.contains_key(NAME) && specs.iter().filter(|s| outside(s)).count() > THRESHOLD;
    if hide {
        let groups = groups(specs.iter().filter(|s| outside(s) && !live.loaded.contains(&s.name)));
        specs.retain(|s| !outside(s) || live.loaded.contains(&s.name));
        if let Some(s) = specs.iter_mut().find(|s| s.name == NAME) {
            s.description.push_str(&format!(" Not shown now: {}.", if groups.is_empty() { "none" } else { &groups }));
        }
    } else {
        specs.retain(|s| s.name != NAME);
    }
    specs
        .into_iter()
        .map(|s| ToolDef { name: wire_name(&s.name), description: s.description, input_schema: s.input_schema })
        .collect()
}

/// What there is to find, by namespace: `mcp.github (41)`.
fn groups<'a>(specs: impl Iterator<Item = &'a ToolSpec>) -> String {
    let mut groups: BTreeMap<&str, usize> = BTreeMap::new();
    for s in specs {
        *groups.entry(s.name.rsplit_once('.').map_or(s.name.as_str(), |(g, _)| g)).or_default() += 1;
    }
    groups.into_iter().map(|(g, n)| format!("{g} ({n})")).collect::<Vec<_>>().join(", ")
}

/// A system prompt paragraph for a session that starts with hidden tools.
pub(crate) fn notice(tools: &BTreeMap<String, Arc<dyn Tool>>) -> Option<String> {
    let specs: Vec<ToolSpec> = tools.values().map(|t| t.spec()).filter(outside).collect();
    (tools.contains_key(NAME) && specs.len() > THRESHOLD).then(|| {
        format!(
            "\n\nMost of your tools are not listed: {}. For anything these may cover, call {} first to get them, \
             before looking in the workspace. Never answer that something cannot be done or found without searching there.",
            groups(specs.iter()),
            wire_name(NAME)
        )
    })
}

/// How well a tool matches the query words; 0 is no match.
fn score(spec: &ToolSpec, query: &str, words: &[String]) -> usize {
    let name = spec.name.to_lowercase();
    if query == name || query == wire_name(&name) {
        return usize::MAX;
    }
    let description = spec.description.to_lowercase();
    words.iter().map(|w| 3 * usize::from(name.contains(w)) + usize::from(description.contains(w))).sum()
}

#[async_trait]
impl Tool for ToolSearch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Your tool list is incomplete: this finds the rest, such as tools for connected services. When a \
                          request is about something outside the workspace and no listed tool fits, use this first, \
                          before searching files. Search by what you want to do, or by a tool's name. Matching tools are added to your list, and you can call them from your next step on."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {"query": {"type": "string", "description": "Key words, such as \"create issue\""}},
                "required": ["query"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl { timeout_ms: Some(10_000), ..CapabilityDecl::read_only() },
            role: None,
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, _env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let q: String = input["query"].as_str().unwrap_or_default().chars().take(100).collect();
        Ok(CallPlan { summary: format!("search tools for {q}"), effect: Some(Effect::ReadOnly), ..Default::default() })
    }

    async fn run(&self, input: Value, _ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let h = crate::extras::current().ok_or_else(|| ToolError::Failed("tool search is not available here".into()))?;
        let query = input["query"].as_str().unwrap_or_default().trim().to_lowercase();
        let words: Vec<String> = query.split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 1).map(Into::into).collect();
        let mut live = lock(&h.session.live);
        let mut found: Vec<(usize, ToolSpec)> = usable(&live)
            .into_iter()
            .filter(outside)
            .map(|s| (score(&s, &query, &words), s))
            .filter(|(n, _)| *n > 0)
            .collect();
        found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        let total = found.len();
        found.truncate(MAX_RESULTS);
        if found.is_empty() {
            return Ok(ToolResult::ok("No tool matches. Try other words, or a namespace from this tool's description."));
        }
        let mut out = format!("{} of {total} matching tools, now in your tool list:\n", found.len());
        for (_, s) in &found {
            live.loaded.insert(s.name.clone());
            let line = s.description.lines().next().unwrap_or_default();
            out.push_str(&format!("- {}: {}\n", wire_name(&s.name), line.chars().take(200).collect::<String>()));
        }
        // Descriptions are written by whoever provides the tool (P-8).
        let mcp = found.iter().any(|(_, s)| s.kind == ToolKind::Mcp);
        let provenance = Some(if mcp { Provenance::McpServer } else { Provenance::ClientTool });
        Ok(ToolResult { output: out, provenance, ..Default::default() })
    }
}

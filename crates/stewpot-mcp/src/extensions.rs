//! Extensions of the protocol (MCP-6). What one adds is in a module of its own, which says here what
//! Stewpot tells servers about it. A server that does not name an extension is not asked for it.

use serde_json::{json, Map, Value};

use crate::client::ClientOptions;
use crate::revision::Negotiated;

/// One extension.
pub(crate) struct Extension {
    /// Its name, such as `io.modelcontextprotocol/tasks`.
    pub id: &'static str,
    /// The settings a server is told, or `None` when it is off.
    pub offer: fn(&ClientOptions) -> Option<Value>,
}

const ALL: &[&Extension] = &[&PAGES, &crate::tasks::TASKS, &crate::skills::SKILLS];

/// Pages of MCP Apps, if somebody shows them. They are read in [`crate::tools`].
pub(crate) const PAGES: Extension =
    Extension { id: "io.modelcontextprotocol/ui", offer: |o| o.pages.then(|| json!({ "mimeTypes": [crate::tools::PAGE_TYPE] })) };

/// What a request says under `extensions`.
pub(crate) fn offered(opts: &ClientOptions) -> Map<String, Value> {
    ALL.iter().filter_map(|e| Some((e.id.to_string(), (e.offer)(opts)?))).collect()
}

impl Negotiated {
    /// The settings of the server for an extension that it has. There are none before 2026-07-28.
    pub(crate) fn has(&self, e: &Extension) -> Option<&Value> {
        self.capabilities.get("extensions")?.get(e.id).filter(|v| self.stateless && v.is_object())
    }
}

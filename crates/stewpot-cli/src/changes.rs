//! `stewpot changes`: what was done to plugins and hooks (TEL-5).

use anyhow::{anyhow, Result};
use serde_json::json;
use stewpot_protocol::{Change, ChangeKind, ChangeListResult};

use crate::tui::clean;
use crate::{setup, Common};

pub async fn main(common: &Common, limit: u32, as_json: bool) -> Result<()> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let r = backend.call("change/list", json!({"limit": limit})).await.map_err(|e| anyhow!(e.message))?;
    if as_json {
        println!("{r:#}");
        return Ok(());
    }
    let r: ChangeListResult = serde_json::from_value(r)?;
    if r.changes.is_empty() {
        println!("no plugin, hook or MCP server was changed yet");
    }
    r.changes.iter().flat_map(told).for_each(|l| println!("{}", clean(&l)));
    if r.more {
        println!("There are older ones: --limit shows more.");
    }
    Ok(())
}

fn told(c: &Change) -> Vec<String> {
    let word = |v: serde_json::Value| v.as_str().unwrap_or_default().to_string();
    let who = if c.by == "user" { c.user.clone() } else { format!("client {}", c.by) };
    let what = match c.kind {
        ChangeKind::Hook => format!("hook on {}", c.name),
        ChangeKind::McpServer => format!("MCP server {}", c.name),
        ChangeKind::Plugin => format!("plugin {} {}", c.name, c.version.as_deref().unwrap_or_default()),
    };
    let can = &c.capabilities;
    let effect = can.effect.map(|e| word(json!(e)).replace('_', " "));
    let lists = [("runs", &can.exec), ("contacts", &can.network), ("reads files in", &can.fs_read), ("changes files in", &can.fs_write)];
    let can: Vec<String> = lists.iter().filter(|l| !l.1.is_empty()).map(|(w, l)| format!("{w} {}", l.join(", "))).chain(effect.map(|e| format!("effect {e}"))).collect();
    let mut out = vec![format!("{}  {} {}, by {who}", c.ts, word(json!(c.action)), what.trim_end()), format!("    hash   {}", c.hash), format!("    from   {}", c.source)];
    if !can.is_empty() {
        out.push(format!("    can    {}", can.join("; ")));
    }
    out
}

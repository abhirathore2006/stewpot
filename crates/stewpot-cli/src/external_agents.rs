//! `stewpot external-agents`: other agents that Stewpot can give work to.

use anyhow::{anyhow, Result};
use stewpot_protocol::ExternalListResult;

use crate::setup::{Backend, Patience};
use crate::tui::clean;
use crate::Common;

pub async fn list(common: &Common, json: bool) -> Result<()> {
    let (backend, _events) = Backend::open(common, Patience::Waiting).await?;
    let r = backend.call("external_agent/list", serde_json::json!({})).await.map_err(|e| anyhow!("{}", e.message))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(());
    }
    let r: ExternalListResult = serde_json::from_value(r)?;
    for a in &r.agents {
        let state = match (&a.problem, a.enabled) {
            (_, false) if a.name.starts_with("plugin.") => format!("off. {}", a.note.as_deref().unwrap_or_default()),
            (_, false) => format!("off; add [external_agents.{}] to config.toml to use it", a.name),
            (Some(why), _) => format!("cannot start: {why}"),
            _ => "ready".into(),
        };
        println!("{}  {}\n  {}", clean(&a.name), clean(&a.description), clean(&state));
        if a.enabled {
            println!("  give it work: stewpot run --agent {} \"...\"", clean(&a.name));
            if a.protocol == "a2a" {
                println!("  on another computer, at {}; it can do nothing here, and gets only the words that your rules let through", clean(&a.network.join(", ")));
                continue;
            }
            println!("  what it asks for goes through your rules; {}", match a.sandboxed {
                true => "what it does by itself is held by the sandbox only",
                false => "nothing holds what it does by itself, as its sandbox is off",
            });
            println!("  {}", if a.own_copy { "works in its own copy of the project" } else { "works in the project itself" });
        }
        let list = |what: &str, all: &[String]| {
            if !all.is_empty() && a.sandboxed {
                println!("  {what}: {}", clean(&all.join(", ")));
            }
        };
        list("may contact", &a.network);
        list("may change besides the project", &a.write);
        if a.enabled && !a.tools.is_empty() {
            println!("  gets these tools of Stewpot: {}", clean(&a.tools.join(", ")));
        }
        if let Some(n) = &a.note {
            println!("  {}", clean(n));
        }
    }
    Ok(())
}

//! `stewpot agents`: named agents from the command line.

use std::path::PathBuf;

use anyhow::Result;
use clap::Subcommand;
use serde_json::{json, Value};
use stewpot_protocol::{AgentInfo, AgentState, Mode, Scope};

use crate::{run, setup, Common};

#[derive(Subcommand)]
pub enum AgentCmd {
    /// Create an agent. Give it work with `stewpot resume <NAME> "<prompt>"`.
    Create(Box<CreateArgs>),
    /// List agents, what they are doing and what they have used.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Choose who else may answer an agent's approval requests.
    Lead {
        /// Agent to change.
        name: String,
        /// The agent in charge of it. Leave out to have only you decide.
        leader: Option<String>,
        /// Let the leader approve destructive actions and publishing too.
        #[arg(long, requires = "leader")]
        destructive: bool,
    },
    /// Stop an agent's work, and that of its subagents, until it is resumed. Messages are kept.
    Pause {
        /// Agent, or leave out with --all.
        #[arg(required_unless_present = "all")]
        name: Option<String>,
        /// Pause every agent.
        #[arg(long, conflicts_with = "name")]
        all: bool,
    },
    /// Let a paused or stopped agent work again.
    Resume {
        /// Agent.
        name: String,
    },
    /// Pause an agent and close its session.
    Stop {
        /// Agent.
        name: String,
    },
    /// Remove an agent. Its session's history is kept.
    Delete {
        /// Agent.
        name: String,
    },
}

#[derive(clap::Args)]
pub struct CreateArgs {
    /// Name: letters, digits, - and _.
    name: String,
    /// What it is for.
    #[arg(long, default_value = "")]
    description: String,
    /// Workspace (default: the current directory).
    #[arg(long)]
    workspace: Option<PathBuf>,
    /// Mode: plan, manual, auto or dangerous.
    #[arg(long, value_parser = run::parse_mode, default_value = "manual")]
    mode: Mode,
    /// Model, as provider/model.
    #[arg(long)]
    model: Option<String>,
    /// Model that checks its actions in auto mode.
    #[arg(long)]
    reviewer_model: Option<String>,
    /// Stop when it has cost this much in US dollars.
    #[arg(long)]
    max_cost: Option<f64>,
    /// Stop when it has used this many tokens.
    #[arg(long)]
    max_tokens: Option<u64>,
    /// Agent that may answer its approval requests, besides you.
    #[arg(long)]
    leader: Option<String>,
    /// Let that leader approve destructive actions and publishing too.
    #[arg(long, requires = "leader")]
    leader_destructive: bool,
    /// Accept auto or dangerous mode without a sandbox.
    #[arg(long)]
    acknowledge_no_sandbox: bool,
}

fn state(a: &AgentInfo) -> &'static str {
    match a.state {
        AgentState::Paused => "paused",
        AgentState::Stopped => "stopped",
        AgentState::Active if a.working => "working",
        AgentState::Active => "ready",
    }
}

fn print(agents: &[AgentInfo]) {
    if agents.is_empty() {
        println!("no agents");
    }
    for a in agents {
        let cost = a.usage.cost_usd.map(|c| format!("  ${c:.2}")).unwrap_or_default();
        let leader = a.spec.leader.as_ref().map(|l| format!("  led by {}", l.agent)).unwrap_or_default();
        println!("{:<16} {:<8} {} tokens{cost}{leader}  {}", a.spec.name, state(a), a.usage.input_tokens + a.usage.output_tokens, a.spec.description);
    }
}

pub async fn main(common: &Common, cmd: AgentCmd) -> Result<()> {
    let engine = setup::engine(common)?;
    let client = setup::local_client(&engine, Scope::ALL.to_vec()).0;
    let mut as_json = false;
    let (method, params) = match cmd {
        AgentCmd::Create(a) => {
            let ws = std::path::absolute(a.workspace.unwrap_or(std::env::current_dir()?))?;
            let leader = a.leader.map(|l| json!({"agent": l, "destructive": a.leader_destructive}));
            let session = json!({
                "workspace": ws.display().to_string(), "mode": a.mode, "model": a.model, "reviewer_model": a.reviewer_model,
                "budgets": {"max_cost_usd": a.max_cost, "max_tokens": a.max_tokens},
                "acknowledge_no_sandbox": a.acknowledge_no_sandbox, "config_sources": [{"kind": "user"}, {"kind": "project"}],
            });
            ("agent/create", json!({"name": a.name, "description": a.description, "session": session, "leader": leader}))
        }
        AgentCmd::List { json } => {
            as_json = json;
            ("agent/list", json!({}))
        }
        AgentCmd::Lead { name, leader, destructive } => {
            ("agent/set_leader", json!({"name": name, "leader": leader.map(|l| json!({"agent": l, "destructive": destructive}))}))
        }
        AgentCmd::Pause { name: Some(name), .. } => ("agent/pause", json!({"name": name})),
        AgentCmd::Pause { name: None, .. } => ("agent/pause_all", json!({})),
        AgentCmd::Resume { name } => ("agent/resume", json!({"name": name})),
        AgentCmd::Stop { name } => ("agent/stop", json!({"name": name})),
        AgentCmd::Delete { name } => ("agent/delete", json!({"name": name})),
    };
    let r: Value = engine.handle(&client, method, params).await.map_err(|e| anyhow::anyhow!(e.message))?;
    if let Some(list) = r.get("agents") {
        if as_json {
            println!("{}", serde_json::to_string_pretty(list)?);
        } else {
            print(&serde_json::from_value::<Vec<AgentInfo>>(list.clone())?);
        }
    } else if r.get("spec").is_some() {
        print(&[serde_json::from_value(r)?]);
    }
    Ok(())
}

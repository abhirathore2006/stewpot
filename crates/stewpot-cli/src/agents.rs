//! `stewpot agents`: named agents from the command line.

use std::path::PathBuf;

use anyhow::Result;
use clap::Subcommand;
use serde_json::{json, Value};
use stewpot_protocol::{AgentInfo, AgentState, Mode};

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
        lead: Option<String>,
        /// Let the lead approve destructive actions and publishing too.
        #[arg(long, requires = "lead")]
        destructive: bool,
    },
    /// Change what an agent is for, its instructions or its credentials. What you leave out stays.
    Update {
        /// Agent.
        name: String,
        /// What it is for.
        #[arg(long)]
        description: Option<String>,
        /// Its own instructions, in place of the earlier ones. Empty for none.
        #[arg(long)]
        instructions: Option<String>,
        /// All stored credentials its shell commands may use, in place of the earlier ones. May be repeated.
        #[arg(long = "credential", value_name = "NAME")]
        credentials: Vec<String>,
        /// Take all its credentials away.
        #[arg(long, conflicts_with = "credentials")]
        no_credentials: bool,
    },
    /// Show what an agent was for and told at different times.
    Versions {
        /// Agent.
        name: String,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Go back to an earlier version of an agent. That makes a new one.
    Rollback {
        /// Agent.
        name: String,
        /// Number of the version, see `stewpot agents versions`.
        to: u32,
    },
    /// Set an agent's limits. What you leave out is lifted.
    Limits {
        /// Agent.
        name: String,
        /// Most it may spend per day (UTC) in US dollars, subagents included.
        #[arg(long)]
        daily_cost: Option<f64>,
        /// Most tokens per day (UTC), subagents included.
        #[arg(long)]
        daily_tokens: Option<u64>,
        /// Most tool calls per day (UTC), subagents included.
        #[arg(long)]
        daily_actions: Option<u64>,
        /// Most that it and all agents it leads may spend per day (UTC) in US dollars, together.
        #[arg(long)]
        team_daily_cost: Option<f64>,
        /// Most tokens per day (UTC) for it and all agents it leads, together.
        #[arg(long)]
        team_daily_tokens: Option<u64>,
        /// Most tool calls per day (UTC) of it and all agents it leads, together.
        #[arg(long)]
        team_daily_actions: Option<u64>,
        /// An agent it may write to or give tasks to (repeatable). Without any, all of yours.
        #[arg(long = "peer")]
        peers: Vec<String>,
        /// An agent or session it takes messages and tasks from (repeatable). Without any, all of yours. You can always write to it.
        #[arg(long = "hears")]
        hears: Vec<String>,
    },
    /// Show who is doing what, who waits for whom and what it costs, in every Stewpot process.
    Team {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show the task list the agents share.
    Tasks {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Add a task to the list of the agents in a workspace.
    AddTask {
        /// Title.
        title: String,
        /// What the agent needs to know.
        #[arg(long, default_value = "")]
        details: String,
        /// Agent to do it.
        #[arg(long = "for")]
        assignee: Option<String>,
        /// Task that must be done first (repeatable).
        #[arg(long)]
        after: Vec<String>,
        /// Workspace (default: the current directory).
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Stop an agent's work, and that of its subagents, until it is resumed. Messages are kept.
    Pause {
        /// Agent, or leave out with --all.
        #[arg(required_unless_present = "all")]
        name: Option<String>,
        /// Pause every agent.
        #[arg(long, conflicts_with = "name")]
        all: bool,
        /// Also every agent it leads, directly or through others.
        #[arg(long, requires = "name")]
        team: bool,
    },
    /// Let a paused or stopped agent work again.
    Resume {
        /// Agent.
        name: String,
        /// Also every agent it leads, directly or through others.
        #[arg(long)]
        team: bool,
    },
    /// Pause an agent and close its session.
    Stop {
        /// Agent.
        name: String,
        /// Also every agent it leads, directly or through others.
        #[arg(long)]
        team: bool,
    },
    /// Remove an agent. Its session's history is kept.
    Delete {
        /// Agent.
        name: String,
        /// Do not ask.
        #[arg(long, short)]
        yes: bool,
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
    lead: Option<String>,
    /// Let that lead approve destructive actions and publishing too.
    #[arg(long, requires = "lead")]
    lead_destructive: bool,
    /// Let its shell commands use this stored credential, without seeing it. May be repeated.
    #[arg(long = "credential", value_name = "NAME")]
    credentials: Vec<String>,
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
        let cost = a.usage.cost_usd.map(|c| format!("  {}", crate::usage::dollars(c))).unwrap_or_default();
        let lead = a.spec.lead.as_ref().map(|l| format!("  led by {}", l.agent)).unwrap_or_default();
        println!("{:<16} {:<8} {} tokens{cost}{lead}  {}", a.spec.name, state(a), a.usage.input_tokens + a.usage.output_tokens, crate::tui::text::clean(&a.spec.description).replace('\n', " "));
    }
}

pub async fn main(common: &Common, cmd: AgentCmd) -> Result<()> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let mut as_json = false;
    let (method, params) = match cmd {
        AgentCmd::Create(a) => {
            let ws = backend.folder(a.workspace.as_deref())?;
            let lead = a.lead.map(|l| json!({"agent": l, "destructive": a.lead_destructive}));
            let session = json!({
                "workspace": ws, "mode": a.mode, "model": a.model, "reviewer_model": a.reviewer_model,
                "credentials": a.credentials,
                "budgets": {"max_cost_usd": a.max_cost, "max_tokens": a.max_tokens},
                "acknowledge_no_sandbox": a.acknowledge_no_sandbox, "config_sources": [{"kind": "user"}, {"kind": "project"}],
            });
            ("agent/create", json!({"name": a.name, "description": a.description, "session": session, "lead": lead}))
        }
        AgentCmd::List { json } => {
            as_json = json;
            ("agent/list", json!({}))
        }
        AgentCmd::Lead { name, lead, destructive } => {
            ("agent/set_lead", json!({"name": name, "lead": lead.map(|l| json!({"agent": l, "destructive": destructive}))}))
        }
        AgentCmd::Versions { name, json } => {
            as_json = json;
            ("agent/versions", json!({"name": name}))
        }
        AgentCmd::Rollback { name, to } => ("agent/update", json!({"name": name, "version": to})),
        AgentCmd::Update { name, description, instructions, credentials, no_credentials } => {
            let credentials = (no_credentials || !credentials.is_empty()).then_some(credentials);
            ("agent/update", json!({"name": name, "description": description, "instructions": instructions, "credentials": credentials}))
        }
        AgentCmd::Limits { name, daily_cost, daily_tokens, daily_actions, team_daily_cost, team_daily_tokens, team_daily_actions, peers, hears } => {
            let budget = |cost: Option<f64>, tokens: Option<u64>, actions: Option<u64>| (cost.is_some() || tokens.is_some() || actions.is_some()).then(|| json!({"max_cost_usd": cost, "max_tokens": tokens, "max_actions": actions}));
            let (daily, team) = (budget(daily_cost, daily_tokens, daily_actions), budget(team_daily_cost, team_daily_tokens, team_daily_actions));
            ("agent/set_limits", json!({"name": name, "daily": daily, "team_daily": team, "peers": (!peers.is_empty()).then_some(peers), "hears": (!hears.is_empty()).then_some(hears)}))
        }
        AgentCmd::Team { json } => {
            as_json = json;
            ("agent/team", json!({}))
        }
        AgentCmd::Tasks { json } => {
            as_json = json;
            ("shared_task/list", json!({}))
        }
        AgentCmd::AddTask { title, details, assignee, after, workspace } => {
            let ws = backend.folder(workspace.as_deref())?;
            ("shared_task/add", json!({"workspace": ws, "title": title, "details": details, "assignee": assignee, "after": after}))
        }
        AgentCmd::Pause { name: Some(name), team, .. } => ("agent/pause", json!({"name": name, "team": team})),
        AgentCmd::Pause { name: None, .. } => ("agent/pause_all", json!({})),
        AgentCmd::Resume { name, team } => ("agent/resume", json!({"name": name, "team": team})),
        AgentCmd::Stop { name, team } => ("agent/stop", json!({"name": name, "team": team})),
        AgentCmd::Delete { name, yes } => {
            println!("This removes the agent {}. Its session's history is kept.", crate::tui::clean(&name));
            if !crate::copies::go_ahead(yes)? {
                return Ok(());
            }
            ("agent/delete", json!({"name": name}))
        }
    };
    let r: Value = backend.call(method, params).await.map_err(|e| anyhow::anyhow!(e.message))?;
    if method == "agent/team" {
        if as_json {
            println!("{}", serde_json::to_string_pretty(&r["members"])?);
            return Ok(());
        }
        let rows = crate::team::rows(&serde_json::from_value(r)?);
        if rows.is_empty() {
            println!("no agents");
        }
        for (who, what) in rows {
            println!("{who:<22} {what}");
        }
    } else if let Some(list) = r.get("tasks") {
        if as_json {
            println!("{}", serde_json::to_string_pretty(list)?);
        } else {
            for t in serde_json::from_value::<Vec<stewpot_protocol::SharedTask>>(list.clone())? {
                let who = t.claimed_by.or(t.assignee).unwrap_or_default();
                println!("{:<5} {:<8} {who:<16} {}", t.id, format!("{:?}", t.state).to_lowercase(), crate::tui::clean(&t.title).replace('\n', " "));
            }
        }
    } else if let Some(id) = r.get("created_by").and(r["id"].as_str()) {
        println!("added {id}");
    } else if let Some(list) = r.get("versions") {
        if as_json {
            println!("{}", serde_json::to_string_pretty(list)?);
        } else {
            let one = |t: &str| crate::tui::clean(t).replace('\n', " ");
            for v in serde_json::from_value::<Vec<stewpot_protocol::AgentVersion>>(list.clone())? {
                println!("{:<4} {}  {}", v.version, v.created_at.get(..16).unwrap_or_default().replace('T', " "), one(&v.description));
                if let Some(i) = &v.instructions {
                    println!("     told: {}", one(i));
                }
                if !v.credentials.is_empty() {
                    println!("     may use: {}", one(&v.credentials.join(", ")));
                }
            }
        }
    } else if let Some(list) = r.get("agents") {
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

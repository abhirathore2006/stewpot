//! `stewpot webhook`: let another service start an agent's work with signed events.

use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{anyhow, bail, Result};
use clap::{ArgGroup, Args, Subcommand, ValueEnum};
use stewpot_core::webhooks::{NewWebhook, WebhookDelivery, WebhookProgress, WebhookSource, WebhookSummary, WebhookTarget};
use stewpot_protocol::{Mode, RpcError, Scope};

use crate::tui::clean;
use crate::{run, setup, Common};

#[derive(Subcommand)]
pub enum WebhookCmd {
    /// Add one, and print its address and secret. The secret is shown only then.
    Add(AddArgs),
    /// Show webhooks, and the latest events of each.
    List,
    /// Make a new secret. The old one stays valid for a day.
    Secret {
        /// The webhook.
        name: String,
        /// Ask for a secret that the sender made.
        #[arg(long)]
        ask: bool,
        /// End the old secret now, because someone else may know it.
        #[arg(long)]
        end_old: bool,
    },
    /// Remove one, with its events. Sessions it started stay.
    Remove {
        /// The webhook.
        name: String,
    },
}

#[derive(Args)]
#[command(group(ArgGroup::new("target").required(true).args(["agent", "workspace", "board"])))]
pub struct AddArgs {
    /// A name for it.
    name: String,
    /// How the sender signs.
    #[arg(long, value_enum)]
    from: From,
    /// What to do with each event. The event itself is only data for this.
    #[arg(long = "do", value_name = "INSTRUCTION")]
    instruction: String,
    /// Give events to this agent, one after the other.
    #[arg(long)]
    agent: Option<String>,
    /// Start a new session in this folder for every event.
    #[arg(long)]
    workspace: Option<PathBuf>,
    /// Add every event to the ideas on the work board of this project. Nothing starts.
    #[arg(long, value_name = "PROJECT")]
    board: Option<PathBuf>,
    /// Mode of such a session. By default it asks before it changes anything.
    #[arg(long, value_parser = run::parse_mode, requires = "workspace")]
    mode: Option<Mode>,
    /// Model of such a session.
    #[arg(long, requires = "workspace")]
    model: Option<String>,
    /// Most events taken in an hour.
    #[arg(long, default_value_t = 60)]
    per_hour: u32,
    /// Ask for the secret, for a sender that makes its own.
    #[arg(long)]
    ask_secret: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum From {
    /// GitHub.
    Github,
    /// Anything that follows Standard Webhooks.
    Standard,
}

fn ask() -> Result<String> {
    eprint!("Secret: ");
    let s = crate::hidden_line()?;
    eprintln!();
    Ok(s.trim().to_string())
}

fn progress(d: &WebhookDelivery) -> String {
    let state = match d.state {
        WebhookProgress::Waiting => "waiting",
        WebhookProgress::Running => "being worked on",
        WebhookProgress::Done => "done",
        WebhookProgress::Failed => "failed",
        WebhookProgress::Ignored => "nothing to do",
    };
    let why = d.detail.as_deref().map(|w| format!(": {}", clean(w))).unwrap_or_default();
    let session = d.session.as_ref().map(|s| format!("  {s}")).unwrap_or_default();
    format!("{}  {} {}  [{state}{why}]{session}", clean(&d.at), clean(d.event.as_deref().unwrap_or("event")), clean(&d.delivery))
}

fn show(h: &WebhookSummary) {
    let source = match h.source {
        WebhookSource::Github => "GitHub",
        WebhookSource::Standard => "Standard Webhooks",
    };
    let to = match &h.target {
        WebhookTarget::Agent { name } => format!("agent {name}"),
        WebhookTarget::Board { workspace } => format!("the ideas for {workspace}"),
        WebhookTarget::Run { workspace, mode, .. } => format!("a new session in {workspace}, {} mode", serde_json::to_value(mode).unwrap_or_default().as_str().unwrap_or_default()),
    };
    println!("{}  {source} to {}, up to {} an hour", clean(&h.name), clean(&to), h.per_hour);
    println!("    address {}", h.path);
    println!("    does    {}", clean(&h.instruction.replace('\n', " ")));
    if let Some(t) = &h.old_secret_until {
        println!("    the old secret also works until {}", clean(t));
    }
    if let Some(r) = &h.refused {
        println!("    last refused {}: {}", clean(&r.at), clean(&r.why));
    }
    for d in h.deliveries.iter().take(10) {
        println!("    {}", progress(d));
    }
}

pub fn main(common: &Common, cmd: WebhookCmd) -> Result<()> {
    if common.remote().is_some() {
        bail!("webhooks are set up on the computer that runs Stewpot");
    }
    // Commands that agents run have no terminal.
    if !matches!(cmd, WebhookCmd::List) && (!std::io::stdin().is_terminal() || !std::io::stderr().is_terminal()) {
        bail!("changing webhooks needs you at a terminal; run it there yourself");
    }
    let engine = setup::engine(common)?;
    let (ctx, _rx) = setup::local_client(&engine, Scope::ALL.to_vec());
    let said = |e: RpcError| anyhow!(clean(&e.message));
    match cmd {
        WebhookCmd::Add(a) => {
            let folder = |w: PathBuf| std::path::absolute(w).map(|w| stewpot_core::paths::normalize(&w).display().to_string());
            let target = match (a.agent, a.workspace) {
                _ if a.board.is_some() => WebhookTarget::Board { workspace: folder(a.board.unwrap_or_default())? },
                (Some(name), _) => WebhookTarget::Agent { name },
                (None, Some(w)) => {
                    WebhookTarget::Run { workspace: folder(w)?, mode: a.mode.unwrap_or(Mode::Manual), model: a.model }
                }
                (None, None) => bail!("name an --agent, a --workspace or a --board"),
            };
            let source = match a.from {
                From::Github => WebhookSource::Github,
                From::Standard => WebhookSource::Standard,
            };
            let secret = if a.ask_secret { Some(ask()?) } else { None };
            let new = NewWebhook { name: a.name, source, target, instruction: a.instruction, per_hour: a.per_hour };
            let (h, made) = engine.webhook_add(&ctx, new, secret).map_err(said)?;
            println!("Address, below the one other computers reach this one at:\n{}", h.path);
            if !a.ask_secret {
                println!("Secret for the sender, shown only now:\n{made}");
            }
            if source == WebhookSource::Github {
                println!("On GitHub, choose the content type application/json.");
            }
            println!("Events are taken by `stewpot service --webhooks`.");
        }
        WebhookCmd::List => {
            let all = engine.webhook_list(&ctx).map_err(said)?;
            if all.is_empty() {
                println!("There are no webhooks.");
            }
            all.iter().for_each(show);
        }
        WebhookCmd::Secret { name, ask: asked, end_old } => {
            let secret = if asked { Some(ask()?) } else { None };
            let made = engine.webhook_new_secret(&ctx, &name, secret, end_old).map_err(said)?;
            if !asked {
                println!("New secret for the sender, shown only now:\n{made}");
            }
            println!("{}", if end_old { "The old one no longer works." } else { "The old one works for another day." });
        }
        WebhookCmd::Remove { name } => {
            engine.webhook_remove(&ctx, &name).map_err(said)?;
            println!("Removed.");
        }
    }
    Ok(())
}

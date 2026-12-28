//! `stewpot notifications`: where Stewpot tells you that an agent needs you.

use anyhow::{anyhow, bail, Result};
use clap::{Subcommand, ValueEnum};
use serde_json::{json, Value};
use stewpot_protocol::{DeliveryState, NotificationChannel, NotificationListResult, NotificationSetResult, NotificationType, Scope, WebhookInfo};

use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum NotificationsCmd {
    /// Show where notifications go, and the latest ones.
    Show {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Send notifications to a web address, as signed webhooks (Standard Webhooks). Prints the secret to
    /// check them with, once.
    SendTo {
        /// The address. Left out, it is asked for and not shown, which keeps it out of your shell's history.
        url: Option<String>,
        /// Allow an address on this computer or inside your network.
        #[arg(long)]
        allow_internal: bool,
    },
    /// Show notifications in the web app while it is open.
    App {
        /// On or off.
        #[arg(value_enum)]
        state: Switch,
    },
    /// Choose what the web app and the address get. Each browser that gets notifications while the web app is
    /// closed has its own choice, made in that browser.
    Kind {
        /// What it is about.
        #[arg(value_enum)]
        kind: Kind,
        /// On or off.
        #[arg(value_enum)]
        state: Switch,
    },
    /// Let a plugin pass notifications on, for example to a pager. `show` lists the channels there are.
    Channel {
        /// Its name, PLUGIN.NAME.
        name: String,
        /// On or off.
        #[arg(value_enum)]
        state: Switch,
    },
    /// List the browsers that get notifications while the web app is closed (Web Push). To add one, open
    /// Notifications in the web app there.
    Browsers,
    /// Send no more notifications to a browser while the web app is closed. It stays signed in.
    Forget {
        /// ID, from `stewpot notifications browsers`.
        #[arg(required_unless_present = "all")]
        id: Option<String>,
        /// Forget every browser.
        #[arg(long, conflicts_with = "id")]
        all: bool,
    },
    /// Turn all notifications off, and forget the address, the channels and the browsers.
    Off,
    /// Send a test notification to the address, the channels and the browsers now.
    Test,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Kind {
    /// An agent needs your permission.
    Permission,
    /// An agent asks you something.
    Question,
    /// A scheduled run failed.
    FailedRun,
    /// A budget or limit stopped an agent.
    Limit,
    /// Work you asked for is over, after more than a minute. Off unless you turn it on.
    Finished,
    /// A plugin has something to tell you.
    Plugin,
    /// A task of a work board needs you, or its queue paused.
    Board,
}

impl Kind {
    fn of(self) -> NotificationType {
        match self {
            Kind::Permission => NotificationType::PermissionPrompt,
            Kind::Question => NotificationType::AgentNeedsInput,
            Kind::FailedRun => NotificationType::ScheduledRunFailed,
            Kind::Limit => NotificationType::BudgetExceeded,
            Kind::Finished => NotificationType::AgentCompleted,
            Kind::Plugin => NotificationType::PluginMessage,
            Kind::Board => NotificationType::BoardStopped,
        }
    }
}

/// The kinds, by the names this command takes.
fn names(kinds: &[NotificationType]) -> String {
    let all = Kind::value_variants().iter().filter(|k| kinds.contains(&k.of()));
    let names: Vec<String> = all.filter_map(|k| Some(k.to_possible_value()?.get_name().to_string())).collect();
    if names.is_empty() { "nothing".into() } else { names.join(", ") }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

fn place(web: bool, hook: Option<&WebhookInfo>, channels: &[NotificationChannel]) -> String {
    let mut to = vec![];
    if let Some(h) = hook {
        let note = match (h.disabled, h.allow_internal) {
            (true, _) => " (stopped: the receiver answered 410 Gone; set it again to go on)",
            (_, true) => " (may be inside your network)",
            _ => "",
        };
        to.push(format!("{}{note}", clean(&h.host)));
    }
    to.extend(channels.iter().filter(|c| c.on).map(|c| format!("the channel {}", clean(&c.name))));
    if web {
        to.push("the web app while it is open".into());
    }
    match to.split_last() {
        None => "Notifications are off.".into(),
        Some((one, [])) => format!("Notifications go to {one}."),
        Some((last, more)) => format!("Notifications go to {} and {last}.", more.join(", ")),
    }
}

pub async fn main(common: &Common, cmd: NotificationsCmd) -> Result<()> {
    let engine = setup::engine(common)?;
    let (ctx, _rx) = setup::local_client(&engine, Scope::ALL.to_vec());
    let call = |method: &'static str, params: Value| {
        let (engine, ctx) = (engine.clone(), ctx.clone());
        async move { engine.handle(&ctx, method, params).await.map_err(|e| anyhow!(clean(&e.message))) }
    };
    let set = |params: Value| async { Ok::<NotificationSetResult, anyhow::Error>(serde_json::from_value(call("notification/set", params).await?)?) };
    let browsers = || async {
        let l: NotificationListResult = serde_json::from_value(call("notification/list", json!({})).await?)?;
        Ok::<Vec<String>, anyhow::Error>(l.push.into_iter().map(|d| d.id).collect())
    };
    match cmd {
        NotificationsCmd::Show { json: true } => println!("{}", serde_json::to_string_pretty(&call("notification/list", json!({})).await?)?),
        NotificationsCmd::Show { json: false } => {
            let l: NotificationListResult = serde_json::from_value(call("notification/list", json!({})).await?)?;
            println!("{}", place(l.web, l.webhook.as_ref(), &l.channels));
            if l.web || l.webhook.is_some() || l.channels.iter().any(|c| c.on) {
                println!("They are about: {}.", names(&l.kinds));
            }
            for c in &l.channels {
                let how = if c.on { "on" } else { "off" };
                println!("channel {} ({how}){}{}", clean(&c.name), if c.about.is_empty() { "" } else { ": " }, clean(&c.about));
                if let Some(p) = &c.problem {
                    println!("    the latest did not get there: {}", clean(p));
                }
            }
            match l.push.len() {
                0 => {}
                1 => println!("One browser gets notifications while the web app is closed; see: stewpot notifications browsers"),
                n => println!("{n} browsers get notifications while the web app is closed; see: stewpot notifications browsers"),
            }
            for n in l.notifications.iter().take(20) {
                let how = match &n.delivery {
                    None => String::new(),
                    Some(d) => {
                        let state = match d.state {
                            DeliveryState::Delivered => "sent",
                            DeliveryState::Pending => "waiting to be sent",
                            DeliveryState::Failed => "given up",
                        };
                        let why = d.error.as_deref().map(|e| format!(": {}", clean(e))).unwrap_or_default();
                        format!("  [{state}{why}]")
                    }
                };
                println!("{}  {}{how}", clean(&n.created_at), clean(&n.message));
            }
        }
        NotificationsCmd::SendTo { url, allow_internal } => {
            let url = match url {
                Some(u) => u,
                None => {
                    eprint!("Address: ");
                    let u = crate::hidden_line()?;
                    eprintln!();
                    u
                }
            };
            let r = set(json!({"webhook": {"url": url.trim(), "allow_internal": allow_internal}})).await?;
            println!("{}", place(r.web, r.webhook.as_ref(), &r.channels));
            let Some(secret) = r.secret else { bail!("no secret came back") };
            println!("Secret to check the signatures with, shown only now:\n{secret}");
            println!("Try it with: stewpot notifications test. Notifications are sent by `stewpot service`.");
        }
        NotificationsCmd::App { state } => {
            let r = set(json!({"web": state == Switch::On})).await?;
            println!("{}", place(r.web, r.webhook.as_ref(), &r.channels));
        }
        NotificationsCmd::Kind { kind, state } => {
            let mut kinds = serde_json::from_value::<NotificationListResult>(call("notification/list", json!({})).await?)?.kinds;
            kinds.retain(|k| *k != kind.of());
            if state == Switch::On {
                kinds.push(kind.of());
            }
            let r = set(json!({"kinds": kinds})).await?;
            println!("{}\nThey are about: {}.", place(r.web, r.webhook.as_ref(), &r.channels), names(&r.kinds));
        }
        NotificationsCmd::Channel { name, state } => {
            let l: NotificationListResult = serde_json::from_value(call("notification/list", json!({})).await?)?;
            let mut on: Vec<String> = l.channels.into_iter().filter(|c| c.on && c.name != name).map(|c| c.name).collect();
            if state == Switch::On {
                on.push(name);
            }
            let r = set(json!({"channels": on})).await?;
            println!("{}", place(r.web, r.webhook.as_ref(), &r.channels));
        }
        NotificationsCmd::Browsers => {
            let l: NotificationListResult = serde_json::from_value(call("notification/list", json!({})).await?)?;
            if l.push.is_empty() {
                println!("no browser gets notifications while the web app is closed");
            }
            for d in l.push {
                println!("{}  {}  through {}, since {}\n    about: {}{}", clean(&d.id), clean(&d.label), clean(&d.service), clean(&d.since), names(&d.kinds), if d.names { "; with names" } else { "" });
                if let Some(p) = d.problem {
                    println!("    the latest did not get there: {}", clean(&p));
                }
            }
        }
        NotificationsCmd::Forget { id, .. } => {
            let ids: Vec<String> = match id {
                Some(id) => vec![id],
                None => browsers().await?,
            };
            if !ids.is_empty() {
                set(json!({"push_off": ids})).await?;
            }
            for id in ids {
                println!("forgot {}", clean(&id));
            }
        }
        NotificationsCmd::Off => {
            let r = set(json!({"web": false, "webhook_off": true, "channels": [], "push_off": browsers().await?})).await?;
            println!("{}", place(r.web, r.webhook.as_ref(), &r.channels));
        }
        NotificationsCmd::Test => {
            call("notification/test", json!({})).await?;
            println!("The test notification was taken.");
        }
    }
    Ok(())
}

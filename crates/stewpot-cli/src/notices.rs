//! `stewpot notices`: where Stewpot tells you that an agent needs you.

use anyhow::{anyhow, bail, Result};
use clap::{Subcommand, ValueEnum};
use serde_json::{json, Value};
use stewpot_protocol::{DeliveryState, NoticeListResult, NoticeSetResult, Scope, WebhookInfo};

use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum NoticeCmd {
    /// Show where notices go, and the latest ones.
    Show {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Send notices to a web address, as signed webhooks (Standard Webhooks). Prints the secret to
    /// check them with, once.
    SendTo {
        /// The address. Left out, it is asked for and not shown, which keeps it out of your shell's history.
        url: Option<String>,
        /// Allow an address on this computer or inside your network.
        #[arg(long)]
        allow_internal: bool,
    },
    /// Show notices in the web app while it is open.
    App {
        /// On or off.
        #[arg(value_enum)]
        state: Switch,
    },
    /// Turn all notices off, and forget the address.
    Off,
    /// Send a test notice to the address now.
    Test,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

fn place(web: bool, hook: Option<&WebhookInfo>) -> String {
    let mut to = vec![];
    if let Some(h) = hook {
        let note = match (h.disabled, h.allow_internal) {
            (true, _) => " (stopped: the receiver answered 410 Gone; set it again to go on)",
            (_, true) => " (may be inside your network)",
            _ => "",
        };
        to.push(format!("{}{note}", clean(&h.host)));
    }
    if web {
        to.push("the web app while it is open".into());
    }
    if to.is_empty() { "Notices are off.".into() } else { format!("Notices go to {}.", to.join(" and ")) }
}

pub async fn main(common: &Common, cmd: NoticeCmd) -> Result<()> {
    let engine = setup::engine(common)?;
    let (ctx, _rx) = setup::local_client(&engine, Scope::ALL.to_vec());
    let call = |method: &'static str, params: Value| {
        let (engine, ctx) = (engine.clone(), ctx.clone());
        async move { engine.handle(&ctx, method, params).await.map_err(|e| anyhow!(clean(&e.message))) }
    };
    let set = |params: Value| async { Ok::<NoticeSetResult, anyhow::Error>(serde_json::from_value(call("notice/set", params).await?)?) };
    match cmd {
        NoticeCmd::Show { json: true } => println!("{}", serde_json::to_string_pretty(&call("notice/list", json!({})).await?)?),
        NoticeCmd::Show { json: false } => {
            let l: NoticeListResult = serde_json::from_value(call("notice/list", json!({})).await?)?;
            println!("{}", place(l.web, l.webhook.as_ref()));
            for n in l.notices.iter().take(20) {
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
        NoticeCmd::SendTo { url, allow_internal } => {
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
            println!("{}", place(r.web, r.webhook.as_ref()));
            let Some(secret) = r.secret else { bail!("no secret came back") };
            println!("Secret to check the signatures with, shown only now:\n{secret}");
            println!("Try it with: stewpot notices test. Notices are sent by `stewpot service`.");
        }
        NoticeCmd::App { state } => {
            let r = set(json!({"web": state == Switch::On})).await?;
            println!("{}", place(r.web, r.webhook.as_ref()));
        }
        NoticeCmd::Off => {
            let r = set(json!({"web": false, "webhook_off": true})).await?;
            println!("{}", place(r.web, r.webhook.as_ref()));
        }
        NoticeCmd::Test => {
            call("notice/test", json!({})).await?;
            println!("The receiver took the test notice.");
        }
    }
    Ok(())
}

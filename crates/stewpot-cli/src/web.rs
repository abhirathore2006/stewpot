//! `stewpot web`: sign browsers in to the web app and out again.

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use stewpot_auth::{TokenIssuer, LOGIN_CODE_TTL, SETTINGS_TTL};

use crate::{setup, Common};

#[derive(Subcommand)]
pub enum WebCmd {
    /// Print a link that signs one browser in. It works once, for ten minutes.
    Login {
        /// Open the link in this computer's browser and sign it in, without a click.
        #[arg(long)]
        open: bool,
    },
    /// Print a code with which a browser that is signed in may change your settings for 15 minutes.
    /// It works once, for ten minutes.
    Settings,
    /// List the browsers that are signed in.
    Devices,
    /// Sign a browser out. Its open pages stop within seconds.
    Revoke {
        /// Device ID, from `stewpot web devices`.
        #[arg(required_unless_present = "all")]
        id: Option<String>,
        /// Sign every browser out.
        #[arg(long, conflicts_with = "id")]
        all: bool,
    },
}

pub fn main(common: &Common, cmd: WebCmd) -> Result<()> {
    let data = setup::engine_config(common)?.data_dir;
    std::fs::create_dir_all(&data)?;
    let issuer = TokenIssuer::open(&data)?;
    match cmd {
        WebCmd::Login { open } => {
            let url = stewpot_auth::web_url(&data)?.context("the web app has not been started here yet; run: stewpot service --web 127.0.0.1:7343")?;
            let code = issuer.create_login_code(&stewpot_server::current_user())?;
            if open {
                // Only for a browser we open ourselves. A printed link asks for a click, so that a
                // chat app or mail scanner that opens it does not use it up.
                if !crate::open_browser(&format!("{url}/#code={code}&now=1")) {
                    bail!("could not open a browser; run `stewpot web login` and open the link yourself");
                }
                println!("Opened {url} in your browser.");
                return Ok(());
            }
            eprintln!("Open this link in the browser you want to sign in. It works once, for {} minutes:\n", LOGIN_CODE_TTL.as_secs() / 60);
            // After the #, so it never reaches a server, a proxy or their logs.
            println!("{url}/#code={code}");
        }
        WebCmd::Settings => {
            let code = issuer.create_settings_code(&stewpot_server::current_user())?;
            eprintln!("Paste this code under Settings in the web app or the desktop app. It works once, for {} minutes.", LOGIN_CODE_TTL.as_secs() / 60);
            eprintln!("That browser may then change your settings for {} minutes:\n", SETTINGS_TTL.as_secs() / 60);
            println!("{code}");
        }
        WebCmd::Devices => {
            let devices = issuer.devices()?;
            if devices.is_empty() {
                println!("no browser is signed in");
            }
            for d in devices {
                println!("{}  {:<28} last used {}, signed in {}", d.id, d.label, ago(d.last_used), ago(d.signed_in));
            }
        }
        WebCmd::Revoke { id, all } => {
            let ids = if all { issuer.devices()?.into_iter().map(|d| d.id).collect() } else { Vec::from_iter(id) };
            for id in ids {
                if !issuer.revoke_device(&id)? {
                    bail!("no signed-in browser has the ID {id}");
                }
                println!("signed out {id}");
            }
        }
    }
    Ok(())
}

fn ago(at: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    match now.saturating_sub(at) {
        0..=119 => "just now".into(),
        s @ 120..=7199 => format!("{} minutes ago", s / 60),
        s @ 7200..=172_799 => format!("{} hours ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    }
}

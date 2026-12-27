//! `stewpot network`: which hosts may be reached, and why one may not (NET-5).

use std::process::ExitCode;

use anyhow::{bail, Result};
use clap::Subcommand;
use stewpot_core::reach::{By, Refusal};

use crate::tui::clean;

#[derive(Subcommand)]
pub enum NetworkCmd {
    /// Show the lists that hold here.
    Show,
    /// Say whether an address may be reached, and which setting decides. Looks the name up, and
    /// connects to nothing.
    Check {
        /// A host, or a web address.
        address: String,
    },
}

/// The host in what someone typed.
pub fn host_of(address: &str) -> Result<String> {
    let a = address.trim();
    let rest = a.split_once("://").map_or(a, |(_, r)| r);
    let rest = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let rest = rest.rsplit('@').next().unwrap_or_default();
    let host = match rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
        Some((ip, _)) => ip,
        None if rest.matches(':').count() == 1 => rest.split(':').next().unwrap_or_default(),
        None => rest,
    };
    if host.is_empty() {
        bail!("there is no host in that address");
    }
    Ok(host.into())
}

async fn judge(host: &str) -> Result<String, Refusal> {
    let network = stewpot_core::reach::network();
    let by_name = network.name(host)?;
    let found = match tokio::net::lookup_host((host, 0)).await {
        Ok(f) => f,
        Err(_) if by_name => return Ok("no setting closes it, but the name was not found".into()),
        Err(_) => return Ok("its name does not decide it, and it was not found, so its address could not be checked".into()),
    };
    for a in found {
        network.address(host, a.ip())?;
    }
    Ok("no setting closes it".into())
}

pub async fn main(cmd: NetworkCmd) -> Result<ExitCode> {
    match cmd {
        NetworkCmd::Show => {
            let network = stewpot_core::reach::network();
            if network.is_open() {
                println!("Every host may be reached. network.only and network.block in the settings limit that.");
            } else if let Some(why) = network.why_shut() {
                println!("Nothing outside this computer may be reached, because the settings cannot be used: {}", clean(why));
            }
            for (by, key, list) in network.lists() {
                let whose = if by == By::Administrator { "administrator" } else { "you" };
                let list = if list.is_empty() { "nothing".to_string() } else { list.join(", ") };
                println!("{key:<16} {whose:<14} {}", clean(&list));
            }
            println!("Commands of agents can reach only what sandbox.network opens as well.");
            Ok(ExitCode::SUCCESS)
        }
        NetworkCmd::Check { address } => {
            let host = host_of(&address)?;
            match judge(&host).await {
                Ok(how) => {
                    println!("{} may be reached: {how}. Commands of agents can reach it only if sandbox.network opens it as well.", clean(&host));
                    Ok(ExitCode::SUCCESS)
                }
                Err(r) => {
                    println!("{} may not be reached: {} [{}]", clean(&host), clean(&r.why), clean(&r.rule));
                    Ok(ExitCode::FAILURE)
                }
            }
        }
    }
}

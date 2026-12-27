//! `stewpot telemetry`: send traces and metrics to a collector of yours.

use std::io::{BufRead, IsTerminal, Read};

use anyhow::{anyhow, bail, Result};
use clap::Subcommand;
use stewpot_server::OtlpSettings;

use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum TelemetryCmd {
    /// Show where telemetry goes.
    Show,
    /// Send traces and metrics to an OpenTelemetry collector (OTLP over HTTP). It is tried first.
    SendTo {
        /// Address without /v1/traces, such as https://collector.example.com or http://localhost:4318.
        endpoint: String,
        /// Allow an address on this computer or inside your network.
        #[arg(long)]
        allow_internal: bool,
        /// Also send your prompts, the answers, and the input and output of tools. Secrets that
        /// Stewpot knows are taken out; others are not.
        #[arg(long)]
        include_content: bool,
        /// Name of a header the collector needs, such as authorization. Its value is asked for and
        /// not shown. Can be repeated.
        #[arg(long, value_name = "NAME")]
        with_header: Vec<String>,
    },
    /// Send nothing any more, and forget the address and headers.
    Off,
}

fn describe(s: &OtlpSettings) -> String {
    let what = if s.include_content { "Traces and metrics, WITH prompts, answers and what tools read and write," } else { "Traces and metrics, without prompts, answers or what tools read and write," };
    let how = if s.headers.is_empty() { String::new() } else { format!(" with the header {}", s.headers.keys().map(|k| clean(k)).collect::<Vec<_>>().join(", ")) };
    format!("{what} go to {}{how}.", clean(&s.host()))
}

fn value_of(name: &str) -> Result<String> {
    let v = if std::io::stdin().is_terminal() {
        eprint!("Value of {}, not shown: ", clean(name));
        let v = crate::hidden_line();
        eprintln!();
        v?
    } else {
        let mut line = String::new();
        std::io::stdin().lock().take(8192).read_line(&mut line)?;
        line
    };
    let v = v.trim().to_string();
    if v.is_empty() { bail!("no value given; nothing was changed") } else { Ok(v) }
}

pub async fn main(common: &Common, cmd: TelemetryCmd) -> Result<()> {
    let cfg = setup::engine_config(common)?;
    let (dir, admin) = (cfg.data_dir, cfg.admin.read().map_err(anyhow::Error::msg)?);
    match cmd {
        TelemetryCmd::Show => println!("{}", OtlpSettings::load(&dir, &admin)?.map_or("Telemetry is off.".into(), |s| describe(&s))),
        TelemetryCmd::SendTo { endpoint, allow_internal, include_content, with_header } => {
            // Before anything is asked for or looked up.
            if admin.locked("telemetry") {
                return Err(anyhow!("the administrator of this computer locked telemetry; nothing was changed"));
            }
            let headers = with_header.into_iter().map(|n| value_of(&n).map(|v| (n, v))).collect::<Result<_>>()?;
            let s = OtlpSettings { endpoint: endpoint.trim().into(), allow_internal, include_content, headers };
            s.check().await.map_err(|e| anyhow!("{}; nothing was changed", clean(&e)))?;
            s.save(&dir, &admin)?;
            println!("{}", describe(&OtlpSettings::load(&dir, &admin)?.unwrap_or(s)));
            println!("A running service starts with this after a restart.");
        }
        TelemetryCmd::Off => {
            let had = OtlpSettings::forget(&dir, &admin)?;
            println!("Telemetry is off.{}", if had { " A running service goes on until it is restarted." } else { "" });
        }
    }
    Ok(())
}

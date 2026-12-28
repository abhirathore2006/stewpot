//! `stewpot telemetry`: send traces and metrics to a collector of yours.

use std::io::{BufRead, IsTerminal, Read};

use anyhow::{anyhow, bail, Result};
use clap::Subcommand;
use stewpot_core::config::{Encoding, Signal};
use stewpot_server::OtlpSettings;

use stewpot_core::admin::Admin;
use stewpot_core::Engine;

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
        /// Also send the audit log: decisions, approvals, changes of mode and what was loaded.
        #[arg(long)]
        audit_log: bool,
        /// Send protobuf instead of JSON.
        #[arg(long)]
        protobuf: bool,
    },
    /// Give traces and metrics to the program of a plugin instead. It is tried first.
    Plugin {
        /// Which one, as PLUGIN.NAME. Without it, shows those there are.
        name: Option<String>,
        /// Also your prompts, the answers, and the input and output of tools. Secrets that Stewpot knows are
        /// taken out; others are not.
        #[arg(long)]
        include_content: bool,
        /// Also the audit log: decisions, approvals, changes of mode and what was loaded.
        #[arg(long)]
        audit_log: bool,
    },
    /// Send nothing any more, and forget the address and headers.
    Off,
}

fn describe(s: &OtlpSettings) -> String {
    let mut kinds = stewpot_server::signal_names(&s.signals);
    kinds[..1].make_ascii_uppercase();
    let what = if s.include_content { "WITH prompts, answers and what tools read and write," } else { "without prompts, answers or what tools read and write," };
    let how = if s.headers.is_empty() { String::new() } else { format!(" with the header {}", s.headers.keys().map(|k| clean(k)).collect::<Vec<_>>().join(", ")) };
    let form = if s.encoding == Encoding::Protobuf { ", as protobuf" } else { "" };
    let labels = if s.labels.is_empty() { String::new() } else { format!(" Labels: {}.", s.labels.iter().map(|(k, v)| format!("{} = {}", clean(k), clean(v))).collect::<Vec<_>>().join(", ")) };
    let who = if s.managed { " The administrator of this computer set this, and you cannot turn it off." } else { "" };
    format!("{kinds}, {what} go to {}{how}{form}.{labels}{who}", clean(&s.host()))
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

async fn to_plugin(engine: &Engine, admin: &Admin, name: Option<String>, include_content: bool, audit_log: bool) -> Result<()> {
    let there = engine.telemetry_plugins().map_err(anyhow::Error::msg)?;
    let Some(name) = name else {
        if there.is_empty() {
            println!("No plugin that is on takes telemetry.");
        }
        there.iter().for_each(|(n, about)| println!("{}  {}", clean(n), clean(about)));
        return Ok(());
    };
    admin.check_telemetry("").map_err(|e| anyhow!("{}; nothing was changed", clean(&e)))?;
    if include_content && admin.cfg.telemetry.forbid_content {
        bail!("the administrator of this computer does not allow sending content; nothing was changed");
    }
    let s = OtlpSettings {
        endpoint: String::new(),
        plugin: Some(name),
        allow_internal: false,
        include_content,
        headers: Default::default(),
        labels: Default::default(),
        signals: if audit_log { vec![Signal::Traces, Signal::Metrics, Signal::Logs] } else { stewpot_server::USUAL_SIGNALS.into() },
        encoding: Encoding::Json,
        managed: false,
    };
    s.check(Some(&engine.programs())).await.map_err(|e| anyhow!("{}; nothing was changed", clean(&e)))?;
    let dir = &engine.config().data_dir;
    s.save(dir, admin)?;
    println!("{}", describe(&OtlpSettings::load(dir, admin)?.unwrap_or(s)));
    println!("A running service starts with this after a restart.");
    Ok(())
}

pub async fn main(common: &Common, cmd: TelemetryCmd) -> Result<()> {
    let cfg = setup::engine_config(common)?;
    let (dir, place, admin) = (cfg.data_dir, cfg.admin.clone(), cfg.admin.read().map_err(anyhow::Error::msg)?);
    match cmd {
        TelemetryCmd::Show => {
            let all = OtlpSettings::all(&dir, &admin, &place)?;
            if all.is_empty() {
                println!("Telemetry is off.");
            }
            all.iter().for_each(|s| println!("{}", describe(s)));
            let t = &admin.cfg.telemetry;
            for (yes, what) in [
                (t.forbid, "The administrator of this computer does not allow telemetry.".to_string()),
                (t.only.is_some(), format!("The administrator of this computer allows it only to: {}.", clean(&t.only.clone().unwrap_or_default().join(", ")))),
                (t.forbid_content, "The administrator of this computer does not allow sending content.".into()),
            ] {
                if yes {
                    println!("{what}");
                }
            }
        }
        TelemetryCmd::SendTo { endpoint, allow_internal, include_content, with_header, audit_log, protobuf } => {
            // Before anything is asked for or looked up.
            admin.check_telemetry(&endpoint).map_err(|e| anyhow!("{}; nothing was changed", clean(&e)))?;
            if include_content && admin.cfg.telemetry.forbid_content {
                return Err(anyhow!("the administrator of this computer does not allow sending content; nothing was changed"));
            }
            let headers = with_header.into_iter().map(|n| value_of(&n).map(|v| (n, v))).collect::<Result<_>>()?;
            let s = OtlpSettings {
                endpoint: endpoint.trim().into(),
                plugin: None,
                allow_internal,
                include_content,
                headers,
                labels: Default::default(),
                signals: if audit_log { vec![Signal::Traces, Signal::Metrics, Signal::Logs] } else { stewpot_server::USUAL_SIGNALS.into() },
                encoding: if protobuf { Encoding::Protobuf } else { Encoding::Json },
                managed: false,
            };
            s.check(None).await.map_err(|e| anyhow!("{}; nothing was changed", clean(&e)))?;
            s.save(&dir, &admin)?;
            println!("{}", describe(&OtlpSettings::load(&dir, &admin)?.unwrap_or(s)));
            println!("A running service starts with this after a restart.");
        }
        TelemetryCmd::Plugin { name, include_content, audit_log } => {
            let engine = setup::engine(common)?;
            let done = to_plugin(&engine, &admin, name, include_content, audit_log).await;
            engine.shutdown().await;
            done?;
        }
        TelemetryCmd::Off => {
            let had = OtlpSettings::forget(&dir, &admin)?;
            for s in OtlpSettings::all(&dir, &admin, &place)? {
                println!("{}", describe(&s));
            }
            println!("{} off.{}", if admin.cfg.telemetry.endpoint.is_some() { "Your own telemetry is" } else { "Telemetry is" }, if had { " A running service goes on until it is restarted." } else { "" });
        }
    }
    Ok(())
}

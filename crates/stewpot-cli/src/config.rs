//! `stewpot config`: which settings count and why, and whether a file is right before it is used.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Subcommand, ValueEnum};
use stewpot_core::admin::Admin;
use stewpot_core::effective::effective;
use stewpot_core::tool::PlanEnv;
use stewpot_core::EngineConfig;

use crate::tui::clean;
use crate::Common;

#[derive(Clone, Copy, PartialEq, ValueEnum)]
pub enum Whose {
    /// The administrator's file, for everybody on this computer.
    Administrator,
    /// Your own.
    User,
}

#[derive(Subcommand)]
pub enum ConfigCmd {
    /// Show every setting that counts here, where it comes from and whether you can change it.
    Show {
        /// Folder of the project (default: the current directory).
        #[arg(short = 'C', long)]
        workspace: Option<PathBuf>,
        /// Show what would count with this as the administrator's file. Nothing uses it.
        #[arg(long, value_name = "FILE")]
        with: Option<PathBuf>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// List what can be turned on and off, whether it is on here, and who decided that.
    Features {
        /// Folder of the project (default: the current directory).
        #[arg(short = 'C', long)]
        workspace: Option<PathBuf>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Look for mistakes in the files that are in use, or in one before you put it in place.
    Check {
        /// A file that is not in place yet.
        file: Option<PathBuf>,
        /// Whose it is to be.
        #[arg(long = "as", value_enum, default_value = "administrator", requires = "file")]
        whose: Whose,
    },
    /// Bring a file of an earlier version up to date: old names of settings and tools become the new ones. Comments stay,
    /// and the earlier file is kept beside it, as `config.toml.before`.
    Migrate {
        /// The file (default: your own settings).
        file: Option<PathBuf>,
        /// Only show what would change.
        #[arg(long)]
        dry_run: bool,
    },
}

fn read(file: &Path) -> Result<String> {
    std::fs::read_to_string(file).with_context(|| file.display().to_string())
}

/// What is set up here and could not be reached with these lists, by name: nothing is looked up.
fn out_of_reach(data_dir: &Path, admin: &Admin) -> Vec<String> {
    let network = stewpot_core::reach::Reach::read(data_dir, &Ok(admin.clone())).network;
    let host = |url: &str| crate::network::host_of(url).ok();
    let set = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let key = |p: &str| stewpot_auth::model_key(data_dir, p).ok().flatten();
    let mut used: Vec<(&str, Option<String>)> = vec![];
    if set("ANTHROPIC_API_KEY").is_some() || key("anthropic").is_some() {
        used.push(("Models of Anthropic", host(stewpot_providers::DEFAULT_ANTHROPIC_BASE_URL)));
    }
    if set("OPENAI_API_KEY").is_some() || set("OPENAI_BASE_URL").is_some() || key("openai").is_some() {
        let at = set("OPENAI_BASE_URL").or_else(|| key("openai").and_then(|k| k.base_url)).unwrap_or_else(|| stewpot_providers::DEFAULT_OPENAI_BASE_URL.into());
        used.push(("Models at the OpenAI address", host(&at)));
    }
    if let Some(u) = stewpot_core::dictation::Dictation::load(data_dir, admin).ok().and_then(|d| d.set.base_url) {
        used.push(("The server for dictation", host(&u)));
    }
    if let Some(e) = &admin.cfg.telemetry.endpoint {
        used.push(("The administrator's telemetry", host(e)));
    }
    if let Some(t) = stewpot_server::OtlpSettings::load(data_dir, admin).ok().flatten().filter(|t| t.plugin.is_none()) {
        used.push(("Telemetry", host(&t.endpoint)));
    }
    if let Ok(s) = stewpot_core::config::StorageToml::load(data_dir, admin) {
        // One that starts with / is a socket on this computer.
        used.extend(s.postgres.filter(|p| !p.host.starts_with('/')).map(|p| ("The database", Some(p.host))));
        used.extend(s.s3.map(|p| ("The object storage", host(&p.url))));
    }
    let closed = |(what, host): (&str, Option<String>)| network.name(&host?).err().map(|r| format!("{what} cannot be reached: {}", r.why));
    used.into_iter().filter_map(closed).collect()
}

pub fn main(common: &Common, cmd: ConfigCmd) -> Result<ExitCode> {
    let mut cfg = EngineConfig::from_home();
    if let Some(d) = &common.data_dir {
        cfg.data_dir = std::path::absolute(d)?;
    }
    let mine = stewpot_core::user_config::path(&cfg.data_dir);
    let here = |workspace: Option<PathBuf>, admin: &Admin| -> Result<_> {
        let ws = match workspace {
            Some(p) => std::path::absolute(p)?,
            None => std::env::current_dir()?,
        };
        let env = PlanEnv { workspace: stewpot_core::paths::normalize(&ws), scratch: cfg.scratch_dir.clone(), shared: Default::default(), home: cfg.home.clone(), project: None };
        effective(&cfg.data_dir, admin, &env).map_err(anyhow::Error::msg)
    };
    match cmd {
        ConfigCmd::Features { workspace, json } => {
            let all = here(workspace, &cfg.admin.read().map_err(anyhow::Error::msg)?)?.features;
            if json {
                println!("{}", serde_json::to_string_pretty(&all)?);
                return Ok(ExitCode::SUCCESS);
            }
            let wide = all.iter().map(|f| f.name.chars().count()).max().unwrap_or(0);
            for f in &all {
                let stage = serde_json::to_value(f.stage)?;
                let who = [f.from, f.held].into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(", ");
                println!("{:<3}  {:<wide$}  {:<12}  {}  ({who})", if f.on { "on" } else { "off" }, clean(&f.name), stage.as_str().unwrap_or_default(), clean(&f.about));
            }
            println!("\nTo change one, write it below [flags] in {}, such as \"tools.search\" = true.", clean(&mine.display().to_string()));
            Ok(ExitCode::SUCCESS)
        }
        ConfigCmd::Show { workspace, with, json } => {
            let admin = match &with {
                Some(f) => Admin::from_text(&read(f)?, f),
                None => cfg.admin.read(),
            };
            let admin = admin.map_err(anyhow::Error::msg)?;
            let e = here(workspace, &admin)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({"administrator": admin.path, "user": mine, "settings": e.settings, "left_out": e.left_out}))?);
                return Ok(ExitCode::SUCCESS);
            }
            match &admin.path {
                Some(p) if with.is_some() => println!("As if {} were the administrator's file.\n", clean(&p.display().to_string())),
                Some(p) => println!("The administrator set some of this in {}.\n", clean(&p.display().to_string())),
                None => println!("There is no administrator's file ({}).\n", cfg.admin.path().display()),
            }
            for s in &e.settings {
                let from = if s.held.is_empty() { s.from.to_string() } else { format!("{}, {}", s.from, s.held) };
                println!("{:<32} {:<40} {from}", clean(&s.key), clean(&s.value));
            }
            if e.settings.iter().any(|s| s.held == "limited") {
                println!("\nlimited: you can be stricter, not looser.");
            }
            if !e.left_out.is_empty() {
                println!("\nLeft out:");
                for l in &e.left_out {
                    println!("  {}", clean(l));
                }
            }
            println!("\nYour settings: {}. An option, a variable or a client can choose otherwise for one session, except what is locked.", clean(&mine.display().to_string()));
            Ok(ExitCode::SUCCESS)
        }
        ConfigCmd::Migrate { file, dry_run } => {
            let f = file.unwrap_or_else(|| mine.clone());
            let at = clean(&f.display().to_string());
            let did = stewpot_core::user_config::migrate(&cfg.data_dir, &f, dry_run).with_context(|| at.clone())?;
            for d in &did {
                println!("{}", clean(d));
            }
            match (did.is_empty(), dry_run) {
                (true, _) => println!("{at} is up to date."),
                (_, true) => println!("Nothing was written."),
                _ => println!("{at} is up to date now. The earlier one is beside it, with the ending .before."),
            }
            Ok(ExitCode::SUCCESS)
        }
        ConfigCmd::Check { file: Some(f), whose } => {
            let text = read(&f)?;
            let r = match whose {
                Whose::Administrator => Admin::from_text(&text, &f).map(|_| ()),
                Whose::User => cfg.admin.read().and_then(|a| a.hold_file(&text, &f.display().to_string())).map(|(_, held)| {
                    for (key, why) in held {
                        println!("{} would not count: {}", clean(&key), clean(&why));
                    }
                }),
            };
            if let Err(e) = r {
                println!("{}", clean(&e));
                return Ok(ExitCode::FAILURE);
            }
            println!("{} has no mistakes.", clean(&f.display().to_string()));
            if whose == Whose::Administrator {
                for l in Admin::from_text(&text, &f).map(|a| out_of_reach(&cfg.data_dir, &a)).unwrap_or_default() {
                    println!("With it: {}", clean(&l));
                }
                println!("Put it at {}, where it, its folder and all above belong to the administrator and nobody else can write. Then run: stewpot config check", cfg.admin.path().display());
            }
            Ok(ExitCode::SUCCESS)
        }
        ConfigCmd::Check { file: None, .. } => {
            let mut ok = true;
            let mut say = |what: &str, r: Result<String, String>| match r {
                Ok(s) => println!("{what}: {}", clean(&s)),
                Err(e) => {
                    ok = false;
                    println!("{what}: {}", clean(&e));
                }
            };
            let admin = cfg.admin.read();
            let there = |a: &Admin| a.path.as_ref().map_or(format!("there is none ({})", cfg.admin.path().display()), |p| format!("{} is protected and has no mistakes", p.display()));
            say("Administrator", admin.as_ref().map(there).map_err(Clone::clone));
            let closed = admin.as_ref().map(|a| out_of_reach(&cfg.data_dir, a)).unwrap_or_default();
            let user = stewpot_core::config::user_file(&cfg.data_dir, &admin.unwrap_or_default());
            say("You", user.map(|_| if mine.exists() { format!("{} has no mistakes", mine.display()) } else { format!("no settings yet ({})", mine.display()) }));
            // No mistake: it may be meant.
            for l in closed {
                println!("{}", clean(&l));
            }
            Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
    }
}

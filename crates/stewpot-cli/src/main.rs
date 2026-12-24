//! `stewpot`: the command-line client and server.
//!
//! The CLI uses only the core's public API, the same API every SDK uses (P-1).

mod run;
mod setup;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use stewpot_protocol::{Mode, Scope};

/// One pot for every agent.
#[derive(Parser)]
#[command(name = "stewpot", version, about = "Stewpot: one pot for every agent", propagate_version = true)]
struct Cli {
    #[command(flatten)]
    common: Common,
    #[command(subcommand)]
    cmd: Cmd,
}

/// Options shared by every command.
#[derive(Args, Clone, Debug)]
pub struct Common {
    /// State directory (default ~/.stewpot).
    #[arg(long, global = true, env = "STEWPOT_DATA_DIR")]
    pub data_dir: Option<PathBuf>,
    /// Scratchpad root (default: the OS cache directory).
    #[arg(long, global = true, env = "STEWPOT_SCRATCH_DIR")]
    pub scratch_dir: Option<PathBuf>,
    /// Replace the model with a scripted fake (testing).
    #[arg(long, global = true, value_name = "SCRIPT.json")]
    pub fake_model: Option<PathBuf>,
    /// Log filter for stderr, e.g. `info` or `stewpot_core=debug`.
    #[arg(long, global = true, env = "STEWPOT_LOG", default_value = "warn")]
    pub log: String,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run an agent on a prompt, or start an interactive session.
    Run(run::RunArgs),
    /// Resume a session by ID or name.
    Resume {
        /// Session ID or name.
        session: String,
        /// Prompt to send after resuming.
        prompt: Option<String>,
        #[command(flatten)]
        opts: run::TurnOpts,
    },
    /// Serve the client protocol.
    Serve(ServeArgs),
    /// Trust a folder so its project config and instructions load (CSEC-1).
    Trust {
        /// Folder to trust (default: the current directory).
        path: Option<PathBuf>,
        /// List trusted folders instead.
        #[arg(long)]
        list: bool,
    },
    /// List sessions.
    Sessions {
        /// Only sessions in this workspace.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print a session's events as NDJSON.
    Events {
        /// Session ID.
        session: String,
        /// First sequence number.
        #[arg(long, default_value_t = 1)]
        from: u64,
    },
    /// Explain how the policy would decide a tool call, without running it.
    Explain {
        /// Tool name, e.g. core.shell.
        tool: String,
        /// Tool input as JSON, e.g. '{"command":"rm -rf build"}'.
        input: String,
        /// Mode to evaluate in.
        #[arg(long, value_parser = run::parse_mode, default_value = "manual")]
        mode: Mode,
        /// Workspace (default: the current directory).
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Manage access tokens for remote clients.
    Token {
        #[command(subcommand)]
        cmd: TokenCmd,
    },
    /// Check the installation: sandbox, providers, config.
    Doctor,
    /// Print the protocol JSON Schema.
    Schema,
}

#[derive(Args)]
struct ServeArgs {
    /// Serve one client on stdin/stdout (NDJSON JSON-RPC). The client gets every scope.
    #[arg(long, conflicts_with = "ws")]
    stdio: bool,
    /// Serve WebSocket clients; each needs a token.
    #[arg(long)]
    ws: bool,
    /// Address for --ws.
    #[arg(long, default_value = "127.0.0.1:7341")]
    bind: std::net::SocketAddr,
    /// TLS certificate chain (PEM). Required for a non-loopback bind.
    #[arg(long, requires = "tls_key")]
    tls_cert: Option<PathBuf>,
    /// TLS private key (PEM).
    #[arg(long, requires = "tls_cert")]
    tls_key: Option<PathBuf>,
    /// Browser origin allowed to connect (repeatable).
    #[arg(long = "allow-origin")]
    allow_origins: Vec<String>,
    /// Extra Host header value accepted (repeatable).
    #[arg(long = "allow-host")]
    allow_hosts: Vec<String>,
}

#[derive(Subcommand)]
enum TokenCmd {
    /// Issue a token. Prints it once; it is not stored.
    Issue {
        /// Preset: automation, read-only, interactive or admin.
        #[arg(long, default_value = "automation")]
        preset: String,
        /// Explicit scopes (comma-separated), instead of a preset.
        #[arg(long, value_delimiter = ',')]
        scopes: Vec<String>,
        /// Owner the token acts as (default: the current user).
        #[arg(long)]
        owner: Option<String>,
        /// Lifetime, e.g. 30m, 12h, 7d.
        #[arg(long, default_value = "24h")]
        ttl: String,
        /// Restrict to these session IDs.
        #[arg(long, value_delimiter = ',')]
        sessions: Vec<String>,
    },
    /// List issued tokens.
    List,
    /// Revoke a token by ID.
    Revoke {
        /// Token ID.
        id: String,
    },
}

fn parse_ttl(s: &str) -> Result<Duration> {
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = n.parse().context("ttl must start with a number")?;
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" | "" => n * 3600,
        "d" => n * 86400,
        _ => bail!("ttl unit must be s, m, h or d"),
    };
    Ok(Duration::from_secs(secs))
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let filter = tracing_subscriber::EnvFilter::try_new(&cli.common.log).unwrap_or_else(|_| "warn".into());
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).with_target(false).init();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
    match rt.block_on(real_main(cli)) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("stewpot: {e:#}");
            std::process::ExitCode::from(1)
        }
    }
}

async fn real_main(cli: Cli) -> Result<std::process::ExitCode> {
    let common = cli.common;
    match cli.cmd {
        Cmd::Run(args) => run::run(&common, args).await,
        Cmd::Resume { session, prompt, opts } => run::resume(&common, session, prompt, opts).await,
        Cmd::Serve(a) => serve(&common, a).await.map(|_| std::process::ExitCode::SUCCESS),
        Cmd::Trust { path, list } => {
            let cfg = setup::engine_config(&common)?;
            let trust = stewpot_core::config::Trust::new(&cfg.data_dir);
            if list {
                for t in trust.list() {
                    println!("{t}");
                }
            } else {
                let p = match path {
                    Some(p) => p,
                    None => std::env::current_dir()?,
                };
                std::fs::create_dir_all(&cfg.data_dir)?;
                trust.trust(&p)?;
                println!("trusted {}", stewpot_core::paths::normalize(&p).display());
                println!("Project config, hooks and instructions under this folder will load in new sessions.");
            }
            Ok(std::process::ExitCode::SUCCESS)
        }
        Cmd::Sessions { workspace, json } => {
            let engine = setup::engine(&common, None)?;
            let client = setup::local_client(&engine, Scope::ALL.to_vec()).0;
            let mut p = serde_json::json!({});
            if let Some(w) = workspace {
                p["workspace"] = serde_json::json!(std::path::absolute(w)?.display().to_string());
            }
            let r = engine.handle(&client, "session/list", p).await.map_err(|e| anyhow::anyhow!(e.message))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r["sessions"])?);
            } else {
                let empty = vec![];
                let sessions = r["sessions"].as_array().unwrap_or(&empty);
                if sessions.is_empty() {
                    println!("no sessions");
                }
                for s in sessions {
                    println!(
                        "{}  {:<8} {:<9} {}  {}",
                        s["session_id"].as_str().unwrap_or(""),
                        s["state"].as_str().unwrap_or(""),
                        s["mode"].as_str().unwrap_or(""),
                        s["created_at"].as_str().unwrap_or(""),
                        s["name"].as_str().map(|n| format!("{n}  ")).unwrap_or_default() + s["workspace"].as_str().unwrap_or("")
                    );
                }
            }
            Ok(std::process::ExitCode::SUCCESS)
        }
        Cmd::Events { session, from } => {
            let engine = setup::engine(&common, None)?;
            let client = setup::local_client(&engine, Scope::ALL.to_vec()).0;
            let r = engine
                .handle(&client, "events/read", serde_json::json!({"session_id": session, "from_seq": from}))
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            for e in r["events"].as_array().into_iter().flatten() {
                println!("{}", serde_json::to_string(e)?);
            }
            Ok(std::process::ExitCode::SUCCESS)
        }
        Cmd::Explain { tool, input, mode, workspace } => run::explain(&common, tool, input, mode, workspace).await,
        Cmd::Token { cmd } => token(&common, cmd),
        Cmd::Doctor => doctor(&common),
        Cmd::Schema => {
            println!("{}", serde_json::to_string_pretty(&stewpot_protocol::schema::document())?);
            Ok(std::process::ExitCode::SUCCESS)
        }
    }
}

async fn serve(common: &Common, a: ServeArgs) -> Result<()> {
    let engine = setup::engine(common, None)?;
    if a.ws {
        let cfg = setup::engine_config(common)?;
        let issuer = std::sync::Arc::new(stewpot_auth::TokenIssuer::open(&cfg.data_dir)?);
        let tls = match (&a.tls_cert, &a.tls_key) {
            (Some(c), Some(k)) => Some(stewpot_server::load_tls_config(c, k)?),
            _ => None,
        };
        let ws = stewpot_server::WsConfig {
            bind: a.bind,
            tls,
            allowed_origins: a.allow_origins,
            allowed_hosts: a.allow_hosts,
            ..Default::default()
        };
        let server = stewpot_server::WsServer::bind(engine.clone(), issuer, ws).await?;
        eprintln!(
            "stewpot listening on {}://{} (issue a token with `stewpot token issue`)",
            if a.tls_cert.is_some() { "wss" } else { "ws" },
            server.local_addr()
        );
        server
            .run_until(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await;
    } else {
        if !a.stdio {
            eprintln!("stewpot: serving on stdio (pass --ws for WebSocket)");
        }
        stewpot_server::serve_stdio(engine.clone(), Scope::ALL.to_vec()).await;
    }
    engine.shutdown().await;
    Ok(())
}

fn token(common: &Common, cmd: TokenCmd) -> Result<std::process::ExitCode> {
    let cfg = setup::engine_config(common)?;
    std::fs::create_dir_all(&cfg.data_dir)?;
    let issuer = stewpot_auth::TokenIssuer::open(&cfg.data_dir)?;
    match cmd {
        TokenCmd::Issue { preset, scopes, owner, ttl, sessions } => {
            let scopes: Vec<Scope> = if scopes.is_empty() {
                match preset.as_str() {
                    "automation" => stewpot_auth::presets::automation(),
                    "read-only" | "read_only" => stewpot_auth::presets::read_only(),
                    "interactive" => stewpot_auth::presets::interactive(),
                    "admin" => stewpot_auth::presets::admin(),
                    other => bail!("unknown preset {other}"),
                }
            } else {
                scopes.iter().map(|s| Scope::parse(s).with_context(|| format!("unknown scope {s}"))).collect::<Result<_>>()?
            };
            let owner = owner.unwrap_or_else(stewpot_server::current_user);
            let sessions = (!sessions.is_empty()).then(|| sessions.into_iter().map(stewpot_protocol::SessionId).collect());
            let (tok, info) = issuer.issue(&owner, &scopes, Some(parse_ttl(&ttl)?), sessions, None)?;
            eprintln!(
                "token {} for {} with scopes [{}], expires in {ttl}. It is shown once:",
                info.id,
                info.owner,
                info.scopes.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            );
            println!("{tok}");
        }
        TokenCmd::List => {
            for t in issuer.list()? {
                println!(
                    "{}  {:<12} {}  exp {}{}",
                    t.info.id,
                    t.info.owner,
                    t.info.scopes.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(","),
                    t.info.exp,
                    if t.revoked { "  REVOKED" } else { "" }
                );
            }
        }
        TokenCmd::Revoke { id } => {
            if issuer.revoke(&id)? {
                println!("revoked {id}; open connections using it close on their next request");
            } else {
                println!("{id} was already revoked");
            }
        }
    }
    Ok(std::process::ExitCode::SUCCESS)
}

fn doctor(common: &Common) -> Result<std::process::ExitCode> {
    let cfg = setup::engine_config(common)?;
    println!("stewpot {}", env!("CARGO_PKG_VERSION"));
    println!("protocol {}", stewpot_protocol::PROTOCOL_VERSION);
    println!("data dir   {}", cfg.data_dir.display());
    println!("scratch    {}", cfg.scratch_dir.display());
    println!();
    println!("{}", stewpot_sandbox::availability_report());
    println!();
    let reg = setup::providers(common)?;
    if reg.ids().is_empty() {
        println!("providers  none: set ANTHROPIC_API_KEY or OPENAI_API_KEY");
    } else {
        println!("providers  {}", reg.ids().join(", "));
        if let Some(m) = reg.default_model() {
            println!("default    {m}");
        }
    }
    let trust = stewpot_core::config::Trust::new(&cfg.data_dir);
    let cwd = std::env::current_dir()?;
    println!("cwd trust  {}", if trust.is_trusted(&cwd) { "trusted" } else { "not trusted (project config will not load; `stewpot trust`)" });
    Ok(std::process::ExitCode::SUCCESS)
}

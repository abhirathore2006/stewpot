//! `stewpot mcp`: which MCP servers there are, and signing in to them.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use clap::{Args, Subcommand};
use stewpot_core::config::Loader;
use stewpot_core::confine::{self, Around};
use stewpot_core::tool::PlanEnv;
use stewpot_mcp::sign_in::{prepare, sign_out, PrepareError, SignInOptions};
use stewpot_mcp::{ClientOptions, McpClient, SignIns};
use stewpot_protocol::{ConfigSource, McpServerSpec, Mode, RpcError, Scope};

use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum McpCmd {
    /// List the MCP servers that sessions in this folder use, and whether you are signed in.
    List {
        /// Project folder (default: the current directory).
        #[arg(long, short = 'C')]
        workspace: Option<PathBuf>,
    },
    /// Sign in to an MCP server in your browser, or sign in again to allow more.
    ///
    /// Run it in a terminal on the computer that runs Stewpot. Agents cannot read the sign-in.
    Login(LoginArgs),
    /// Sign out of an MCP server.
    Logout {
        /// Its name, as `stewpot mcp list` shows it, or its address.
        server: String,
        /// Project folder (default: the current directory).
        #[arg(long, short = 'C')]
        workspace: Option<PathBuf>,
    },
    /// Be an MCP server on stdio, so that another program can give Stewpot work and follow it.
    ///
    /// The program starts this command itself. It cannot answer requests for permission: you do, with
    /// `stewpot approvals` or in the web app. Its work stops when the program ends this command.
    Serve(ServeArgs),
}

#[derive(Args)]
pub struct ServeArgs {
    /// Project folder the program may have work done in. Can be repeated; the first is the usual
    /// one (default: the current directory).
    #[arg(long, value_name = "FOLDER")]
    folder: Vec<PathBuf>,
    /// Mode for new sessions (plan, manual or auto). The program can only ask for plan.
    #[arg(long, value_parser = crate::run::parse_mode)]
    mode: Option<Mode>,
    /// Model for new sessions. `external/NAME` is one of your other agents.
    #[arg(long)]
    model: Option<String>,
    /// How long a request for permission waits for you before it is refused, such as 30m or 12h.
    #[arg(long, default_value = "1h", value_parser = crate::wait_time)]
    approval_wait: Duration,
    /// Accept auto mode without a sandbox (SBX-7).
    #[arg(long)]
    acknowledge_no_sandbox: bool,
}

#[derive(Args)]
pub struct LoginArgs {
    /// Its name, as `stewpot mcp list` shows it.
    server: String,
    /// Project folder (default: the current directory).
    #[arg(long, short = 'C')]
    workspace: Option<PathBuf>,
    /// Ask for this permission too. Can be repeated.
    #[arg(long, value_name = "SCOPE")]
    scope: Vec<String>,
    /// ID you got by registering Stewpot at the sign-in service yourself.
    #[arg(long, value_name = "ID")]
    client_id: Option<String>,
    /// That registration has a secret too. It is asked for and not shown.
    #[arg(long)]
    client_secret: bool,
    /// Address of a client metadata document that you host for Stewpot, for services that read them.
    #[arg(long, value_name = "URL")]
    client_document: Option<String>,
    /// Port on this computer for the answer, if your registration names one (default: any free one).
    #[arg(long)]
    port: Option<u16>,
    /// Allow a server or sign-in service on this computer or inside your network.
    #[arg(long)]
    allow_internal: bool,
    /// Print the address instead of opening a browser.
    #[arg(long)]
    no_browser: bool,
    /// The browser is on another computer: paste the address it ends at.
    #[arg(long)]
    paste: bool,
}

/// The servers of a folder, and for each program on this computer what it may use.
fn with_reach(common: &Common, workspace: Option<PathBuf>) -> Result<(PathBuf, Vec<(McpServerSpec, String)>)> {
    let cfg = setup::engine_config(common)?;
    let ws = match workspace {
        Some(p) => std::path::absolute(p)?,
        None => std::env::current_dir()?,
    };
    let env = PlanEnv { workspace: stewpot_core::paths::normalize(&ws), scratch: cfg.scratch_dir.clone(), home: cfg.home.clone(), project: None };
    let admin = cfg.admin.read().map_err(anyhow::Error::msg)?;
    let loaded = Loader { data_dir: &cfg.data_dir, admin: &admin, env: &env }.load(&[ConfigSource::User, ConfigSource::Project]);
    let mut deny = stewpot_core::paths::closed(&cfg.home, &cfg.data_dir);
    deny.extend(loaded.deny.iter().cloned());
    let (sandbox, owner) = (stewpot_sandbox::detect(), stewpot_server::current_user());
    let around = Around { sandbox: &sandbox, home: &cfg.home, workspace: &env.workspace, data_dir: &cfg.data_dir, owner: &owner, deny: &deny, limits: loaded.command_limits() };
    let servers = loaded.mcp_servers.iter().map(|s| {
        if let Err(why) = admin.check_server(&s.spec) {
            return (s.spec.clone(), format!("Not used: {why}."));
        }
        let run = match confine::any_server(&around, &loaded.sandbox_allow, s, None) {
            Ok(run) => run,
            Err(why) => return (s.spec.clone(), format!("Not used: {why}")),
        };
        let reach = match run.sandbox {
            Some(c) => format!("In the sandbox. {}", c.reach()),
            None => "Outside the sandbox: it can do what you can.".into(),
        };
        (s.spec.clone(), reach)
    });
    let servers = servers.collect();
    Ok((cfg.data_dir, servers))
}

fn servers(common: &Common, workspace: Option<PathBuf>) -> Result<(PathBuf, Vec<McpServerSpec>)> {
    let (dir, all) = with_reach(common, workspace)?;
    Ok((dir, all.into_iter().map(|s| s.0).collect()))
}

/// The address a sign-in is kept under, as the sign-in itself writes it.
fn same(kept: &str, url: &str) -> bool {
    kept.trim_end_matches('/') == url.split('#').next().unwrap_or_default().trim_end_matches('/')
}

fn minutes(until: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    match until.saturating_sub(now) / 60 {
        m @ 0..=119 => format!("{m} min"),
        m @ 120..=2879 => format!("{} h", m / 60),
        m => format!("{} days", m / 1440),
    }
}

fn list(common: &Common, workspace: Option<PathBuf>) -> Result<()> {
    let (dir, servers) = with_reach(common, workspace)?;
    if servers.is_empty() {
        println!("No MCP servers are configured for this folder.");
    }
    let mut kept = stewpot_auth::mcp_sign_ins(&dir);
    for (s, reach) in &servers {
        let Some(url) = &s.url else {
            println!("{:<20} runs {}\n{:<20} {}", clean(&s.name), clean(s.command.as_deref().unwrap_or("nothing")), "", clean(reach));
            continue;
        };
        println!("{:<20} {}", clean(&s.name), clean(url));
        if let Some(i) = kept.iter().position(|k| same(&k.server, url)) {
            println!("{:<20} {}", "", state(&kept.remove(i)));
        }
    }
    for k in kept {
        println!("{:<20} {}\n{:<20} {}", "(not used here)", clean(&k.server), "", state(&k));
    }
    Ok(())
}

fn state(s: &stewpot_auth::McpSignIn) -> String {
    let Some(t) = &s.tokens else { return "the sign-in has ended; sign in again".into() };
    let mut line = format!("signed in through {}", clean(&s.issuer));
    if !t.scopes.is_empty() {
        line += &format!(", may use: {}", clean(&t.scopes.join(" ")));
    }
    match (&t.refresh, t.expires_at) {
        (None, Some(at)) => line += &format!(", for {} more", minutes(at)),
        (Some(_), _) => line += ", renewed by itself",
        (None, None) => {}
    }
    if !s.missing.is_empty() {
        line += &format!("; it also wanted {}: sign in again to allow that", clean(&s.missing.join(" ")));
    }
    line
}

async fn login(common: &Common, a: LoginArgs) -> Result<()> {
    // Only a person starts a sign-in. Commands that agents run have no terminal.
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        bail!("signing in needs you at a terminal; run it there yourself");
    }
    let (dir, servers) = servers(common, a.workspace)?;
    let spec = servers.into_iter().find(|s| s.name == a.server).ok_or_else(|| anyhow!("there is no MCP server {:?} here; `stewpot mcp list` shows them", a.server))?;
    setup::engine_config(common)?.admin.read().and_then(|admin| admin.check_server(&spec)).map_err(anyhow::Error::msg)?;
    let Some(url) = spec.url.clone() else { bail!("{} is a program on this computer. It gets what it needs from `env` in its configuration", clean(&spec.name)) };
    if spec.headers.keys().any(|k| k.eq_ignore_ascii_case("authorization")) {
        bail!("{} has an Authorization header in its configuration, which is used instead of a sign-in", clean(&spec.name));
    }
    let mut opts = SignInOptions {
        allow_internal: a.allow_internal,
        client_id: a.client_id,
        client_secret: None,
        client_document: a.client_document,
        port: a.port,
        scopes: a.scope,
    };
    let secret = || -> Result<String> {
        eprint!("Client secret, not shown: ");
        let v = crate::hidden_line();
        eprintln!();
        Ok(v?.trim().to_string())
    };
    if a.client_secret {
        if opts.client_id.is_none() {
            bail!("--client-secret goes with --client-id");
        }
        opts.client_secret = Some(secret()?).filter(|s| !s.is_empty());
    }
    let mut got = prepare(&dir, &url, opts.clone()).await;
    if let Err(PrepareError::NeedsClientId { issuer }) = &got {
        println!("{} does not let programs register themselves.", clean(issuer));
        println!("Register Stewpot there as a native app with the redirect address http://127.0.0.1/callback, and enter the client ID you get.");
        print!("Client ID: ");
        std::io::stdout().flush()?;
        let mut id = String::new();
        std::io::stdin().read_line(&mut id)?;
        opts.client_id = Some(id.trim().to_string()).filter(|i| !i.is_empty());
        if opts.client_id.is_none() {
            bail!("no ID given; nothing was changed");
        }
        opts.client_secret = Some(secret()?).filter(|s| !s.is_empty());
        got = prepare(&dir, &url, opts).await;
    }
    let p = match got {
        Ok(p) => p,
        Err(PrepareError::Failed(e)) => bail!("{}", clean(&e)),
        Err(PrepareError::NeedsClientId { .. }) => bail!("the sign-in service needs a client ID"),
    };
    println!("Server:          {} at {}", clean(&spec.name), clean(&url));
    println!("Sign-in service: {}", clean(p.issuer()));
    println!("Asks to allow:   {}", if p.scopes().is_empty() { "whatever the service decides".into() } else { clean(&p.scopes().join(" ")) });
    println!("\nContinue in your browser, and stop there if any of this is not what you expect:\n\n{}\n", p.url());
    let entry = if a.paste {
        println!("At the end the browser shows an address it cannot open, starting with http://127.0.0.1.");
        eprint!("Paste it here (it is not shown): ");
        let line = crate::hidden_line();
        eprintln!();
        p.finish_with(&line?).await
    } else {
        if !a.no_browser {
            crate::open_browser(p.url());
        }
        p.finish(Duration::from_secs(600)).await
    };
    let entry = entry.map_err(|e| anyhow!("{}", clean(&e)))?;
    println!("Signed in to {}. Agents cannot read the sign-in.", clean(&spec.name));
    if entry.tokens.as_ref().is_some_and(|t| t.refresh.is_none()) {
        println!("The service gave no way to renew it, so you will have to sign in again when it ends.");
    }
    let client = McpClient::connect(&spec, ClientOptions { sign_ins: Some(SignIns::new(&dir)), ..Default::default() }).await;
    let tools = match &client {
        Ok(c) => c.list_tools().await,
        Err(e) => Err(e.clone()),
    };
    match tools {
        Ok(t) => println!("Tools it offers: {}. New sessions can use them.", t.len()),
        Err(e) => println!("But the server did not answer as expected: {}", clean(&e.to_string())),
    }
    if let Ok(c) = client {
        c.shutdown().await;
    }
    Ok(())
}

async fn logout(common: &Common, server: &str, workspace: Option<PathBuf>) -> Result<()> {
    let (dir, servers) = servers(common, workspace)?;
    let url = servers.iter().find(|s| s.name == server).and_then(|s| s.url.clone()).unwrap_or_else(|| server.to_string());
    let kept = stewpot_auth::mcp_sign_ins(&dir).into_iter().find(|k| same(&k.server, &url));
    let Some(kept) = kept else { bail!("you are not signed in to {}", clean(server)) };
    match sign_out(&dir, &kept.server).await.map_err(|e| anyhow!("{}", clean(&e)))? {
        Some(true) => println!("Signed out of {}.", clean(server)),
        _ => println!("Signed out here, but {} did not confirm it. You may be able to remove Stewpot in your account there.", clean(&kept.issuer)),
    }
    Ok(())
}

pub async fn main(common: &Common, cmd: McpCmd) -> Result<()> {
    match cmd {
        McpCmd::List { workspace } => list(common, workspace),
        McpCmd::Login(a) => login(common, a).await,
        McpCmd::Logout { server, workspace } => logout(common, &server, workspace).await,
        McpCmd::Serve(a) => serve(common, a).await,
    }
}

struct Through(setup::Backend);

#[async_trait::async_trait]
impl stewpot_adapters::mcp_server::Calls for Through {
    async fn call(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value, RpcError> {
        self.0.call(method, params).await
    }
}

async fn serve(common: &Common, a: ServeArgs) -> Result<()> {
    if a.mode == Some(Mode::Dangerous) {
        bail!("programs never get sessions in dangerous mode");
    }
    let depth = setup::depth();
    let backend = match common.remote() {
        Some(_) => setup::Backend::open(common, setup::Patience::Waiting).await?.0,
        None => {
            let engine = setup::engine_for_programs(common, a.approval_wait)?;
            let mut scopes = vec![Scope::ReadEvents, Scope::SendTurns];
            // You chose the mode here; no tool can.
            scopes.extend(a.mode.map(|_| Scope::ChangeMode));
            let client = setup::local_client(&engine, scopes).0;
            setup::Backend::Local(engine, client)
        }
    };
    let local = backend.remote().is_none();
    let mut folders = vec![];
    for f in &a.folder {
        folders.push(PathBuf::from(backend.folder(Some(f))?));
    }
    if folders.is_empty() {
        let here = PathBuf::from(backend.folder(None)?);
        // Programs without a project start their servers there, and that would open everything.
        if local && (here.parent().is_none() || dirs::home_dir().is_some_and(|h| h.starts_with(&here))) {
            bail!("say which project folder the program may have work done in: stewpot mcp serve --folder /path/to/project");
        }
        folders.push(here);
    }
    if let Some(f) = folders.iter().find(|f| local && !f.is_dir()) {
        bail!("{} is not a folder", f.display());
    }
    let opts = stewpot_adapters::McpServeOptions {
        folders,
        local,
        mode: a.mode,
        model: a.model,
        acknowledge_no_sandbox: a.acknowledge_no_sandbox,
        config_sources: serde_json::json!([{"kind": "user"}, {"kind": "project"}]),
        ..Default::default()
    };
    let scopes = vec![Scope::ReadEvents, Scope::SendTurns];
    let calls = std::sync::Arc::new(Through(backend.clone()));
    let server = std::sync::Arc::new(stewpot_adapters::McpServer::new(opts));
    let stopped = tokio::select! {
        _ = stewpot_adapters::serve_mcp(server, calls, scopes, depth, tokio::io::stdin(), tokio::io::stdout()) => false,
        _ = crate::stop_signal() => true,
    };
    backend.shutdown().await;
    if stopped {
        // Reading the input cannot be interrupted, and would hold up the end.
        std::process::exit(0);
    }
    Ok(())
}

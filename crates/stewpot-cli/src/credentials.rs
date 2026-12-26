//! `stewpot credentials`: secrets that agents' commands use without having them (CLD-7).

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Subcommand};
use stewpot_auth::{Credential, CredentialForm};
use stewpot_core::credentials::{CredentialRule, CredentialStore, CredentialValue};

use crate::approvals::run_by_an_agent;
use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum CredentialCmd {
    /// Store one, for exact hosts. Asks for the value, or reads it from a pipe.
    Add(Box<AddArgs>),
    /// Show what is stored and where each goes. Never shows a value.
    List,
    /// Forget one. Commands that run now cannot use it any more either.
    Remove {
        /// Its name.
        name: String,
    },
}

#[derive(Args)]
pub struct AddArgs {
    /// A name for it.
    name: String,
    /// Host it is for, such as api.github.com, or host:port. No wildcards. May be repeated.
    #[arg(long = "host", required = true)]
    hosts: Vec<String>,
    /// Only for this method, such as GET. May be repeated. By default for all.
    #[arg(long = "method")]
    methods: Vec<String>,
    /// Only for this path and what is below it, such as /repos/me/project.
    #[arg(long)]
    path: Option<String>,
    /// Header that carries it.
    #[arg(long, default_value = "Authorization")]
    header: String,
    /// Text before the value in the header. By default "Bearer " in Authorization, and nothing in others.
    #[arg(long, conflicts_with = "basic")]
    prefix: Option<String>,
    /// Send it as the password of this user (HTTP Basic), as git servers want it.
    #[arg(long, value_name = "USER")]
    basic: Option<String>,
    /// Set this variable to a placeholder, for programs that do not start without a key.
    #[arg(long, value_name = "VARIABLE")]
    env: Option<String>,
    /// Do not ask at the first use in each session that you give it to.
    #[arg(long)]
    no_ask: bool,
    /// The host may be on this computer or inside your network.
    #[arg(long)]
    allow_internal: bool,
    /// Also trust the certificate authorities in this PEM file, for these hosts only.
    #[arg(long, value_name = "FILE")]
    ca_file: Option<PathBuf>,
}

/// The stored credentials, for the engine.
pub struct Stored(pub PathBuf);

impl Stored {
    /// Everything that must not turn up in what sessions keep.
    pub fn secrets(&self) -> Vec<String> {
        stewpot_auth::credentials(&self.0).unwrap_or_default().values().flat_map(Credential::forms).collect()
    }
}

impl CredentialStore for Stored {
    fn rules(&self) -> Result<Vec<CredentialRule>, String> {
        let all = stewpot_auth::credentials(&self.0).map_err(|e| e.to_string())?;
        Ok(all.into_iter().map(|(name, c)| rule(name, c)).collect())
    }

    fn value(&self, id: &str) -> Option<CredentialValue> {
        let c = stewpot_auth::credentials(&self.0).ok()?.into_values().find(|c| c.id == id)?;
        Some(CredentialValue { header: c.header_value(), hide: c.forms() })
    }
}

fn rule(name: String, c: Credential) -> CredentialRule {
    CredentialRule {
        id: c.id,
        name,
        hosts: c.hosts,
        methods: c.methods,
        path: c.path,
        header: c.header,
        env: c.env,
        allow_internal: c.allow_internal,
        ca_pem: c.ca_pem,
        ask: !c.no_ask,
    }
}

fn is_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

/// An exact host and port. An address in numbers has no name to check a certificate against.
fn host(s: &str, internal: bool) -> Result<(String, u16)> {
    let bad = || anyhow!("{} is not a host; give its name, such as api.example.com or api.example.com:8443", clean(s));
    if s.contains(['*', '/', '@', '?', '#', '\\']) || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad());
    }
    let u = tokio_tungstenite::tungstenite::http::Uri::try_from(format!("https://{s}/")).map_err(|_| bad())?;
    let name = u.host().unwrap_or_default().to_ascii_lowercase();
    let label = |l: &str| !l.is_empty() && l.len() < 64 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    // A last part in digits makes the whole an address, in any spelling: 127.1, 0x7f.1.
    let numbers = name.rsplit('.').next().is_some_and(|l| l.starts_with(|c: char| c.is_ascii_digit()));
    if !name.split('.').all(label) || numbers {
        return Err(bad());
    }
    if !name.contains('.') && !internal {
        bail!("{name} has no domain; use --allow-internal if it is inside your network");
    }
    let port = match s.rsplit_once(':') {
        Some((_, p)) => p.parse().ok().filter(|p| *p != 0).ok_or_else(bad)?,
        None => 443,
    };
    Ok((name, port))
}

/// Everything but the value, checked.
fn checked(a: &AddArgs) -> Result<Credential> {
    if !is_token(&a.name) {
        bail!("a name has letters, digits, - and _");
    }
    let hosts = a.hosts.iter().map(|h| host(h, a.allow_internal)).collect::<Result<Vec<_>>>()?;
    let methods: Vec<String> = a.methods.iter().map(|m| m.to_ascii_uppercase()).collect();
    if let Some(m) = methods.iter().find(|m| !m.bytes().all(|b| b.is_ascii_uppercase()) || m.is_empty() || matches!(m.as_str(), "CONNECT" | "TRACE")) {
        bail!("{} is not a method it can be for", clean(m));
    }
    if let Some(p) = &a.path {
        let plain = p.starts_with('/') && !p.contains("//") && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"/-._~".contains(&b)) && !p.split('/').any(|s| matches!(s, "." | ".."));
        if !plain {
            bail!("a path starts with / and is written plainly, such as /repos/me/project");
        }
    }
    let lower = a.header.to_ascii_lowercase();
    let reserved = ["host", "connection", "content-length", "transfer-encoding", "accept-encoding", "upgrade", "te", "trailer", "expect", "range", "proxy-authorization", "cookie"];
    if !is_token(&a.header) || reserved.contains(&lower.as_str()) {
        bail!("{} cannot carry a credential", clean(&a.header));
    }
    let form = match (&a.basic, &a.prefix) {
        (Some(_), _) if lower != "authorization" => bail!("--basic is for the header Authorization"),
        (Some(u), _) if u.contains(':') || !visible(u) => bail!("a user name has no colon and only plain characters"),
        (Some(u), _) => CredentialForm::Basic(u.clone()),
        (None, Some(p)) if !p.is_empty() && !visible(p) => bail!("the prefix has characters that a header cannot carry"),
        (None, Some(p)) => CredentialForm::After(p.clone()),
        (None, None) => CredentialForm::After(if lower == "authorization" { "Bearer ".into() } else { String::new() }),
    };
    if let Some(e) = &a.env {
        let upper = e.to_ascii_uppercase();
        let used = ["PATH", "HOME", "SHELL", "TMPDIR", "TMP", "TEMP", "ENV", "BASH_ENV", "USER", "IFS"].contains(&upper.as_str());
        if !is_token(e) || e.contains('-') || e.starts_with(|c: char| c.is_ascii_digit()) || used || ["LD_", "DYLD_"].iter().any(|p| upper.starts_with(p)) || ["PROXY", "CA_BUNDLE", "CERT", "CAINFO", "GIT_CONFIG"].iter().any(|p| upper.contains(p)) {
            bail!("{} cannot hold a placeholder", clean(e));
        }
    }
    let ca_pem = match &a.ca_file {
        Some(f) => {
            let pem = std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?;
            stewpot_net::check_authorities(&pem).map_err(|e| anyhow!("{}: {e}", f.display()))?;
            Some(pem)
        }
        None => None,
    };
    Ok(Credential {
        id: uuid::Uuid::now_v7().simple().to_string(),
        hosts,
        methods,
        path: a.path.clone(),
        header: a.header.clone(),
        form,
        env: a.env.clone(),
        allow_internal: a.allow_internal,
        ca_pem,
        no_ask: a.no_ask,
        value: String::new(),
    })
}

/// Only what a header can carry.
fn visible(s: &str) -> bool {
    s.bytes().all(|b| (b' '..=b'~').contains(&b))
}

/// Typed without showing it, or from a pipe.
fn read_value() -> Result<String> {
    let v = if std::io::stdin().is_terminal() {
        eprint!("Value (not shown): ");
        let v = crate::hidden_line()?;
        eprintln!();
        v
    } else {
        std::io::read_to_string(std::io::stdin().lock())?
    };
    let v = v.trim().to_string();
    // A short one would also match harmless text, and could then not be covered in answers.
    if v.len() < 8 {
        bail!("the value has fewer than 8 characters");
    }
    if v.len() > 8192 || !visible(&v) || v.contains(' ') {
        bail!("the value has characters that a header cannot carry; it is one line of plain characters without spaces");
    }
    Ok(v)
}

/// There is a person at a terminal. The value itself may come from a pipe.
fn at_a_terminal() -> bool {
    if !std::io::stderr().is_terminal() {
        return false;
    }
    #[cfg(unix)]
    let tty = std::fs::File::open("/dev/tty").is_ok();
    #[cfg(not(unix))]
    let tty = std::io::stdin().is_terminal();
    tty
}

fn show(r: &CredentialRule) {
    let port = |p: u16| if p == 443 { String::new() } else { format!(":{p}") };
    let to: Vec<_> = r.hosts.iter().map(|(h, p)| format!("https://{h}{}{}", port(*p), r.path.as_deref().unwrap_or("/"))).collect();
    let methods = if r.methods.is_empty() { "all methods".into() } else { r.methods.join(", ") };
    println!("{}  {methods} to {}", clean(&r.name), clean(&to.join(", ")));
    println!("    in the header {}{}", clean(&r.header), if r.ask { ", after asking you once in each session" } else { ", without asking" });
    if let Some(e) = &r.env {
        println!("    {} holds a placeholder", clean(e));
    }
    if r.allow_internal || r.ca_pem.is_some() {
        println!("    {}", [(r.allow_internal, "may be inside your network"), (r.ca_pem.is_some(), "with its own certificate authority")].iter().filter(|x| x.0).map(|x| x.1).collect::<Vec<_>>().join(", "));
    }
}

pub fn main(common: &Common, cmd: CredentialCmd) -> Result<()> {
    if common.remote().is_some() {
        bail!("credentials are set up on the computer that runs Stewpot");
    }
    if !matches!(cmd, CredentialCmd::List) {
        if !at_a_terminal() {
            bail!("changing credentials needs you at a terminal; run it there yourself");
        }
        if run_by_an_agent() {
            bail!("a command that Stewpot started cannot change credentials; run it in a terminal of your own");
        }
    }
    let dir: &Path = &setup::engine_config(common)?.data_dir;
    match cmd {
        CredentialCmd::Add(a) => {
            let mut c = checked(&a)?;
            let taken = || anyhow!("there is a credential named {} already; remove it first", a.name);
            if stewpot_auth::credentials(dir)?.contains_key(&a.name) {
                return Err(taken());
            }
            c.value = read_value()?;
            if !stewpot_auth::add_credential(dir, &a.name, c.clone())? {
                return Err(taken());
            }
            show(&rule(a.name.clone(), c));
            println!("No session uses it until you name it: stewpot run --credential {}", a.name);
        }
        CredentialCmd::List => {
            let all = Stored(dir.to_path_buf()).rules().map_err(anyhow::Error::msg)?;
            if all.is_empty() {
                println!("There are no credentials.");
            }
            all.iter().for_each(show);
        }
        CredentialCmd::Remove { name } => {
            if !stewpot_auth::remove_credential(dir, &name)? {
                bail!("there is no credential named {}", clean(&name));
            }
            println!("Removed. The service that gave it to you still accepts it until you end it there.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_exact_names() {
        assert_eq!(host("API.example.com", false).unwrap(), ("api.example.com".into(), 443));
        assert_eq!(host("api.example.com:8443", false).unwrap(), ("api.example.com".into(), 8443));
        assert_eq!(host("localhost:9", true).unwrap(), ("localhost".into(), 9));
        for h in ["", "*.example.com", "https://a.com", "a.com/x", "u@a.com", "1.2.3.4", "127.1", "0x7f.1", "[::1]", "::1", "a.com:0", "a.com:x", "a..com", "a.com.", "a b.com", "localhost", "a.com:99999"] {
            assert!(host(h, false).is_err(), "{h:?}");
        }
    }
}

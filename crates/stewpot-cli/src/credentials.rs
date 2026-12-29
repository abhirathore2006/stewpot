//! `stewpot credentials`: secrets that agents' commands use without having them (CLD-7).

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Subcommand};
use stewpot_auth::{Credential, CredentialForm};
use stewpot_core::credentials::{check_goes, check_host, check_value, is_token, visible, CredentialRule, CredentialStore, CredentialValue};

use crate::approvals::run_by_an_agent;
use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum CredentialCmd {
    /// Store one, for exact hosts. Asks for the value, or reads it from a pipe. A person has to be at a terminal in either case.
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

    fn put(&self, name: &str, r: &CredentialRule, prefix: &str, value: &str) -> Result<String, String> {
        let id = uuid::Uuid::now_v7().simple().to_string();
        let new = Credential {
            id: id.clone(),
            hosts: r.hosts.clone(),
            methods: r.methods.clone(),
            path: r.path.clone(),
            header: r.header.clone(),
            form: CredentialForm::After(prefix.into()),
            env: r.env.clone(),
            allow_internal: r.allow_internal,
            ca_pem: r.ca_pem.clone(),
            no_ask: !r.ask,
            value: value.into(),
        };
        self.remove(name)?;
        match stewpot_auth::add_credential(&self.0, name, new).map_err(|e| e.to_string())? {
            true => Ok(id),
            false => Err(format!("another program stored {name} just now")),
        }
    }

    fn remove(&self, name: &str) -> Result<(), String> {
        stewpot_auth::remove_credential(&self.0, name).map(|_| ()).map_err(|e| e.to_string())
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

/// Everything but the value, checked.
fn checked(a: &AddArgs) -> Result<Credential> {
    if !is_token(&a.name) {
        bail!("a name has letters, digits, - and _");
    }
    let hosts = a.hosts.iter().map(|h| check_host(h, a.allow_internal).map_err(|e| anyhow!("{}", clean(&e)))).collect::<Result<Vec<_>>>()?;
    let methods: Vec<String> = a.methods.iter().map(|m| m.to_ascii_uppercase()).collect();
    check_goes(&methods, a.path.as_deref(), &a.header, a.env.as_deref()).map_err(|e| anyhow!("{}", clean(&e)))?;
    let lower = a.header.to_ascii_lowercase();
    let form = match (&a.basic, &a.prefix) {
        (Some(_), _) if lower != "authorization" => bail!("--basic is for the header Authorization"),
        (Some(u), _) if u.contains(':') || !visible(u) => bail!("a user name has no colon and only plain characters"),
        (Some(u), _) => CredentialForm::Basic(u.clone()),
        (None, Some(p)) if !p.is_empty() && !visible(p) => bail!("the prefix has characters that a header cannot carry"),
        (None, Some(p)) => CredentialForm::After(p.clone()),
        (None, None) => CredentialForm::After(if lower == "authorization" { "Bearer ".into() } else { String::new() }),
    };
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

/// Typed without showing it, or from a pipe.
pub fn read_value() -> Result<String> {
    let v = if std::io::stdin().is_terminal() {
        eprint!("Value (not shown): ");
        let v = crate::hidden_line()?;
        eprintln!();
        v
    } else {
        std::io::read_to_string(std::io::stdin().lock())?
    };
    let v = v.trim().to_string();
    check_value(&v).map_err(|e| anyhow!(e))?;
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
    use stewpot_core::credentials::check_host as host;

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

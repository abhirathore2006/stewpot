//! `stewpot connect` and `disconnect`: this computer's sign-ins to Stewpot elsewhere (CLD-45).

use std::io::{BufRead, IsTerminal, Read};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::Args;
use stewpot_auth::RemoteLogin;
use tokio::sync::mpsc;

use crate::remote::{self, Remote};
use crate::tui::clean;
use crate::{setup, Common};

#[derive(Args)]
pub struct ConnectArgs {
    /// Its address, such as https://pot.example.com. Leave it out if the link you paste has the
    /// right one. A wss:// address is one from `stewpot service --ws`, and needs a token.
    address: Option<String>,
    /// Name to use with --remote (default: the host name).
    #[arg(long)]
    name: Option<String>,
    /// Folder there to work in unless you name another one with -C.
    #[arg(long)]
    folder: Option<String>,
    /// File with the certificate (PEM) to trust for this address, if a public authority did not sign it.
    #[arg(long, value_name = "CERT.pem")]
    ca: Option<PathBuf>,
    /// List what this computer is signed in to.
    #[arg(long, conflicts_with_all = ["address", "name", "folder", "ca"])]
    list: bool,
}

/// Read a secret line: hidden in a terminal, or piped in.
fn secret(what: &str) -> Result<String> {
    let line = if std::io::stdin().is_terminal() {
        eprint!("{what} (it is not shown): ");
        let l = crate::hidden_line();
        eprintln!();
        l?
    } else {
        let mut l = String::new();
        std::io::stdin().lock().take(8192).read_line(&mut l)?;
        l
    };
    let line = line.trim().to_string();
    if line.is_empty() {
        bail!("nothing was pasted");
    }
    Ok(line)
}

/// The address and the code of a sign-in link. A bare code has no address.
fn link(text: &str) -> (Option<&str>, &str) {
    let Some((address, rest)) = text.split_once('#') else { return (None, text) };
    let code = rest.split('&').find_map(|p| p.strip_prefix("code=")).unwrap_or_default();
    (Some(address), code)
}

/// One spelling of an address, without a path.
fn normal(address: &str) -> Result<String> {
    let socket = address.starts_with("ws://") || address.starts_with("wss://");
    let origin = stewpot_server::web_origin(&if socket { address.replacen("ws", "http", 1) } else { address.to_string() });
    let origin = origin.with_context(|| format!("{address} is not an address like https://pot.example.com"))?;
    Ok(if socket { origin.replacen("http", "ws", 1) } else { origin })
}

fn this_computer() -> String {
    #[cfg(unix)]
    let host = {
        let mut b = [0u8; 256];
        // SAFETY: a valid buffer, one byte longer than the length given, so it ends in a zero.
        unsafe { libc::gethostname(b.as_mut_ptr().cast(), b.len() - 1) };
        String::from_utf8_lossy(&b).split('\0').next().unwrap_or_default().to_string()
    };
    #[cfg(not(unix))]
    let host = std::env::var("COMPUTERNAME").unwrap_or_default();
    format!("Command line on {}", if host.is_empty() { "a computer" } else { host.split('.').next().unwrap_or_default() })
}

pub async fn connect(common: &Common, a: ConnectArgs) -> Result<()> {
    let data = setup::engine_config(common)?.data_dir;
    let known = stewpot_auth::remotes(&data)?;
    if a.list {
        if known.is_empty() {
            println!("not signed in to any other Stewpot");
        }
        for (name, r) in known {
            println!("{name:<20} {}  {}", r.url, r.folder.unwrap_or_default());
        }
        return Ok(());
    }
    if a.address.as_deref().is_some_and(|x| x.contains("code=") || x.contains("stp_")) {
        bail!("leave the code out of the command, where others on this computer could see it. Run `stewpot connect` and paste the link when asked");
    }
    let ca = a.ca.map(|f| std::fs::read_to_string(&f).with_context(|| f.display().to_string())).transpose()?;
    let mut pasted = None;
    let url = match (&a.address, a.name.as_ref().and_then(|n| known.get(n))) {
        (Some(x), _) => normal(x)?,
        (None, Some(r)) => r.url.clone(),
        (None, None) => {
            let text = secret("Paste the link from `stewpot web login`")?;
            let Some(address) = link(&text).0 else { bail!("that is not a link. Give the address too: stewpot connect https://pot.example.com") };
            let url = normal(address)?;
            pasted = Some(text);
            url
        }
    };
    let host = url.split_once("://").map_or("", |(_, h)| h);
    let same = known.iter().find(|(_, r)| r.url == url).map(|(n, _)| n.clone());
    let name = a.name.clone().or(same).unwrap_or_else(|| host.to_string());
    if name.is_empty() || name.chars().any(|c| c.is_control() || c.is_whitespace()) {
        bail!("a name has no spaces");
    }
    if let Some(r) = known.get(&name).filter(|r| r.url != url) {
        bail!("{name} is {} already. Choose another --name, or run: stewpot disconnect {name}", r.url);
    }
    // A sign-in that still works stays; only the folder or the certificate changes.
    let old = known.get(&name).filter(|r| r.url == url).cloned();
    let mut login = None;
    if let Some(mut r) = old.clone().filter(|_| pasted.is_none()) {
        r.ca = ca.clone().or(r.ca);
        match test(&name, &r).await {
            Ok(()) => {
                println!("Already signed in.");
                login = Some(r);
            }
            Err(e) if e.to_string().contains(remote::SIGNED_OUT) => {}
            // A new sign-in would not help.
            Err(e) => return Err(e),
        }
    }
    let new = login.is_none();
    let mut login = match login {
        Some(l) => l,
        None if url.starts_with("ws") => {
            let l = RemoteLogin { url: url.clone(), cookie: None, credential: secret("Paste the token from `stewpot token issue --preset interactive`")?, folder: None, ca };
            test(&name, &l).await?;
            l
        }
        None => {
            let text = match pasted {
                Some(t) => t,
                None => secret("Paste the link from `stewpot web login`, or its code")?,
            };
            remote::sign_in(&url, ca, link(&text).1, &this_computer()).await?
        }
    };
    login.folder = a.folder.or_else(|| old.as_ref().and_then(|r| r.folder.clone()));
    let folder = login.folder.clone();
    if let Err(e) = stewpot_auth::set_remote(&data, &name, Some(login.clone())) {
        // Not left signed in where nobody can use or see it.
        remote::sign_out(&login).await;
        return Err(e.into());
    }
    if new {
        // The sign-in this one replaces.
        if let Some(r) = old {
            remote::sign_out(&r).await;
        }
        test(&name, &login).await?;
    }
    println!("Connected to {name} ({url}).");
    let flag = if known.keys().all(|k| *k == name) { "--remote".to_string() } else { format!("--remote={name}") };
    match folder {
        Some(f) => println!("Start a session there in {}: stewpot {flag}", clean(&f)),
        None => println!("Start a session there: stewpot {flag} run -C <folder there>"),
    }
    Ok(())
}

async fn test(name: &str, l: &RemoteLogin) -> Result<()> {
    Remote::open(name, l.clone(), None, None, mpsc::unbounded_channel().0).await.map(drop)
}

pub async fn disconnect(common: &Common, name: &str) -> Result<()> {
    let data = setup::engine_config(common)?.data_dir;
    let Some(l) = stewpot_auth::remotes(&data)?.remove(name) else { bail!("this computer is not signed in to {name:?}") };
    let confirmed = remote::sign_out(&l).await;
    stewpot_auth::set_remote(&data, name, None)?;
    if confirmed {
        println!("Signed out of {name}.");
    } else if l.cookie.is_some() {
        println!("Forgot {name}, but it did not confirm the sign-out. Sign this computer out there: stewpot web devices, then stewpot web revoke <ID>");
    } else {
        println!("Forgot {name}. The token still works until it expires: revoke it there with stewpot token list, then stewpot token revoke <ID>");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_addresses() {
        assert_eq!(link("https://pot.example.com/#code=abc&now=1"), (Some("https://pot.example.com/"), "abc"));
        assert_eq!(link("abc"), (None, "abc"));
        assert_eq!(normal("wss://Pot.example.com:443/").unwrap(), "wss://pot.example.com");
        assert_eq!(normal("http://127.0.0.1:7343").unwrap(), "http://127.0.0.1:7343");
        assert!(normal("pot.example.com").is_err() && normal("https://a/b").is_err());
    }
}

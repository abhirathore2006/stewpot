//! Install plugins from folders, repositories and catalogues, look for updates, and sign one (PLG-19). Each is
//! shown first, and what is installed is exactly what was shown.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, ensure, Result};
use clap::{Args, Subcommand};
use stewpot_core::plugin_sources::{new_publisher_key, CatalogueToml, PluginFrom, WantedToml};
use stewpot_core::plugins::{Accepted, PluginComparison, PluginError};
use stewpot_core::Engine;
use stewpot_protocol::PluginInfo;

use crate::{one_line, print_list, print_needed, show_plugin, tui};

#[derive(Args)]
pub struct InstallArgs {
    /// A folder, the address of a git repository, or NAME@CATALOGUE.
    #[arg(required_unless_present = "wanted")]
    what: Option<String>,
    /// The tag, branch or commit of the repository.
    #[arg(long)]
    at: Option<String>,
    /// The folder of the plugin in the repository.
    #[arg(long)]
    folder: Option<String>,
    /// Go through the plugins that the project in this folder wants.
    #[arg(long, conflicts_with_all = ["what", "at", "folder"])]
    wanted: bool,
    /// Take it also when it is not signed by who signed the installed one.
    #[arg(long)]
    new_publisher: bool,
    /// Take it also when it is signed and older than the installed one, or may be.
    #[arg(long)]
    older: bool,
    /// Do not ask.
    #[arg(long, short)]
    yes: bool,
}

#[derive(Args)]
pub struct UpdateArgs {
    /// Only this plugin.
    name: Option<String>,
    /// Take it also when it is not signed by who signed the installed one.
    #[arg(long, requires = "name")]
    new_publisher: bool,
    /// Take it also when it is signed and older than the installed one, or may be.
    #[arg(long, requires = "name")]
    older: bool,
    /// Do not ask.
    #[arg(long, short)]
    yes: bool,
}

#[derive(Args)]
pub struct SignArgs {
    /// The folder of the plugin.
    folder: PathBuf,
    /// The file with your key.
    #[arg(long)]
    key: PathBuf,
    /// Make that file with a new key first.
    #[arg(long)]
    new_key: bool,
}

#[derive(Subcommand)]
pub enum CatalogueCmd {
    /// Add a catalogue: a git repository with a marketplace.json.
    Add {
        /// What you call it.
        name: String,
        /// The address of its repository.
        address: String,
        /// The tag, branch or commit of the repository.
        #[arg(long)]
        at: Option<String>,
    },
    /// List your catalogues.
    List,
    /// List the plugins of a catalogue.
    Show {
        /// Its name.
        name: String,
    },
    /// Take a catalogue out. Its plugins stay installed.
    Remove {
        /// Its name.
        name: String,
    },
}

/// Do something that waits for servers where waiting is allowed.
async fn aside<T: Send + 'static>(engine: &Engine, f: impl FnOnce(&Engine) -> Result<T, PluginError> + Send + 'static) -> Result<T> {
    let e = engine.clone();
    tokio::task::spawn_blocking(move || f(&e)).await?.map_err(|e| anyhow!("{}", tui::text::reveal(&e.to_string())))
}

/// Where it is from, for a person who decides about it.
pub fn show_origin(p: &PluginInfo) {
    println!("\nFrom {}", one_line(&p.source));
    if let Some(o) = &p.origin {
        let made = o.committed_at.as_deref().map_or(String::new(), |t| format!(", made {}", one_line(t)));
        let at = o.at.as_deref().filter(|a| *a != o.commit).map_or(String::new(), |a| format!(" ({})", one_line(a)));
        println!("Commit {}{at}{made}", o.commit);
        println!("Got from {}", one_line(&o.repository));
        if o.stray {
            println!("Take care: no branch or tag there names this commit. It can be from somebody's copy of the repository.");
        }
        if let (Some(c), Some(r)) = (&o.catalogue, &o.catalogue_repository) {
            println!("Listed by the catalogue {}, {}", one_line(c), one_line(r));
            if o.catalogue_stray {
                println!("Take care: no branch or tag there names the commit of the catalogue. It can be from somebody's copy of it.");
            }
        }
    }
    match &p.publisher {
        Some(k) => println!("Signed with the key {k}"),
        None if p.origin.is_some() => println!("It is not signed."),
        None => {}
    }
}

/// Show a plugin against the one it would replace.
fn show(seen: &PluginComparison) {
    let p = &seen.plugin;
    show_plugin(p);
    show_origin(p);
    if let Some(had) = &seen.replaces {
        let was = format!("It replaces version {}", one_line(&had.version));
        match () {
            _ if had.hash == p.hash => println!("\nIt is the one that is installed, with the same files."),
            // What the old one could do is not known when its files are not the approved ones.
            _ if had.problem.is_some() => println!("\n{was}, which does not load: {}", one_line(had.problem.as_deref().unwrap_or_default())),
            _ if seen.new.is_empty() => println!("\n{was}, and can do nothing more than that. Its files are others."),
            _ => print_list(&format!("{was}. New:"), &seen.new),
        }
    }
    for why in seen.other_publisher.iter().chain(&seen.older) {
        println!("\nTake care: {}", one_line(why));
    }
    println!("\nOnly install what you trust.");
}

/// Ask for a yes. Without a terminal nobody can give one.
pub fn agreed(question: &str, yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    ensure!(std::io::stdin().is_terminal(), "not installed: nobody to ask; add --yes to install it");
    print!("\n{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// Install what was shown, after a yes. Gives back whether it is installed now.
async fn take(engine: &Engine, from: PluginFrom, seen: PluginComparison, accepted: Accepted, yes: bool) -> Result<bool> {
    show(&seen);
    if let Some(why) = seen.other_publisher.as_ref().filter(|_| !accepted.new_publisher) {
        bail!("not installed: {}. If the publisher told you so, add --new-publisher", one_line(why));
    }
    if let Some(why) = seen.older.as_ref().filter(|_| !accepted.older) {
        bail!("not installed: {}. If you want that one, add --older", one_line(why));
    }
    if !agreed("Install it?", yes)? {
        println!("not installed");
        return Ok(false);
    }
    let shown = seen.shown;
    let r = aside(engine, move |e| e.plugin_install_from(None, &from, &shown, accepted)).await?;
    println!("\ninstalled {} ({})", r.name, &r.hash[..12.min(r.hash.len())]);
    println!("{}", if r.enabled { "It loads in new sessions that use user config.".into() } else { format!("It is off, as it was. Turn it on with: stewpot plugin enable {}", r.name) });
    if let Some(p) = engine.plugin_infos().unwrap_or_default().iter().find(|p| p.name == r.name) {
        print_needed(p);
    }
    Ok(true)
}

async fn look(engine: &Engine, from: &PluginFrom) -> Result<PluginComparison> {
    let from = from.clone();
    aside(engine, move |e| e.plugin_compare_from(&from)).await
}

/// Gives back whether all that was asked for is installed.
pub async fn install(engine: &Engine, a: InstallArgs) -> Result<bool> {
    let Some(what) = &a.what else { return wanted(engine, Accepted { new_publisher: a.new_publisher, older: a.older }, a.yes).await };
    let from = match PluginFrom::parse(what, a.at.as_deref(), a.folder.as_deref()).map_err(|e| anyhow!("{e}"))? {
        PluginFrom::Folder(p) => PluginFrom::Folder(std::path::absolute(p)?),
        other => other,
    };
    let seen = look(engine, &from).await?;
    take(engine, from, seen, Accepted { new_publisher: a.new_publisher, older: a.older }, a.yes).await
}

/// Say why something did not work, where others are still to come.
fn told(e: anyhow::Error) -> bool {
    println!("\n{e}");
    false
}

async fn one_wanted(engine: &Engine, w: &WantedToml, accepted: Accepted, yes: bool) -> Result<bool> {
    let from = w.from();
    let seen = look(engine, &from).await?;
    ensure!(seen.plugin.name == w.name, "the project calls this plugin {}, and it calls itself {}", one_line(&w.name), one_line(&seen.plugin.name));
    ensure!(w.hash.as_ref().is_none_or(|h| *h == seen.plugin.hash), "the files of {} are not those that the project names", one_line(&w.name));
    take(engine, from, seen, accepted, yes).await
}

async fn wanted(engine: &Engine, accepted: Accepted, yes: bool) -> Result<bool> {
    let all = engine.plugins_wanted(&std::env::current_dir()?);
    if all.is_empty() {
        println!("The project in this folder wants no plugin that you lack, or you do not trust it yet.");
        return Ok(true);
    }
    let mut every = true;
    for w in all {
        println!("\nThis project wants the plugin {}.\n", one_line(&w.name));
        // One that cannot be had does not keep the others away.
        every &= one_wanted(engine, &w, accepted, yes).await.unwrap_or_else(told);
    }
    Ok(every)
}

/// Gives back whether every plugin could be looked for.
pub async fn update(engine: &Engine, a: UpdateArgs) -> Result<bool> {
    let name = a.name.clone();
    let all = aside(engine, move |e| e.plugin_updates(name.as_deref())).await?;
    if all.is_empty() {
        println!("{}", if a.name.is_some() { "It came from a folder. Install it again from there." } else { "No installed plugin came from a repository." });
    }
    let mut fine = true;
    for u in all {
        if let Some(why) = &u.problem {
            println!("{}: not known: {}", u.name, one_line(why));
            fine = false;
            continue;
        }
        let Some(new) = u.newer else {
            println!("{}: nothing new", u.name);
            continue;
        };
        println!("{}: there is another version\n", u.name);
        // What is there may change until it is installed, but then its hash is another, and it is refused.
        let Some(from) = PluginFrom::again(&u.name, new.plugin.origin.as_ref()) else { continue };
        if !a.yes && !std::io::stdin().is_terminal() {
            show(&new);
            println!("\nInstall it with: stewpot plugin update {}", u.name);
            continue;
        }
        if new.other_publisher.is_some() && !a.new_publisher {
            show(&new);
            println!("\nNot installed. If the publisher told you so: stewpot plugin update {} --new-publisher", u.name);
            fine = false;
            continue;
        }
        if new.older.is_some() && !a.older {
            show(&new);
            println!("\nNot installed. If you want that one: stewpot plugin update {} --older", u.name);
            fine = false;
            continue;
        }
        fine &= take(engine, from, new, Accepted { new_publisher: a.new_publisher, older: a.older }, a.yes).await.map_or_else(told, |is| is || !a.yes);
    }
    Ok(fine)
}

pub async fn catalogue(engine: &Engine, cmd: CatalogueCmd) -> Result<()> {
    match cmd {
        CatalogueCmd::Add { name, address, at } => {
            let (n, to) = (name.clone(), CatalogueToml { repository: address, at });
            let all = aside(engine, move |e| e.plugin_catalogue_change(&n, Some(&to))).await?;
            println!("added {name}, with {}. See them with: stewpot plugin catalogue show {name}", if all == 1 { "one plugin".into() } else { format!("{all} plugins") });
        }
        CatalogueCmd::List => {
            let all = engine.plugin_catalogues().map_err(|e| anyhow!("{e}"))?;
            if all.is_empty() {
                println!("no catalogues; add one with: stewpot plugin catalogue add NAME ADDRESS");
            }
            for c in all {
                let at = c.at.map_or(String::new(), |a| format!(" at {}", one_line(&a)));
                println!("{:<20} {}{at}{}", one_line(&c.name), one_line(&c.repository), if c.administrator { ", from the administrator" } else { "" });
            }
        }
        CatalogueCmd::Show { name } => {
            let n = name.clone();
            for p in aside(engine, move |e| e.plugin_catalogue(&n)).await? {
                println!("{:<24} {:<10} {}", one_line(&p.name), one_line(&p.version), one_line(&p.description));
                if let Some(why) = p.problem {
                    println!("    cannot be installed: {}", one_line(&why));
                }
            }
            println!("\nInstall one with: stewpot plugin install NAME@{name}");
        }
        CatalogueCmd::Remove { name } => {
            engine.plugin_catalogue_change(&name, None).map_err(|e| anyhow!("{e}"))?;
            println!("removed {name}. What you installed from it stays.");
        }
    }
    Ok(())
}

/// Write a key where only its owner can read it, and never over another file.
fn write_key(at: &Path, secret: &str) -> Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(at).map_err(|e| anyhow!("{}: {e}", at.display()))?;
    writeln!(f, "{secret}")?;
    Ok(())
}

pub async fn sign(engine: &Engine, a: &SignArgs) -> Result<()> {
    let folder = std::path::absolute(&a.folder)?;
    let key = std::path::absolute(&a.key)?;
    // In the plugin it would be given to everybody.
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.into());
    ensure!(!real(key.parent().unwrap_or(&key)).starts_with(real(&folder)), "keep the key out of the plugin, as everybody who gets the plugin would get it");
    let dir = folder.clone();
    let must = "Whoever gets the plugin must get all the files that are here now, and no others.";
    match aside(engine, move |e| e.plugin_unlike_git(&dir)).await {
        Err(why) => println!("It is not known which files Git has: {why}. {must}"),
        Ok(Some(more)) if !more.is_empty() => {
            let some = more.iter().take(8).map(|(f, why)| format!("{} ({why})", one_line(f))).collect::<Vec<_>>().join(", ");
            bail!("not signed: {} of the files here are not the same in Git, so the signature would fit for nobody who gets the plugin from there: {some}. Use git add, or remove them", more.len());
        }
        Ok(Some(_)) => {}
        Ok(None) => println!("This is no Git folder. {must}"),
    }
    if a.new_key {
        let (secret, _) = new_publisher_key().map_err(|e| anyhow!("{e}"))?;
        write_key(&key, &secret)?;
        println!("Your new key is in {}. Keep it safe: with it anybody can sign as you, and without it nobody can update what you signed.", key.display());
    }
    let secret = std::fs::read_to_string(&key).map_err(|e| anyhow!("{}: {e}", key.display()))?;
    let shown = aside(engine, move |e| e.plugin_sign(&folder, &secret)).await?;
    println!("signed with {shown}\nSign it again after each change, with a higher version. With the same one, updates ask whether it may be older.");
    Ok(())
}

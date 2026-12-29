//! `stewpot artifacts`: see, copy, publish and delete what the agents made.

use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use clap::Subcommand;
use serde_json::{json, Value};
use stewpot_protocol::ArtifactInfo;

use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum ArtifactCmd {
    /// Show artifacts, newest first.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Copy an artifact to a file.
    Get {
        /// Artifact ID.
        id: String,
        /// File to write (default: its own name, in the current directory).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Version (default: the latest).
        #[arg(long = "at", value_name = "VERSION")]
        at: Option<u32>,
        /// Replace the file if it exists.
        #[arg(long)]
        force: bool,
    },
    /// Let anyone with the link see one version. Later versions stay private until you publish them.
    Publish {
        /// Artifact ID.
        id: String,
        /// Version (default: the latest).
        #[arg(long = "at", value_name = "VERSION")]
        at: Option<u32>,
        /// Also list it on the front page of the artifact address.
        #[arg(long)]
        public: bool,
    },
    /// Take an artifact offline. Its link never works again.
    Unpublish {
        /// Artifact ID.
        id: String,
        /// Do not ask.
        #[arg(long, short)]
        yes: bool,
    },
    /// Delete an artifact with all its versions.
    Delete {
        /// Artifact ID.
        id: String,
        /// Do not ask.
        #[arg(long, short)]
        yes: bool,
    },
}

pub async fn main(common: &Common, cmd: ArtifactCmd) -> Result<()> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let call = |method: &'static str, params: Value| {
        let backend = &backend;
        async move { backend.call(method, params).await.map_err(|e| anyhow!(e.message)) }
    };
    match cmd {
        ArtifactCmd::List { json } => {
            let r = call("artifact/list", json!({})).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r["artifacts"])?);
                return Ok(());
            }
            let all: Vec<ArtifactInfo> = serde_json::from_value(r["artifacts"].clone())?;
            if all.is_empty() {
                println!("no artifacts");
            }
            for a in all {
                println!("{}  {}", a.id, clean(&a.title).replace('\n', " "));
                println!("    {}, version {}, {}", clean(&a.name), a.versions.last().map_or(0, |v| v.version), a.updated_at.get(..10).unwrap_or_default());
                if let Some(p) = a.published {
                    println!("    version {} {}: {}", p.version, if p.public { "is public" } else { "is open to anyone with the link" }, p.url.unwrap_or(p.path));
                }
            }
        }
        ArtifactCmd::Get { id, out, at, force } => {
            let r = call("artifact/read", json!({"id": id, "version": at})).await?;
            let bytes = base64::engine::general_purpose::STANDARD.decode(r["content"].as_str().unwrap_or_default())?;
            // The name came from an agent: only its last part, and never a hidden file.
            let name = r["info"]["name"].as_str().unwrap_or_default().rsplit(['/', '\\']).next().unwrap_or_default().trim_start_matches('.').to_string();
            let out = out.unwrap_or_else(|| PathBuf::from(if name.is_empty() { id.clone() } else { name }));
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create(true).truncate(true).create_new(!force);
            let mut f = o.open(&out).with_context(|| format!("{}: use --force to replace it, or --out for another name", out.display()))?;
            std::io::Write::write_all(&mut f, &bytes)?;
            println!("wrote {}", out.display());
        }
        ArtifactCmd::Publish { id, at, public } => {
            let a: ArtifactInfo = serde_json::from_value(call("artifact/publish", json!({"id": id, "version": at, "public": public})).await?)?;
            let p = a.published.context("not published")?;
            println!("version {} is published: {}", p.version, p.url.as_deref().unwrap_or(&p.path));
            if p.url.is_none() {
                println!("Start `stewpot service --artifacts <ADDRESS>` to make it reachable.");
            }
        }
        ArtifactCmd::Unpublish { id, yes } => {
            println!("This takes the artifact offline. Its link never works again, also for those who have it.");
            if !crate::copies::go_ahead(yes)? {
                return Ok(());
            }
            call("artifact/unpublish", json!({"id": id})).await?;
            println!("offline");
        }
        ArtifactCmd::Delete { id, yes } => {
            println!("This deletes the artifact and all its versions for good.");
            if !crate::copies::go_ahead(yes)? {
                return Ok(());
            }
            call("artifact/delete", json!({"id": id})).await?;
            println!("deleted");
        }
    }
    Ok(())
}

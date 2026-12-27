//! `stewpot untrusted`: files that hold untrusted content (SEC-5).

use anyhow::{anyhow, bail, Result};
use clap::Subcommand;
use serde_json::json;
use stewpot_protocol::UntrustedListResult;

use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum UntrustedCmd {
    /// Files changed by sessions that had read untrusted content.
    List {
        /// Those of every folder, not only of this one.
        #[arg(long)]
        all: bool,
    },
    /// You looked at these files: sessions that read them are not checked more strictly for it.
    Forget {
        /// Files or folders in this folder.
        files: Vec<String>,
        /// Every file in this folder.
        #[arg(long, conflicts_with = "files")]
        all: bool,
    },
}

pub async fn main(common: &Common, cmd: UntrustedCmd) -> Result<()> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let (method, params, none) = match cmd {
        UntrustedCmd::List { all: true } => ("untrusted/list", json!({}), "no files"),
        UntrustedCmd::List { .. } => ("untrusted/list", json!({"workspace": backend.folder(None)?}), "no files in this folder"),
        UntrustedCmd::Forget { files, all } if files.is_empty() && !all => bail!("name the files you looked at, or pass --all"),
        UntrustedCmd::Forget { files, .. } => ("untrusted/forget", json!({"workspace": backend.folder(None)?, "files": files}), "none of these are on the list"),
    };
    let r = backend.call(method, params).await.map_err(|e| anyhow!(e.message))?;
    let files = serde_json::from_value::<UntrustedListResult>(r)?.files;
    if files.is_empty() {
        println!("{none}");
    }
    for f in files {
        println!("{}{}", if method == "untrusted/forget" { "forgot " } else { "" }, clean(&f));
    }
    Ok(())
}

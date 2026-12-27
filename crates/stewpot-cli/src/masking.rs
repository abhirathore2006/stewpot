//! `stewpot masking`: what is hidden of sensitive information (MSK-3, MSK-6).

use std::io::Read;
use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};
use clap::Subcommand;
use serde_json::{json, Value};
use stewpot_protocol::{MaskAction, MaskCount, MaskEffective, MaskingTryResult};

use crate::tui::clean;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum MaskingCmd {
    /// Show what is looked for and what happens to it. This is also what `stewpot masking` does.
    Show {
        /// Also what is not looked for.
        #[arg(long)]
        all: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Try the rules on a text or on a past session. Nothing is stored or sent to a model.
    Try {
        /// The text; `-` reads it from standard input.
        #[arg(required_unless_present_any = ["file", "session"])]
        text: Option<String>,
        /// Read the text from this file.
        #[arg(long, conflicts_with = "text")]
        file: Option<PathBuf>,
        /// Look through a past session, given by its ID.
        #[arg(long, conflicts_with_all = ["text", "file"])]
        session: Option<String>,
        /// Try another rule, such as `email=hide`. May be repeated.
        #[arg(long = "mask", value_name = "KIND=ACTION")]
        mask: Vec<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Write a rule into your config.toml. It counts for sessions that start from now on.
    Set {
        /// What: credentials, email, phone, card, bank_account, national_id, or one form such as jwt.
        kind: String,
        /// off, report, stand_in, hide or refuse; `default` takes your rule out.
        action: String,
    },
}

/// `KIND=ACTION` options as rules for a session.
pub fn rules(options: &[String]) -> Result<Option<Value>> {
    let mut kinds = serde_json::Map::new();
    for o in options {
        let (kind, action) = o.split_once('=').with_context(|| format!("--mask {o}: write KIND=ACTION, such as email=hide"))?;
        kinds.insert(kind.into(), json!(parse(action)?));
    }
    Ok((!kinds.is_empty()).then(|| json!({ "kinds": kinds })))
}

fn parse(action: &str) -> Result<MaskAction> {
    serde_json::from_value(json!(action.replace('-', "_"))).map_err(|_| anyhow!("{action} is no action; there are off, report, stand_in, hide and refuse"))
}

/// What was found, in plain words.
pub fn told(found: &[MaskCount]) -> String {
    let one = |c: &MaskCount| {
        let did = match c.action {
            MaskAction::Off | MaskAction::Report => "left in",
            MaskAction::StandIn => "replaced by a stand-in",
            MaskAction::Hide => "hidden",
            MaskAction::Refuse => "withheld",
        };
        let times = if c.count == 1 { String::new() } else { format!(" {} times", c.count) };
        format!("{}{times}, {did}", clean(stewpot_core::masking::says(&c.form)))
    };
    found.iter().map(one).collect::<Vec<_>>().join("; ")
}

/// The text a command is to look at.
pub fn text_of(text: Option<String>, file: Option<PathBuf>) -> Result<Option<String>> {
    Ok(match (text, file) {
        (_, Some(f)) => Some(String::from_utf8_lossy(&std::fs::read(&f).with_context(|| f.display().to_string())?).into_owned()),
        (Some(t), _) if t == "-" => {
            let mut all = vec![];
            std::io::stdin().read_to_end(&mut all)?;
            Some(String::from_utf8_lossy(&all).into_owned())
        }
        (t, _) => t,
    })
}

fn say(a: MaskAction) -> &'static str {
    match a {
        MaskAction::Off => "off",
        MaskAction::Report => "report",
        MaskAction::StandIn => "stand_in",
        MaskAction::Hide => "hide",
        MaskAction::Refuse => "refuse",
    }
}

fn table(rules: &[MaskEffective], all: bool) {
    println!("{:<16} {:<13} {:<9} {:<9} {:<10} outside", "form", "kind", "model", "stored", "telemetry");
    let mut left = std::collections::BTreeSet::new();
    for r in rules {
        let at = [r.model, r.stored, r.telemetry, r.outside];
        if !all && at.iter().all(|a| *a == MaskAction::Off) {
            left.insert(r.kind.as_str());
            continue;
        }
        let [m, s, t, o] = at.map(say);
        println!("{:<16} {:<13} {m:<9} {s:<9} {t:<10} {o}", clean(&r.form), r.kind);
    }
    if !left.is_empty() {
        println!("not looked for: {}", left.into_iter().collect::<Vec<_>>().join(", "));
    }
}

pub async fn main(common: &Common, cmd: MaskingCmd) -> Result<()> {
    if let MaskingCmd::Set { .. } = cmd {
        if let Some(r) = common.remote() {
            bail!("this writes the config.toml of the computer it runs on, so run it there and not with --remote ({r})");
        }
    }
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let workspace = backend.folder(None)?;
    let ask = |mut p: Value| {
        p["workspace"] = json!(workspace);
        let backend = &backend;
        async move {
            let r = backend.call("masking/try", p).await.map_err(|e| anyhow!(e.message))?;
            anyhow::Ok(serde_json::from_value::<MaskingTryResult>(r)?)
        }
    };
    match cmd {
        MaskingCmd::Show { all, json } => {
            let r = ask(json!({})).await?;
            match json {
                true => println!("{}", serde_json::to_string_pretty(&r.rules)?),
                false => table(&r.rules, all),
            }
        }
        MaskingCmd::Try { text, file, session, mask, json } => {
            let mut p = json!({"text": text_of(text, file)?});
            if let Some(s) = session {
                // The rules are those of the session's own folder.
                p = json!({"session_id": s});
            }
            if let Some(m) = rules(&mask)? {
                p["masking"] = m;
            }
            let of_session = p.get("session_id").is_some();
            let r = match of_session {
                true => serde_json::from_value(backend.call("masking/try", p).await.map_err(|e| anyhow!(e.message))?)?,
                false => ask(p).await?,
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
                return Ok(());
            }
            if let Some(t) = &r.text {
                println!("{}", clean(t));
            }
            for p in &r.places {
                println!("event {} ({}): {}", p.seq, p.event, told(&p.found));
            }
            eprintln!("{}", if r.found.is_empty() { "nothing was found".to_string() } else { format!("found: {}", told(&r.found)) });
        }
        MaskingCmd::Set { kind, action } => {
            let action = (action != "default").then(|| parse(&action)).transpose()?;
            let dir = setup::engine_config(common)?.data_dir;
            let path = stewpot_core::config::set_masking(&dir, &kind, action).with_context(|| "nothing was changed")?;
            println!("wrote {}", path.display());
            let r = ask(json!({})).await?;
            let of: Vec<_> = r.rules.into_iter().filter(|r| r.kind == kind || r.form == kind).collect();
            table(&of, true);
            if action.is_some_and(|a| of.iter().any(|r| r.stored > a)) {
                println!("The administrator or the project in this folder asks for more, and that counts.");
            }
        }
    }
    Ok(())
}

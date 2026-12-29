//! Panels of plugins in text: `/panel` in the terminal interface and `stewpot plugin panel`. What can be pressed has the
//! name that the plugin gave it, and not a number: a number could mean something else by the time it is typed.

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use stewpot_protocol::{PanelBlock, PanelField, PanelFieldKind, PanelInfo, PanelItem, PanelPlace, PanelText, PanelTone, PanelView};

use crate::tui::clean;
use crate::{setup, Common};

fn toned(text: &str, tone: PanelTone) -> String {
    let before = match tone {
        PanelTone::Good => "ok: ",
        PanelTone::Warning => "warning: ",
        PanelTone::Bad => "problem: ",
        PanelTone::Plain | PanelTone::Quiet => "",
    };
    format!("{before}{}", clean(text))
}

fn table(columns: &[String], rows: &[Vec<PanelText>]) -> Vec<String> {
    let all: Vec<Vec<String>> = std::iter::once(columns.iter().map(|c| clean(c)).collect()).chain(rows.iter().map(|r| r.iter().map(|c| toned(&c.text, c.tone)).collect())).collect();
    let wide: Vec<usize> = (0..columns.len()).map(|i| all.iter().map(|r: &Vec<String>| r.get(i).map_or(0, |c| c.chars().count())).max().unwrap_or(0).min(40)).collect();
    all.iter().map(|r| r.iter().zip(&wide).map(|(c, w)| format!("{c:w$}")).collect::<Vec<_>>().join("  ").trim_end().to_string()).collect()
}

fn field(f: &PanelField) -> String {
    let may = match f.kind {
        PanelFieldKind::Switch => ", yes or no".into(),
        PanelFieldKind::Choice => format!(", one of: {}", f.options.iter().map(|o| clean(o)).collect::<Vec<_>>().join(", ")),
        PanelFieldKind::Text | PanelFieldKind::Lines => String::new(),
    };
    let now = match (f.kind, f.value.as_str()) {
        (PanelFieldKind::Switch, v) => if v == "true" { " (yes)".into() } else { " (no)".into() },
        (_, "") => String::new(),
        (_, v) => format!(" ({})", clean(v).replace('\n', " ")),
    };
    format!("    {}=  {}{may}{now}", clean(&f.name), clean(&f.label))
}

/// A panel as lines. `press` is what is typed before the name of a button.
pub fn lines(i: &PanelInfo, v: &PanelView, press: &str) -> Vec<String> {
    let mut out = vec![format!("{}, from the plugin {}", clean(&i.title), clean(&i.plugin))];
    for b in &v.blocks {
        out.push(String::new());
        match b {
            PanelBlock::Heading { text } => out.push(format!("# {}", clean(text))),
            PanelBlock::Text { text, tone } => out.extend(toned(text, *tone).lines().map(String::from)),
            PanelBlock::List { items } => items.iter().for_each(|PanelItem { text, note, tone }| {
                out.push(format!("- {}", toned(text, *tone)));
                out.extend(note.iter().map(|n| format!("  {}", clean(n))));
            }),
            PanelBlock::Table { columns, rows } => out.extend(table(columns, rows)),
            PanelBlock::Progress { label, value } => out.push(format!("{}: {:.0} %", clean(label), value * 100.0)),
            PanelBlock::Buttons { buttons } => out.extend(buttons.iter().map(|b| match (&b.act, &b.command) {
                (Some(a), _) => format!("{}: {press} {a}", clean(&b.label)),
                (_, c) => format!("{}: {}", clean(&b.label), clean(c.as_deref().unwrap_or_default())),
            })),
            PanelBlock::Form { act, label, fields } => {
                out.push(format!("{}: {press} {act}{}", clean(label), if fields.is_empty() { "" } else { " with" }));
                out.extend(fields.iter().map(field));
            }
        }
    }
    if v.blocks.is_empty() {
        out.push("It shows nothing now.".into());
    }
    out
}

/// What a person wants to do in a panel.
#[derive(Debug, PartialEq)]
pub enum Press {
    /// Do it, with these values.
    Do(BTreeMap<String, String>),
    /// Ask this first.
    Ask(String),
}

/// The button or form with the name `act`, and what was typed after it, such as `version=1.4 notes=two words`.
pub fn press(v: &PanelView, act: &str, typed: Typed, sure: bool) -> Result<Press, String> {
    for b in &v.blocks {
        match b {
            PanelBlock::Buttons { buttons } => {
                if let Some(b) = buttons.iter().find(|b| b.act.as_deref() == Some(act)) {
                    if !typed.is_empty() {
                        return Err(format!("{act} takes nothing more"));
                    }
                    return Ok(match &b.confirm {
                        Some(c) if !sure => Press::Ask(clean(c)),
                        _ => Press::Do(BTreeMap::new()),
                    });
                }
            }
            PanelBlock::Form { act: a, fields, .. } if a == act => return filled(fields, typed).map(Press::Do),
            _ => {}
        }
    }
    Err(format!("there is no {} in this panel", clean(act)))
}

/// What fills in a form: one line, or an argument for each field.
#[derive(Clone, Copy)]
pub enum Typed<'a> {
    Line(&'a str),
    Each(&'a [String]),
}

impl<'a> Typed<'a> {
    fn is_empty(self) -> bool {
        match self {
            Typed::Line(l) => l.trim().is_empty(),
            Typed::Each(all) => all.is_empty(),
        }
    }

    /// Which field gets which value.
    fn split<'f>(self, fields: &'f [PanelField]) -> Result<Vec<(&'f PanelField, &'a str)>, String> {
        let unknown = |what: &str| format!("write what to fill in as NAME=VALUE; {} is none of its fields", clean(what));
        let twice = |f: &PanelField| format!("{}= is there more than once", f.name);
        let typed = match self {
            Typed::Line(l) => l,
            Typed::Each(all) => {
                let mut out: Vec<(&PanelField, &str)> = vec![];
                for a in all {
                    let (name, v) = a.split_once('=').ok_or_else(|| unknown(a))?;
                    let f = fields.iter().find(|f| f.name == name).ok_or_else(|| unknown(a))?;
                    if out.iter().any(|(o, _)| o.name == f.name) {
                        return Err(twice(f));
                    }
                    out.push((f, v));
                }
                return Ok(out);
            }
        };
        // A value goes on until the next name of a field, so it can have spaces.
        let mut at: Vec<(usize, &PanelField)> = vec![];
        for f in fields {
            let key = format!("{}=", f.name);
            let starts: Vec<usize> = typed.match_indices(&key).map(|(i, _)| i).filter(|i| typed[..*i].chars().next_back().is_none_or(char::is_whitespace)).collect();
            match starts[..] {
                [] => {}
                [one] => at.push((one, f)),
                _ => return Err(twice(f)),
            }
        }
        at.sort_by_key(|(i, _)| *i);
        let before = typed[..at.first().map_or(typed.len(), |(i, _)| *i)].trim();
        if !before.is_empty() {
            return Err(unknown(before));
        }
        Ok(at.iter().enumerate().map(|(n, (i, f))| (*f, typed[i + f.name.len() + 1..at.get(n + 1).map_or(typed.len(), |(j, _)| *j)].trim())).collect())
    }
}

fn filled(fields: &[PanelField], typed: Typed) -> Result<BTreeMap<String, String>, String> {
    let mut out: BTreeMap<String, String> = fields.iter().map(|f| (f.name.clone(), f.value.clone())).collect();
    for (f, v) in typed.split(fields)? {
        let v = match f.kind {
            PanelFieldKind::Switch => match v {
                "yes" | "true" | "on" => "true",
                "no" | "false" | "off" => "false",
                _ => return Err(format!("{} is yes or no", f.name)),
            },
            PanelFieldKind::Choice if !f.options.iter().any(|o| o == v) => return Err(format!("{} is one of: {}", f.name, f.options.iter().map(|o| clean(o)).collect::<Vec<_>>().join(", "))),
            _ => v,
        };
        out.insert(f.name.clone(), v.into());
    }
    // One that starts as nothing shows as no, or as the first one, everywhere.
    for f in fields {
        let v = out.entry(f.name.clone()).or_default();
        match f.kind {
            PanelFieldKind::Switch if v != "true" => *v = "false".into(),
            PanelFieldKind::Choice if !f.options.contains(v) => *v = f.options.first().cloned().unwrap_or_default(),
            _ => {}
        }
    }
    Ok(out)
}

/// The panel that was named, as PLUGIN.NAME.
pub fn named<'a>(all: &'a [PanelInfo], name: &str) -> Result<&'a PanelInfo, String> {
    all.iter().find(|i| format!("{}.{}", i.plugin, i.name) == name).ok_or_else(|| format!("there is no panel {}", clean(name)))
}

#[derive(clap::Args)]
pub struct PanelArgs {
    /// The panel, as PLUGIN.NAME. Without it, the panels are listed.
    name: Option<String>,
    /// The button or form to use, by the name that the panel shows.
    act: Option<String>,
    /// What to fill in, each as NAME=VALUE.
    values: Vec<String>,
    /// Those beside this session. Without it, those that are by themselves.
    #[arg(long)]
    session: Option<String>,
    /// Do not ask when a button wants to be sure.
    #[arg(long, short)]
    yes: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

pub async fn main(common: &Common, a: PanelArgs) -> Result<()> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let call = |method: &'static str, params: Value| async { backend.call(method, params).await.map_err(|e| anyhow::anyhow!(clean(&e.message))) };
    let listed: Value = call("panel/list", json!({"session_id": a.session})).await?;
    let all: Vec<PanelInfo> = serde_json::from_value(listed["panels"].clone())?;
    let Some(name) = &a.name else {
        if a.json {
            println!("{}", serde_json::to_string_pretty(&all)?);
        } else if all.is_empty() {
            println!("no panels{}", if a.session.is_some() { "" } else { " by themselves; --session shows those beside a session" });
        }
        all.iter().filter(|_| !a.json).for_each(|i| println!("{}.{}  {}", clean(&i.plugin), clean(&i.name), clean(&i.title)));
        return Ok(());
    };
    let beside = if a.session.is_some() { "" } else { " by itself. One beside a session needs --session ID" };
    let i = named(&all, name).map_err(|e| anyhow::anyhow!("{e}{beside}"))?;
    let at = json!({"plugin": i.plugin, "name": i.name, "session_id": a.session});
    let mut said: Value = call("panel/show", at.clone()).await?;
    if let Some(act) = &a.act {
        let view: PanelView = serde_json::from_value(said)?;
        let values = match press(&view, act, Typed::Each(&a.values), a.yes).map_err(anyhow::Error::msg)? {
            Press::Do(v) => v,
            Press::Ask(q) => bail!("nothing was done. The plugin {} asks: {q} Add --yes if you want it", clean(&i.plugin)),
        };
        let mut p = at;
        p.as_object_mut().context("no object")?.extend([("act".to_string(), json!(act)), ("values".into(), json!(values))]);
        said = call("panel/act", p).await?;
    }
    if a.json {
        println!("{}", serde_json::to_string_pretty(&said)?);
        return Ok(());
    }
    let of = a.session.as_ref().filter(|_| i.place == PanelPlace::Session).map(|s| format!(" --session {}", clean(s))).unwrap_or_default();
    lines(i, &serde_json::from_value(said)?, &format!("stewpot plugin panel{of} {name}")).iter().for_each(|l| println!("{l}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel() -> (PanelInfo, PanelView) {
        let i = PanelInfo { plugin: "acme".into(), name: "status".into(), title: "Releases".into(), place: PanelPlace::Session, page: false };
        let v = json!({"blocks": [
            {"type": "heading", "text": "Now"}, {"type": "text", "text": "All\u{1b}[31m well", "tone": "good"},
            {"type": "table", "columns": ["Step", "State"], "rows": [[{"text": "build"}, {"text": "late", "tone": "bad"}]]},
            {"type": "progress", "label": "Done", "value": 0.5},
            {"type": "buttons", "buttons": [{"label": "Stop", "act": "stop", "confirm": "Stop it?"}, {"label": "Release", "command": "/acme.release"}]},
            {"type": "form", "act": "plan", "label": "Plan", "fields": [{"name": "version", "label": "Version"}, {"name": "notes", "label": "Notes", "kind": "lines"},
                {"name": "dry", "label": "Only try", "kind": "switch"}, {"name": "to", "label": "To", "kind": "choice", "options": ["test", "live"]}]},
        ]});
        (i, serde_json::from_value(v).unwrap())
    }

    #[test]
    fn a_panel_is_readable_without_colours_or_a_mouse() {
        let (i, v) = panel();
        let t = lines(&i, &v, "/panel acme.status").join("\n");
        for want in ["Releases, from the plugin acme", "# Now", "ok: All well", "build  problem: late", "Done: 50 %", "Stop: /panel acme.status stop", "Release: /acme.release", "Plan: /panel acme.status plan with", "dry=  Only try, yes or no (no)", "to=  To, one of: test, live"] {
            assert!(t.contains(want), "{want}: {t}");
        }
        assert!(!t.contains('\u{1b}'));
    }

    #[test]
    fn what_is_typed_fills_in_a_form() {
        let (_, v) = panel();
        let Press::Do(got) = press(&v, "plan", Typed::Line("version=1.4 notes=two words, a=b dry=yes"), false).unwrap() else { panic!() };
        assert_eq!(json!(got), json!({"version": "1.4", "notes": "two words, a=b", "dry": "true", "to": "test"}));
        for (typed, why) in [("1.4", "NAME=VALUE"), ("dry=maybe", "yes or no"), ("to=moon", "one of: test, live"), ("to=test to=live", "more than once")] {
            assert!(press(&v, "plan", Typed::Line(typed), false).unwrap_err().contains(why), "{typed}");
        }
        // The shell has split them already, so a value may look like another field.
        let each = ["notes=see version=2 first".to_string(), "dry=no".into()];
        let Press::Do(got) = press(&v, "plan", Typed::Each(&each), false).unwrap() else { panic!() };
        assert_eq!(got["notes"], "see version=2 first");
        assert!(["x=1", "notes", " notes=1"].iter().all(|a| press(&v, "plan", Typed::Each(&[a.to_string()]), false).is_err()));
        assert!(press(&v, "plan", Typed::Each(&["notes=1".into(), "notes=2".into()]), false).unwrap_err().contains("more than once"));
        assert_eq!(press(&v, "stop", Typed::Line(""), false), Ok(Press::Ask("Stop it?".into())));
        assert_eq!(press(&v, "stop", Typed::Each(&[]), true), Ok(Press::Do(BTreeMap::new())));
        assert!(press(&v, "other", Typed::Line(""), true).is_err() && press(&v, "stop", Typed::Line("now"), true).is_err());
    }
}

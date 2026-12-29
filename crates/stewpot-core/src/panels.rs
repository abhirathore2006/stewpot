//! Panels of plugins (PLG-18): what the program of a plugin shows, checked before any client draws it.
//!
//! A panel is data, so that it cannot look like something of Stewpot's own: it has no colours, places or approvals.
//! What a person does there goes to the plugin and to nobody else. A button can also offer one of the plugin's own
//! commands, which the client puts into the message box, where the person sends it or not.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stewpot_protocol::{PanelActParams, PanelBlock, PanelButton, PanelFieldKind, PanelInfo, PanelListParams, PanelListResult, PanelPageResult, PanelPlace, PanelShowParams, PanelView, ProgramPart, RpcError, SessionId, UiContent};

use crate::engine::ClientCtx;
use crate::runtime::Runtime;

/// How long a person waits for one.
const WAIT: Duration = Duration::from_secs(10);
/// Most parts of one, and most cells, items and fields in it.
const MAX_BLOCKS: usize = 200;
const MAX_INSIDE: usize = 5000;
/// Longest line and longest text, in characters.
const MAX_LINE: usize = 500;
const MAX_TEXT: usize = 20_000;
/// Most that a person can send, in bytes.
const MAX_VALUES: usize = 64 << 10;
/// Shortest time after which it is asked again, in seconds.
const MIN_AGAIN: u32 = 5;
/// Largest page, in bytes.
const MAX_PAGE: u64 = 4 << 20;

/// Acts and names of fields are typed in a terminal.
const TOKEN: &str = "1 to 100 letters, digits, - and _";
use crate::credentials::is_token as token;

/// `[panels.NAME]`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PanelV2 {
    pub title: String,
    #[serde(default)]
    pub place: PanelPlace,
    /// A file with a page, for clients that can show one.
    #[serde(default)]
    pub page: Option<String>,
}

fn info(plugin: &str, name: &str, p: &PanelV2) -> PanelInfo {
    PanelInfo { plugin: plugin.into(), name: name.into(), title: p.title.clone(), place: p.place, page: p.page.is_some() }
}

/// Those that `client` can see: beside a session, or by themselves.
async fn there(rt: &Arc<Runtime>, client: &ClientCtx, session: Option<&SessionId>) -> Result<Vec<PanelInfo>, RpcError> {
    let Some(id) = session else {
        if client.sessions.is_some() {
            return Err(RpcError::forbidden("this client is limited to some sessions"));
        }
        let (rt, admin) = (rt.clone(), rt.admin().map_err(RpcError::conflict)?);
        let all = tokio::task::spawn_blocking(move || crate::plugins::offered_panels(&rt.cfg.data_dir, &admin)).await.map_err(|e| RpcError::internal(e.to_string()))?;
        return Ok(all.iter().filter(|(_, _, p)| p.place == PanelPlace::Page).map(|(plugin, name, p)| info(plugin, name, p)).collect());
    };
    crate::dispatch::check_visible(rt, client, id)?;
    let s = crate::dispatch::live_session(rt, client, id).await?;
    let of = |(plugin, p): (&String, &Arc<crate::programs::OfPlugin>)| p.panels.iter().filter(|(_, p)| p.place == PanelPlace::Session).map(|(name, p)| info(plugin, name, p)).collect::<Vec<_>>();
    Ok(s.cfg.programs.iter().flat_map(of).collect())
}

pub(crate) async fn list(rt: &Arc<Runtime>, client: &ClientCtx, p: PanelListParams) -> Result<PanelListResult, RpcError> {
    Ok(PanelListResult { panels: there(rt, client, p.session_id.as_ref()).await? })
}

/// The page of a panel, as it was when the plugin was approved.
pub(crate) async fn page(rt: &Arc<Runtime>, client: &ClientCtx, p: PanelShowParams) -> Result<PanelPageResult, RpcError> {
    if !there(rt, client, p.session_id.as_ref()).await?.iter().any(|i| i.plugin == p.plugin && i.name == p.name && i.page) {
        return Err(RpcError::not_found("no such page"));
    }
    let hash = match &p.session_id {
        Some(id) => crate::dispatch::live_session(rt, client, id).await?.cfg.programs.get(&p.plugin).map(|of| of.program.seal.hash().to_string()),
        None => None,
    };
    let (rt, admin) = (rt.clone(), rt.admin().map_err(RpcError::conflict)?);
    let read = move || crate::plugins::panel_page(&rt.cfg.data_dir, &admin, &p.plugin, &p.name, hash.as_deref());
    let html = tokio::task::spawn_blocking(read).await.map_err(|e| RpcError::internal(e.to_string()))?.map_err(RpcError::conflict)?;
    Ok(PanelPageResult { html })
}

/// The page in a file of a plugin.
pub(crate) fn read_page(file: &std::path::Path) -> Result<String, String> {
    use std::io::Read;
    let mut b = vec![];
    std::fs::File::open(file).and_then(|f| f.take(MAX_PAGE + 1).read_to_end(&mut b)).map_err(|e| format!("its page cannot be read: {e}"))?;
    match String::from_utf8(b) {
        _ if std::fs::metadata(file).is_ok_and(|m| m.len() > MAX_PAGE) => Err(format!("its page has more than {} MiB", MAX_PAGE >> 20)),
        Ok(t) if !t.trim().is_empty() => Ok(t),
        Ok(_) => Err("its page is empty".into()),
        Err(_) => Err("its page is no text in UTF-8".into()),
    }
}

/// Ask the plugin what a panel shows, and say what a person did there, if they did.
pub(crate) async fn show(rt: &Arc<Runtime>, client: &ClientCtx, p: PanelActParams) -> Result<PanelView, RpcError> {
    if !there(rt, client, p.session_id.as_ref()).await?.iter().any(|i| i.plugin == p.plugin && i.name == p.name) {
        return Err(RpcError::not_found("no such panel"));
    }
    if p.act.len() + p.values.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() > MAX_VALUES {
        return Err(RpcError::invalid_params(format!("a form can send {MAX_VALUES} bytes")));
    }
    let input = if p.act.is_empty() { json!({}) } else { json!({"act": p.act, "values": p.values}) };
    let said = match &p.session_id {
        Some(id) => {
            let s = crate::dispatch::live_session(rt, client, id).await?;
            crate::programs::ask(rt, &s, &p.plugin, ProgramPart::Panel, &p.name, input, WAIT).await
        }
        None => crate::programs::ask_for(rt, (&*client.owner, None), &p.plugin, ProgramPart::Panel, &p.name, input, WAIT).await,
    };
    view(&p.plugin, said.map_err(RpcError::conflict)?).map_err(|e| RpcError::conflict(format!("what the plugin {} gave is no panel: {e}", p.plugin)))
}

/// A text as people see it: without what hides or turns around other parts of it.
fn plain(t: &mut String, lines: bool) {
    let most = if lines { MAX_TEXT } else { MAX_LINE };
    let shown = |c: &char| (lines && *c == '\n') || !(c.is_control() || crate::questions::hidden(*c));
    *t = t.replace("\r\n", "\n").chars().map(|c| if c == '\t' || (c == '\n' && !lines) { ' ' } else { c }).filter(shown).take(most).collect();
}

fn view(plugin: &str, v: Value) -> Result<PanelView, String> {
    let mut v: PanelView = serde_json::from_value(v).map_err(|e| e.to_string())?;
    if v.blocks.len() > MAX_BLOCKS {
        return Err(format!("it has more than {MAX_BLOCKS} parts"));
    }
    v.again_secs = v.again_secs.map(|s| s.max(MIN_AGAIN));
    let inside: usize = v.blocks.iter().map(|b| match b {
        PanelBlock::List { items } => items.len(),
        PanelBlock::Table { columns, rows } => columns.len() + rows.iter().map(|r| r.len().max(1)).sum::<usize>(),
        PanelBlock::Buttons { buttons } => buttons.len(),
        PanelBlock::Form { fields, .. } => fields.iter().map(|f| 1 + f.options.len()).sum(),
        _ => 1,
    }).sum();
    if inside > MAX_INSIDE {
        return Err(format!("it has more than {MAX_INSIDE} cells, items and fields"));
    }
    for b in &mut v.blocks {
        match b {
            PanelBlock::Heading { text } => plain(text, false),
            PanelBlock::Text { text, .. } => plain(text, true),
            PanelBlock::List { items } => items.iter_mut().for_each(|i| {
                plain(&mut i.text, false);
                i.note.iter_mut().for_each(|n| plain(n, false));
            }),
            PanelBlock::Table { columns, rows } => {
                if let Some(r) = rows.iter().find(|r| r.len() != columns.len()) {
                    return Err(format!("a row has {} cells and the table {} columns", r.len(), columns.len()));
                }
                columns.iter_mut().for_each(|c| plain(c, false));
                rows.iter_mut().flatten().for_each(|c| plain(&mut c.text, false));
            }
            PanelBlock::Progress { label, value } => {
                plain(label, false);
                // JSON has no other numbers, so it is one.
                *value = value.clamp(0.0, 1.0);
            }
            PanelBlock::Buttons { buttons } => buttons.iter_mut().try_for_each(|b| button(plugin, b))?,
            PanelBlock::Form { act, label, fields } => {
                plain(label, false);
                if !token(act) || label.trim().is_empty() {
                    return Err(format!("a form needs a label, and an act of {TOKEN}"));
                }
                let mut names = std::collections::HashSet::new();
                for f in fields {
                    plain(&mut f.label, false);
                    plain(&mut f.value, f.kind == PanelFieldKind::Lines);
                    f.options.iter_mut().for_each(|o| plain(o, false));
                    if !token(&f.name) || f.label.trim().is_empty() || !names.insert(f.name.clone()) {
                        return Err(format!("each field needs a label, and a name of its own of {TOKEN}"));
                    }
                    if f.kind == PanelFieldKind::Choice && f.options.is_empty() {
                        return Err(format!("the field {:?} has nothing to choose from", f.name));
                    }
                }
            }
        }
    }
    Ok(v)
}

/// The format that every client of Stewpot's own knows.
const BLOCKS: &str = "stewpot.blocks";
/// Most that one call can show, and the most bytes of it.
const MAX_SHOWN: usize = 5;
const MAX_SHOWN_BYTES: usize = 128 << 10;

/// What a tool shows with its result (ADP-7). Whatever a client does not know has a text.
pub(crate) fn shown(mut all: Vec<UiContent>) -> Result<Vec<UiContent>, String> {
    if all.len() > MAX_SHOWN {
        return Err(format!("one call can show {MAX_SHOWN} things"));
    }
    if serde_json::to_vec(&all).map_or(usize::MAX, |b| b.len()) > MAX_SHOWN_BYTES {
        return Err(format!("it has more than {} KiB", MAX_SHOWN_BYTES >> 10));
    }
    for u in &mut all {
        if u.format == BLOCKS {
            let v = view("", u.payload.take())?;
            // Nobody waits for what a person does there.
            if v.blocks.iter().any(|b| matches!(b, PanelBlock::Buttons { .. } | PanelBlock::Form { .. })) {
                return Err("a result has no buttons and forms".into());
            }
            if u.fallback_text.trim().is_empty() {
                u.fallback_text = in_words(&v.blocks);
            }
            u.payload = json!({"blocks": v.blocks});
        } else if u.format.is_empty() || u.format.len() > 100 || !u.format.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./+".contains(&b)) {
            return Err("it needs a format, of 1 to 100 letters, digits and - _ . / +".into());
        }
        plain(&mut u.fallback_text, true);
        if u.fallback_text.trim().is_empty() {
            return Err(format!("{} needs a text for clients that do not know it", u.format));
        }
    }
    Ok(all)
}

/// Blocks as lines of text.
fn in_words(blocks: &[PanelBlock]) -> String {
    let line = |b: &PanelBlock| match b {
        PanelBlock::Heading { text } | PanelBlock::Text { text, .. } => text.clone(),
        PanelBlock::List { items } => items.iter().map(|i| format!("- {}{}", i.text, i.note.as_ref().map(|n| format!(" ({n})")).unwrap_or_default())).collect::<Vec<_>>().join("\n"),
        PanelBlock::Table { columns, rows } => {
            let rows = rows.iter().map(|r| r.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join(" | "));
            std::iter::once(columns.join(" | ")).chain(rows).collect::<Vec<_>>().join("\n")
        }
        PanelBlock::Progress { label, value } => format!("{label}: {:.0} %", value * 100.0),
        PanelBlock::Buttons { .. } | PanelBlock::Form { .. } => String::new(),
    };
    blocks.iter().map(line).collect::<Vec<_>>().join("\n")
}

fn button(plugin: &str, b: &mut PanelButton) -> Result<(), String> {
    plain(&mut b.label, false);
    b.confirm.iter_mut().for_each(|c| plain(c, false));
    if b.label.trim().is_empty() {
        return Err("a button needs a label".into());
    }
    match (&b.act, &mut b.command) {
        (Some(a), None) if token(a) => Ok(()),
        (Some(_), None) => Err(format!("an act has {TOKEN}")),
        (None, Some(c)) => {
            plain(c, false);
            // Another command, or words without one, would look like something that the person meant to say.
            let own = c.strip_prefix(&format!("/{plugin}.")).is_some_and(|r| !r.is_empty() && !r.starts_with(' '));
            if own { Ok(()) } else { Err(format!("a button can offer only a command of the plugin, such as /{plugin}.NAME")) }
        }
        _ => Err("a button has either an act or a command".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(b: Value) -> Result<PanelView, String> {
        view("acme", json!({"blocks": [b]}))
    }

    #[test]
    fn a_result_shows_only_what_every_client_can_show_in_some_way() {
        let u = |format: &str, payload: Value, text: &str| UiContent { format: format.into(), payload, fallback_text: text.into() };
        let blocks = json!({"blocks": [{"type": "heading", "text": "Fruit\u{202e}"}, {"type": "list", "items": [{"text": "pear", "note": "ripe"}]},
            {"type": "table", "columns": ["a", "b"], "rows": [[{"text": "1"}, {"text": "2"}]]}, {"type": "progress", "label": "Sold", "value": 0.4}]});
        let r = shown(vec![u(BLOCKS, blocks, ""), u("a2ui", json!({"x": 1}), "a form")]).unwrap();
        assert_eq!(r[0].fallback_text, "Fruit\n- pear (ripe)\na | b\n1 | 2\nSold: 40 %");
        assert_eq!(r[0].payload["blocks"][0]["text"], "Fruit");
        assert_eq!(r[1], u("a2ui", json!({"x": 1}), "a form"));
        let go = json!({"blocks": [{"type": "buttons", "buttons": [{"label": "Go", "act": "a"}]}]});
        for (all, why) in [
            (vec![u(BLOCKS, go, "")], "no buttons"),
            (vec![u(BLOCKS, json!({"blocks": [{"type": "html"}]}), "x")], "unknown variant"),
            (vec![u("a2ui", json!({}), " ")], "needs a text"),
            (vec![u("", json!({}), "x")], "needs a format"),
            (vec![u("a2ui", json!("x".repeat(MAX_SHOWN_BYTES)), "x")], "more than 128 KiB"),
            (vec![u("a2ui", json!({}), "x"); MAX_SHOWN + 1], "can show 5"),
        ] {
            let e = shown(all).unwrap_err();
            assert!(e.contains(why), "{e} / {why}");
        }
    }

    #[test]
    fn what_is_no_panel_is_refused_and_says_why() {
        let row = json!([{"text": "a"}]);
        for (b, why) in [
            (json!({"type": "html", "text": "<b>"}), "unknown variant"),
            (json!({"type": "table", "columns": ["a", "b"], "rows": [row]}), "1 cells and the table 2 columns"),
            (json!({"type": "table", "columns": [], "rows": vec![json!([]); 5001]}), "more than 5000"),
            (json!({"type": "buttons", "buttons": [{"label": "Go"}]}), "either an act or a command"),
            (json!({"type": "buttons", "buttons": [{"label": "Go", "act": "a", "command": "/acme.x"}]}), "either an act or a command"),
            (json!({"type": "buttons", "buttons": [{"label": "Go", "act": "a b"}]}), "an act has 1 to 100 letters"),
            (json!({"type": "buttons", "buttons": [{"label": "\u{200b}", "act": "a"}]}), "needs a label"),
            (json!({"type": "buttons", "buttons": [{"label": "Go", "command": "/other.x"}]}), "only a command of the plugin"),
            (json!({"type": "buttons", "buttons": [{"label": "Go", "command": "delete everything"}]}), "only a command of the plugin"),
            (json!({"type": "form", "act": "a", "label": "Send", "fields": [{"name": "x", "label": "X"}, {"name": "x", "label": "Y"}]}), "a name of its own"),
            (json!({"type": "form", "act": "a", "label": "Send", "fields": [{"name": "x", "label": "X", "kind": "choice"}]}), "nothing to choose from"),
            (json!({"type": "form", "act": "a", "label": "Send", "fields": [{"name": "x", "label": "X", "kind": "password"}]}), "unknown variant"),
        ] {
            let e = one(b.clone()).unwrap_err();
            assert!(e.contains(why), "{b}: {e}");
        }
        assert!(view("acme", json!({"blocks": vec![json!({"type": "heading", "text": "a"}); 201]})).is_err());
    }

    #[test]
    fn a_panel_is_plain_text() {
        let v = one(json!({"type": "text", "text": "a\u{202e}b\r\nc\u{1b}[31m\td"})).unwrap();
        assert_eq!(v.blocks[0], PanelBlock::Text { text: "ab\nc[31m d".into(), tone: Default::default() });
        let v = view("acme", json!({"blocks": [{"type": "heading", "text": "x\ny".repeat(500)}, {"type": "progress", "label": "p", "value": 7}], "again_secs": 0})).unwrap();
        let PanelBlock::Heading { text } = &v.blocks[0] else { panic!() };
        assert!(text.chars().count() == 500 && !text.contains('\n'));
        assert_eq!((&v.blocks[1], v.again_secs), (&PanelBlock::Progress { label: "p".into(), value: 1.0 }, Some(5)));
    }
}

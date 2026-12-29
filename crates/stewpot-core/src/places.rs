//! Errors and events name no folders of this computer to clients that may not read its configuration (SDK-18).
//!
//! What such a client works with it may know: the workspace of the session, its copy and its scratchpads. What agents, tools and
//! people say, and what somebody is asked to approve, is the session itself and stays as it is.

use std::borrow::Cow;
use std::path::Path;

use serde_json::Value;
use stewpot_protocol::{ErrorCode, Event, EventKind, RpcError, Scope, SessionId};

use crate::engine::ClientCtx;
use crate::runtime::Runtime;

/// What stands for a path.
const HIDDEN: &str = "[a path of this computer]";

/// Whether the client may know where things are: it could read the configuration too. A token for single sessions is not for that.
fn may_know(client: &ClientCtx) -> bool {
    client.has(Scope::ManageConfig) && client.sessions.is_none() && client.agent.is_none()
}

/// What is hidden from a client, and what is not.
pub(crate) struct Places {
    /// Folders of this computer, longest first.
    closed: Vec<String>,
    /// Folders of the session, longest first.
    open: Vec<String>,
}

/// Both forms of a folder, if it is one and not the root of everything.
fn forms(p: &Path) -> impl Iterator<Item = String> {
    let real = std::fs::canonicalize(p).ok();
    [Some(p.to_path_buf()), real].into_iter().flatten().filter(|p| p.is_absolute() && p.parent().is_some()).map(|p| p.display().to_string().trim_end_matches(['/', '\\']).to_string())
}

fn sorted(all: Vec<String>) -> Vec<String> {
    let mut all: Vec<_> = all.into_iter().filter(|p| !p.is_empty()).collect();
    all.sort_by_key(|p| std::cmp::Reverse(p.len()));
    all.dedup();
    all
}

impl Places {
    /// `None` for a client that may know them. `asked` is the workspace that the client named itself.
    pub fn of(rt: &Runtime, client: &ClientCtx, session: Option<&SessionId>, asked: Option<&str>) -> Option<Places> {
        if may_know(client) {
            return None;
        }
        let c = &rt.cfg;
        let own = stewpot_protocol::folders::config_dir(&c.data_dir);
        let mut closed: Vec<String> = [&c.home, &c.data_dir, &own, &c.scratch_dir, &c.copies_dir, &std::env::temp_dir()].into_iter().flat_map(|p| forms(p)).collect();
        let mut open: Vec<String> = asked.into_iter().flat_map(|p| forms(Path::new(p))).collect();
        let meta = session.and_then(|id| rt.meta(id)).filter(|m| client.may_see(&m.owner, &m.session_id));
        if let Some(m) = meta {
            let place = m.copy.iter().flat_map(|c| [&c.path].into_iter().chain(&c.of));
            open.extend([&m.workspace].into_iter().chain(place).flat_map(|p| forms(Path::new(p))));
            open.extend(forms(&c.scratch_dir.join(&m.session_id.0)));
            if let Some(s) = rt.live(&m.session_id) {
                open.extend(s.env.shared.joined.iter().flat_map(|(_, p)| forms(p)));
            }
        }
        // What lies next to the project, wherever that is.
        closed.extend(open.iter().filter_map(|p| Path::new(p).parent()).flat_map(forms).collect::<Vec<_>>());
        Some(Places { closed: sorted(closed), open: sorted(open) })
    }

    fn text<'a>(&self, s: &'a str) -> Cow<'a, str> {
        if !self.closed.iter().any(|p| s.contains(p.as_str())) {
            return Cow::Borrowed(s);
        }
        let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
        let starts = |rest: &str, all: &[String]| all.iter().find(|p| rest.strip_prefix(p.as_str()).is_some_and(|r| !r.starts_with(word))).map(String::len);
        let (mut out, mut at, mut before) = (String::with_capacity(s.len()), 0, None);
        while let Some(c) = s[at..].chars().next() {
            let rest = &s[at..];
            let begins = !before.is_some_and(|b: char| word(b) || matches!(b, '/' | '\\')) || s[..at].ends_with("://");
            let end = |from: usize| from + rest[from..].find(|c: char| c.is_whitespace() || "\"'`,;:)]}<>|".contains(c)).unwrap_or(rest.len() - from);
            let (open, closed) = if begins { (starts(rest, &self.open), starts(rest, &self.closed)) } else { (None, None) };
            // What is closed in an open folder stays closed: a client can name any folder as its workspace.
            let len = if let Some(n) = open.filter(|n| closed.is_none_or(|c| c <= *n)) {
                // A way out of the folder is a path like any other.
                let whole = &rest[..end(n)];
                out.push_str(if whole.split(['/', '\\']).any(|p| p == "..") { HIDDEN } else { whole });
                whole.len()
            } else if let Some(n) = closed {
                out.push_str(HIDDEN);
                end(n)
            } else {
                out.push(c);
                c.len_utf8()
            };
            before = s[at..at + len].chars().last();
            at += len;
        }
        Cow::Owned(out)
    }

    fn value(&self, v: &mut Value) {
        match v {
            Value::String(s) => {
                if let Cow::Owned(t) = self.text(s) {
                    *s = t;
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|v| self.value(v)),
            Value::Object(o) => o.values_mut().for_each(|v| self.value(v)),
            _ => {}
        }
    }

    /// The error as this client gets it.
    pub fn error(&self, mut e: RpcError) -> RpcError {
        e.message = self.text(&e.message).into_owned();
        e
    }

    /// The event as this client gets it. One that was changed has no hash, which would not fit it.
    pub fn event<'a>(&self, e: &'a Event) -> Cow<'a, Event> {
        if is_content(&e.kind) {
            return Cow::Borrowed(e);
        }
        let Ok(was) = serde_json::to_value(&e.kind) else { return Cow::Borrowed(e) };
        let mut is = was.clone();
        self.value(&mut is);
        if is == was {
            return Cow::Borrowed(e);
        }
        // Only texts changed. If one of them has to be something else, better no event than its path.
        let kind = serde_json::from_value(is).unwrap_or(EventKind::Error { code: ErrorCode::Forbidden, message: "this event is not shown to this client".into(), retryable: false });
        Cow::Owned(Event { kind, hash: None, ..e.clone() })
    }
}

/// What agents, tools and people say, and what somebody is asked. A new kind of event is none of these until it is named here.
fn is_content(k: &EventKind) -> bool {
    use EventKind::*;
    match k {
        TurnFinished { reason, .. } => reason != "error",
        TurnStarted { .. } | InputAdded { .. } | ModelDelta { .. } | ModelMessage { .. } | ToolRequested { .. } | ToolStarted { .. } | ToolOutputChunk { .. } | ToolFinished { .. } | FileChanged { .. }
        | ApprovalRequested { .. } | ApprovalResolved { .. } | QuestionRequested { .. } | QuestionResolved { .. } | HookRequested { .. } | SideQuestionAnswered { .. } | ContextCompacted { .. }
        | InstructionsLoaded { .. } | SubagentStarted { .. } | SubagentFinished { .. } | TaskUpdated { .. } | MessageReceived { .. } | TimerSet { .. } | TimerFired { .. } | UiBlock { .. } => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)] // paths of Unix
    #[test]
    fn only_paths_of_this_computer_are_hidden() {
        let p = Places { closed: sorted(vec!["/home/ann".into(), "/home/ann/My Data".into(), "/srv/work".into()]), open: sorted(vec!["/srv/work/shop".into(), "/home/ann/pads/s_1".into()]) };
        for (was, is) in [
            ("cannot read /home/ann/.aws/config: gone", "cannot read [a path of this computer]: gone"),
            ("in \"/home/ann/My Data/x.toml\", line 3", "in \"[a path of this computer]\", line 3"),
            ("/srv/work/shop/src/a.rs and /srv/work/other/b.rs", "/srv/work/shop/src/a.rs and [a path of this computer]"),
            ("/srv/work/shop-2/a", "[a path of this computer]"),
            ("/srv/work/shop/../other", "[a path of this computer]"),
            ("file=/home/ann", "file=[a path of this computer]"),
            ("/home/ann/pads/s_1/notes.md", "/home/ann/pads/s_1/notes.md"),
            ("/home/anna/x and web/home/ann/x", "/home/anna/x and web/home/ann/x"),
            ("GET /v1/messages", "GET /v1/messages"),
            ("at file:///home/ann/.aws/config", "at file://[a path of this computer]"),
        ] {
            assert_eq!(p.text(was), is);
        }
        // Naming a folder above opens nothing in it.
        let p = Places { closed: sorted(vec!["/home/ann".into(), "/home/ann/pot".into()]), open: sorted(vec!["/home".into()]) };
        assert_eq!(p.text("/home/ann/pot/x and /home/ann and /home/all"), "[a path of this computer] and [a path of this computer] and /home/all");
        let p = Places { closed: sorted(vec!["/home/ann".into(), "/home/ann/pot".into()]), open: sorted(vec!["/home/ann".into()]) };
        assert_eq!(p.text("/home/ann/pot/x and /home/ann/a"), "[a path of this computer] and /home/ann/a");
    }
}

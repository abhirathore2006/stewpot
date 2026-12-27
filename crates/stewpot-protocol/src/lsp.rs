//! What language servers found in files that the agent changed (LSP-1).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::EventKind;

/// An error a language server reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LspDiagnostic {
    /// The file, by its path in the project.
    pub path: String,
    /// Line, from 1.
    pub line: u32,
    /// Column in characters, from 1.
    pub column: u32,
    /// The server's name for this kind of error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// What the server says.
    pub message: String,
}

/// What to show people for an event of a language server. The second part says whether it is about
/// errors.
pub fn lsp_shown(kind: &EventKind) -> Option<(String, bool)> {
    let EventKind::LspDiagnostics { server, errors, more, unsure, note } = kind else { return None };
    let Some(e) = errors.first() else { return note.as_ref().map(|n| (format!("Language server {server}: {n}"), false)) };
    let n = errors.len() + *more as usize;
    let what = match (n, unsure) {
        (1, false) => "1 new error".to_string(),
        (n, false) => format!("{n} new errors"),
        (1, true) => "1 error, perhaps not new".into(),
        (n, true) => format!("{n} errors, perhaps not all new"),
    };
    let message: String = e.message.lines().next().unwrap_or_default().chars().take(120).collect();
    let rest = if n > 1 { ", and more" } else { "" };
    Some((format!("Language server {server}: {what}: {}:{} {message}{rest}", e.path, e.line), true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_says_what_is_new() {
        let e = LspDiagnostic { path: "src/a.rs".into(), line: 3, column: 1, code: None, message: "no such name\nhelp: x".into() };
        let told = |errors: Vec<LspDiagnostic>, more, unsure, note: Option<&str>| lsp_shown(&EventKind::LspDiagnostics { server: "rust".into(), errors, more, unsure, note: note.map(String::from) });
        assert_eq!(told(vec![e.clone()], 0, false, None), Some(("Language server rust: 1 new error: src/a.rs:3 no such name".into(), true)));
        assert_eq!(told(vec![e], 4, true, None).unwrap().0, "Language server rust: 5 errors, perhaps not all new: src/a.rs:3 no such name, and more");
        assert_eq!(told(vec![], 0, false, Some("not ready yet")), Some(("Language server rust: not ready yet".into(), false)));
        assert_eq!(told(vec![], 0, false, None), None);
    }
}

//! What a server says of a call while it works on it (MCP-24).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use crate::jsonrpc::truncate;

/// Said at once at most; after that five a second. A server can send as many as it likes.
const AT_ONCE: f64 = 20.0;
const EACH_SECOND: f64 = 5.0;
const MAX_TEXT: usize = 300;

struct Call {
    to: UnboundedSender<String>,
    left: f64,
    at: Instant,
}

/// Who wants to hear, by the ID of the request.
#[derive(Clone, Default)]
pub(crate) struct Told(Arc<Mutex<HashMap<u64, Call>>>);

/// Ends the listening when the request ends or is given up.
pub(crate) struct Listening(Told, u64);

impl Drop for Listening {
    fn drop(&mut self) {
        self.0.calls().remove(&self.1);
    }
}

impl Told {
    fn calls(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Call>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn listen(&self, id: u64, to: UnboundedSender<String>) -> Listening {
        self.calls().insert(id, Call { to, left: AT_ONCE, at: Instant::now() });
        Listening(self.clone(), id)
    }

    /// The server sent a notification.
    pub(crate) fn notified(&self, method: &str, params: &Value) {
        if method != "notifications/progress" {
            return tracing::trace!("MCP notification {method}");
        }
        let Some(id) = params["progressToken"].as_u64() else { return };
        let mut calls = self.calls();
        let (Some(call), Some(text)) = (calls.get_mut(&id), line(params)) else { return };
        let now = Instant::now();
        call.left = (call.left + now.duration_since(call.at).as_secs_f64() * EACH_SECOND).min(AT_ONCE);
        call.at = now;
        if call.left >= 1.0 {
            call.left -= 1.0;
            let _ = call.to.send(text);
        }
    }
}

/// Such as `3 of 10: reading the index`.
fn line(params: &Value) -> Option<String> {
    let number = |k: &str| params[k].as_f64().filter(|n| n.is_finite() && *n >= 0.0).map(|n| ((n * 100.0).round() / 100.0).to_string());
    let far = match (number("progress"), number("total")) {
        (Some(n), Some(all)) => format!("{n} of {all}"),
        (Some(n), None) => n,
        _ => return None,
    };
    let said: String = params["message"].as_str().unwrap_or_default().chars().map(|c| if c.is_control() { ' ' } else { c }).take(MAX_TEXT + 1).collect();
    Some(if said.trim().is_empty() { format!("{far}\n") } else { format!("{far}: {}\n", truncate(said.trim(), MAX_TEXT)) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::sync::mpsc::unbounded_channel;

    #[test]
    fn progress_goes_to_its_own_call_and_not_in_floods() {
        let told = Told::default();
        let ((a, mut of_a), (b, mut of_b)) = (unbounded_channel(), unbounded_channel());
        let (first, _second) = (told.listen(1, a), told.listen(2, b));
        let say = |id: u64, more: Value| {
            let mut p = json!({"progressToken": id, "progress": 3});
            p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            told.notified("notifications/progress", &p);
        };
        say(1, json!({"total": 10, "message": "reading\n\u{1b}[31mthe index"}));
        say(1, json!({"progress": 0.333333}));
        say(1, json!({"progress": "many"}));
        say(9, json!({}));
        assert_eq!((of_a.try_recv().unwrap(), of_a.try_recv().unwrap()), ("3 of 10: reading  [31mthe index\n".into(), "0.33\n".into()));
        assert!(of_a.try_recv().is_err() && of_b.try_recv().is_err());
        for _ in 0..1000 {
            say(2, json!({"message": "x".repeat(5000)}));
        }
        let got: Vec<String> = std::iter::from_fn(|| of_b.try_recv().ok()).collect();
        assert!((20..30).contains(&got.len()) && got.iter().all(|t| t.len() < 400), "{}", got.len());
        // Nothing holds the output open once the call is over.
        drop(first);
        say(1, json!({}));
        assert!(matches!(of_a.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)));
    }
}

//! Work that goes on at the server after a call: the extension `io.modelcontextprotocol/tasks`
//! (MCP-11 to MCP-14). The server decides whether a call becomes a task. The core follows it, as it does its own
//! background work; here is only what is said to the server.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::questions::AskUser;
use stewpot_core::tasks::{Look, LookError, ServerTask};
use stewpot_protocol::TaskState;

use crate::client::CallOptions;
use crate::error::McpError;
use crate::extensions::Extension;
use crate::questions;
use crate::tools::{map_call_result, CallTarget};

pub(crate) const TASKS: Extension = Extension { id: "io.modelcontextprotocol/tasks", offer: |_| Some(json!({})) };

/// Longest ID that is taken.
const MAX_ID: usize = 512;
/// Questions of one task.
const MAX_QUESTIONS: usize = 20;
/// Time for one request about a task.
const SOON: Duration = Duration::from_secs(30);

/// The task in the answer to a call, if it became one.
pub(crate) fn started(v: &Value) -> Option<Result<String, McpError>> {
    if v["resultType"] != "task" {
        return None;
    }
    let id = v["taskId"].as_str().filter(|i| !i.is_empty() && i.len() <= MAX_ID);
    Some(id.map(String::from).ok_or_else(|| McpError::Protocol("a task without a usable ID".into())))
}

/// A task at a server.
pub(crate) struct AtServer {
    pub server: String,
    pub id: String,
    pub target: Arc<dyn CallTarget>,
    pub answers: Mutex<Answers>,
}

/// What the user said.
#[derive(Default)]
pub(crate) struct Answers {
    /// Questions that were answered. The server may name them until it has taken the answer in.
    keys: HashSet<String>,
    /// How many were asked in all.
    asked: usize,
    /// What the server has not got yet. The user is not asked again because of that.
    unsent: Option<Value>,
}

impl AtServer {
    async fn request(&self, method: &str, more: Value) -> Result<Value, McpError> {
        let mut params = json!({ "taskId": self.id });
        if let (Some(p), Value::Object(more)) = (params.as_object_mut(), more) {
            p.extend(more);
        }
        self.target.request(method, params, CallOptions { timeout: Some(SOON), ..Default::default() }).await
    }

    fn answers(&self) -> std::sync::MutexGuard<'_, Answers> {
        self.answers.lock().unwrap_or_else(|p| p.into_inner())
    }

    async fn send(&self) -> Result<(), LookError> {
        let unsent = self.answers().unsent.clone();
        if let Some(answers) = unsent {
            let sent = self.request("tasks/update", json!({ "inputResponses": answers })).await;
            let refused = matches!(sent, Err(McpError::Rpc { code: UNKNOWN, .. }));
            if !refused {
                sent.map_err(failed)?;
            }
            let mut a = self.answers();
            a.unsent = None;
            if refused {
                // It may have had them, and lost only its word on that. If not, it still names the questions.
                a.keys.retain(|k| answers.get(k).is_none());
            }
        }
        Ok(())
    }
}

/// The server says that it does not know the task, or the session has left the server.
const UNKNOWN: i64 = -32602;

fn failed(e: McpError) -> LookError {
    match e {
        McpError::Rpc { code: UNKNOWN, .. } | McpError::Detached(_) => LookError::Gone(e.to_string()),
        e => LookError::Later(e.to_string()),
    }
}

#[async_trait]
impl ServerTask for AtServer {
    fn id(&self) -> &str {
        &self.id
    }

    async fn look(&self) -> Result<Look, LookError> {
        self.send().await?;
        let v = self.request("tasks/get", json!({})).await.map_err(failed)?;
        let mut look = Look {
            state: TaskState::Working,
            says: v["statusMessage"].as_str().map(String::from),
            again: v["pollIntervalMs"].as_u64().map(Duration::from_millis),
            questions: None,
            result: None,
        };
        match v["status"].as_str() {
            Some("working") => {}
            Some("input_required") => {
                let mut open = v["inputRequests"].as_object().cloned().unwrap_or_default();
                open.retain(|k, _| !self.answers().keys.contains(k));
                // Without one it only has not seen the last answer yet.
                if !open.is_empty() {
                    (look.state, look.questions) = (TaskState::InputRequired, Some(Value::Object(open)));
                }
            }
            Some("completed") => {
                let r = map_call_result(&v["result"]);
                look.state = if r.is_error { TaskState::Failed } else { TaskState::Completed };
                look.result = Some(r.output);
            }
            Some("failed") => {
                look.state = TaskState::Failed;
                look.result = Some(v["error"]["message"].as_str().or(v["statusMessage"].as_str()).unwrap_or("the server says no more").to_string());
            }
            Some("cancelled") => look.state = TaskState::Cancelled,
            _ => return Err(LookError::Later(format!("MCP server {} says nothing usable about the task", self.server))),
        }
        Ok(look)
    }

    async fn answer(&self, open: Value, ask: &dyn AskUser) -> Result<(), LookError> {
        let keys: Vec<String> = open.as_object().into_iter().flat_map(|o| o.keys().cloned()).collect();
        if self.answers().asked + keys.len() > MAX_QUESTIONS {
            return Err(LookError::Gone(format!("MCP server {} kept asking", self.server)));
        }
        let (answers, _) = questions::answer(&self.server, &open, ask).await.map_err(|e| match e {
            McpError::Question(_) | McpError::Protocol(_) => LookError::Gone(e.to_string()),
            e => failed(e),
        })?;
        {
            let mut a = self.answers();
            a.asked += keys.len();
            a.keys.extend(keys);
            a.unsent = Some(answers);
        }
        self.send().await
    }

    async fn cancel(&self) -> Result<(), LookError> {
        self.request("tasks/cancel", json!({})).await.map(drop).map_err(failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives these answers in turn, and notes what it was asked.
    #[derive(Default)]
    struct Says(Mutex<Vec<Result<Value, McpError>>>, Mutex<Vec<String>>);

    #[async_trait]
    impl CallTarget for Says {
        async fn call_tool(&self, _: &str, _: Value, _: CallOptions) -> Result<Value, McpError> {
            unreachable!()
        }
        async fn read_resource(&self, _: &str, _: CallOptions) -> Result<Value, McpError> {
            unreachable!()
        }
        async fn request(&self, method: &str, _: Value, _: CallOptions) -> Result<Value, McpError> {
            self.1.lock().unwrap().push(method.into());
            self.0.lock().unwrap().remove(0)
        }
    }

    struct Yes(std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl AskUser for Yes {
        async fn ask(&self, _: stewpot_core::questions::Question) -> stewpot_core::questions::Answer {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            stewpot_core::questions::Answer::Accept(Default::default())
        }
    }

    /// The user is asked once, however often the server fails to take the answer, and no fault that passes loses the task.
    #[tokio::test]
    async fn an_answer_is_sent_again_and_not_asked_for_again() {
        let fault = |code| Err(McpError::Rpc { code, message: "busy".into(), data: Value::Null });
        let asks = json!({"status": "input_required", "inputRequests": {"q": {"method": "elicitation/create", "params": {"message": "Go on?", "requestedSchema": {"type": "object", "properties": {}}}}}});
        let says = Arc::new(Says(Mutex::new(vec![fault(-32603), Ok(asks.clone()), fault(-32603), fault(-32000), Ok(json!({})), Ok(asks), fault(-32602)]), Default::default()));
        let task = AtServer { server: "s".into(), id: "t".into(), target: says.clone(), answers: Default::default() };
        let user = Yes(Default::default());
        assert!(matches!(task.look().await, Err(LookError::Later(_))));
        let questions = task.look().await.ok().unwrap().questions.unwrap();
        assert!(matches!(task.answer(questions, &user).await, Err(LookError::Later(_))));
        assert!(matches!(task.look().await, Err(LookError::Later(_))));
        // Taken in at last. The server still names the question.
        assert!(task.look().await.ok().unwrap().questions.is_none());
        assert!(matches!(task.look().await, Err(LookError::Gone(_))));
        assert_eq!(user.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(*says.1.lock().unwrap(), ["tasks/get", "tasks/get", "tasks/update", "tasks/update", "tasks/update", "tasks/get", "tasks/get"]);
    }

    /// Only a look says that a task is gone.
    #[tokio::test]
    async fn an_answer_that_is_refused_loses_no_task() {
        let gone = || Err(McpError::Rpc { code: -32602, message: "had that".into(), data: Value::Null });
        let done = json!({"status": "completed", "result": {"content": [{"type": "text", "text": "ok"}]}});
        let says = Arc::new(Says(Mutex::new(vec![gone(), Ok(done)]), Default::default()));
        let task = AtServer { server: "s".into(), id: "t".into(), target: says, answers: Default::default() };
        task.answers().unsent = Some(json!({"q": {}}));
        assert_eq!(task.look().await.ok().unwrap().result.as_deref(), Some("ok"));
    }

    #[test]
    fn only_a_usable_task_is_taken() {
        assert!(started(&json!({"content": []})).is_none());
        assert_eq!(started(&json!({"resultType": "task", "taskId": "t"})).unwrap().unwrap(), "t");
        for bad in [json!({"resultType": "task"}), json!({"resultType": "task", "taskId": ""}), json!({"resultType": "task", "taskId": "x".repeat(MAX_ID + 1)})] {
            assert!(started(&bad).unwrap().is_err(), "{bad}");
        }
    }
}

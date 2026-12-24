//! JSON-RPC 2.0 framing.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::RpcError;
use crate::events::Event;

/// A request or notification ID.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RequestId {
    /// Numeric ID.
    Num(i64),
    /// String ID.
    Str(String),
}

/// A request from client to core.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Request {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// ID. Absent for notifications.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<RequestId>,
    /// Method name.
    pub method: String,
    /// Parameters.
    #[serde(default)]
    pub params: serde_json::Value,
}

/// A response from core to client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Response {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// ID of the request; null when the request could not be parsed.
    pub id: Option<RequestId>,
    /// Result on success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    /// Error on failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    /// A success response.
    pub fn ok(id: Option<RequestId>, result: serde_json::Value) -> Self {
        Response { jsonrpc: "2.0".into(), id, result: Some(result), error: None }
    }

    /// An error response.
    pub fn err(id: Option<RequestId>, error: RpcError) -> Self {
        Response { jsonrpc: "2.0".into(), id, result: None, error: Some(error) }
    }
}

/// Parameters of the `event` notification the core sends for each event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventNotification {
    /// Subscription the event belongs to.
    pub subscription: String,
    /// The event.
    pub event: Event,
}

/// A notification from core to client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Notification {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// Method: `event`.
    pub method: String,
    /// Parameters.
    pub params: serde_json::Value,
}

impl Notification {
    /// An `event` notification.
    pub fn event(subscription: &str, event: &Event) -> Self {
        Notification {
            jsonrpc: "2.0".into(),
            method: "event".into(),
            params: serde_json::to_value(EventNotification {
                subscription: subscription.into(),
                event: event.clone(),
            })
            .unwrap_or_default(),
        }
    }
}

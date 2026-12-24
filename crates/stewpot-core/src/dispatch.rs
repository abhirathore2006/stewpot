//! Method dispatch.

use serde_json::Value;
use stewpot_protocol::{ErrorCode, RpcError};

use crate::engine::ClientCtx;
use crate::runtime::Runtime;

/// Dispatch one authorised request.
pub async fn dispatch(_rt: &Runtime, _client: &ClientCtx, method: &str, _params: Value) -> Result<Value, RpcError> {
    Err(RpcError::new(ErrorCode::MethodNotFound, format!("{method} is not implemented yet")))
}

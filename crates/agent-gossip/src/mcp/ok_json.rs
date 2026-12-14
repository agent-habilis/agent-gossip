use anyhow::Result;
use rmcp::model::{CallToolResult, Content, ErrorData as McpError};
use serde::Serialize;

use super::to_mcp_error;
use crate::emission::visible_text;

/// One-content JSON success result.
pub(crate) fn ok_json<T: Serialize>(value: T) -> Result<CallToolResult, McpError> {
    Ok(CallToolResult::success(vec![
        Content::json(value).map_err(to_mcp_error)?,
    ]))
}

/// As [`ok_json`], for a value that holds text that peers wrote.
pub(crate) fn ok_peer_json(value: &serde_json::Value) -> CallToolResult {
    let text = visible_text(&value.to_string());
    CallToolResult::success(vec![Content::text(text)])
}

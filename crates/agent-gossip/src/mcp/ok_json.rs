use rmcp::model::{CallToolResult, ContentBlock, ErrorData as McpError};
use serde::Serialize;

pub(crate) fn ok_json<T: Serialize>(value: T) -> Result<CallToolResult, McpError> {
    let text = serde_json::to_string(&value)
        .map_err(|error| McpError::internal_error(format!("serialize result: {error}"), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

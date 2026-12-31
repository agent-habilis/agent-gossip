use rmcp::model::ErrorData as McpError;

use crate::tool_call::tool_error::ToolError;

impl From<ToolError> for McpError {
    fn from(error: ToolError) -> Self {
        match error {
            ToolError::BadArgument { message, data } => McpError::invalid_params(message, data),
            ToolError::Failed(message) => McpError::internal_error(message, None),
        }
    }
}

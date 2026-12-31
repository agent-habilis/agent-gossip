use super::tool_error::ToolError;
use crate::a2a::TaskId;

pub(crate) fn parse_task_id(raw: &str) -> Result<TaskId, ToolError> {
    raw.parse()
        .map_err(|error: String| ToolError::bad_argument(error))
}

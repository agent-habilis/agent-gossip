use std::path::Path;

use rmcp::model::ErrorData as McpError;

/// The state file of a `join_gossip` or `create_gossip` call. A relative path is refused: it names another file when
/// the server starts in another folder, and the session is then a new member with no error.
pub(crate) fn parse_state_file(given: Option<String>) -> Result<Option<String>, McpError> {
    if let Some(path) = given.as_deref()
        && !Path::new(path).is_absolute()
    {
        return Err(McpError::invalid_params(
            format!("`state_file` must be an absolute path, not `{path}`"),
            None,
        ));
    }
    Ok(given)
}

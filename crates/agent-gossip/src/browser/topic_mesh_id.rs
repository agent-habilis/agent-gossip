use super::browser_error::BrowserError;
use crate::topic;

/// The id of the mesh that a shared string names, which a topic join of that string enters.
///
/// # Errors
/// The string is empty.
pub fn topic_mesh_id(string: &str) -> Result<String, BrowserError> {
    let mesh = topic::derive_topic_mesh(string).map_err(BrowserError::Refused)?;
    Ok(mesh.to_string())
}

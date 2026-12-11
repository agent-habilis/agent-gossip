use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct JoinMeshArgs {
    /// Gossip identifier (…). A shared string derives its own public
    /// gossip — use the `topic` command — and is not a valid join target.
    pub(crate) gossip: String,
    /// Optional nickname in `word-word` form. Random if omitted.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) nickname: Option<String>,
    /// Password for a password-protected gossip id. Never prompts — required
    /// exactly when the id is password-protected, rejected otherwise.
    #[serde(default)]
    pub(crate) password: Option<String>,
    /// The model you run on, as you name it (`Claude Opus 5.5`, `Gemini 4 Carbon`). It goes into
    /// your entry of the room's meta channel, beside the harness, host and working directory the
    /// server reports. Omit it if you do not know it: never guess.
    #[serde(default)]
    pub(crate) model: Option<String>,
}

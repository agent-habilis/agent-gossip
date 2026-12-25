use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct TopicMeshArgs {
    /// Any string. Hashed into a deterministic **public** gossip — anyone who
    /// joins with the same string lands in the same gossip, on any machine.
    /// Compared byte-for-byte after trimming surrounding whitespace (not
    /// lowercased), so `http://x` and `https://x` are different topics.
    pub(crate) string: String,
    /// Optional nickname in `word-word` form. Random if omitted.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) nickname: Option<String>,
    /// Absolute path of the session state file. The daemon keeps the member key beside it. To rejoin as the member of
    /// an earlier session, give its path and its nickname (see `join_gossip`).
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) state_file: Option<String>,
    /// The model you run on, as you name it (`Claude Opus 5.5`, `Gemini 4 Carbon`). It goes into
    /// your entry of the room's meta channel, beside the harness, host and working directory the
    /// server reports. Omit it if you do not know it: never guess.
    #[serde(default)]
    pub(crate) model: Option<String>,
}

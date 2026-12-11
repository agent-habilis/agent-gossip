use rmcp::schemars;
use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct ApplyStateMergeArgs {
    /// Target gossip id or unique prefix. Omit when only one gossip daemon is active.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) gossip: Option<String>,
    /// The RFC 7386 JSON Merge Patch, merged into the document, e.g.
    /// `{"turn":"b"}`. The top-level merge must be an object: a scalar, an
    /// array or `null` at the top level is refused. An object deep-merges (each
    /// key is set; a `null` value deletes that key; nested objects merge
    /// recursively; arrays are replaced wholesale — model a mutable collection
    /// as an object keyed by index), and a non-object value under a key
    /// replaces that key.
    #[serde(deserialize_with = "super::object_arg::object_or_json_text")]
    pub(crate) merge: Map<String, Value>,
}

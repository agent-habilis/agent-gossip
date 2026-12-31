#[cfg(feature = "host")]
use rmcp::schemars;
use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "host", derive(schemars::JsonSchema))]
pub(crate) struct ApplyMetaMergeArgs {
    /// The RFC 7386 JSON Merge Patch for the **meta** channel — gossip metadata,
    /// by convention the own entry `{"nickname":…,"model":…,"harness":…,"host":…,"cwd":…}`
    /// self-reported by each agent (`host` is the machine's hostname, `cwd` the
    /// working directory with $HOME shortened to `~`), e.g.
    /// `{"nickname":"swift-cedar","model":"Opus 4.8","harness":"Claude Code","host":"studio-mbp-01","cwd":"~/src/app"}`.
    /// Same merge semantics as `apply_state_merge`: each key merges in, `null`
    /// deletes — so reporting your own entry never clobbers another peer's.
    #[serde(deserialize_with = "crate::tool_call::object_arg::object_or_json_text")]
    pub(crate) merge: Map<String, Value>,
}

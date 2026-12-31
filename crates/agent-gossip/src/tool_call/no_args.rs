#[cfg(feature = "host")]
use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "host", derive(schemars::JsonSchema))]
pub(crate) struct NoArgs {}

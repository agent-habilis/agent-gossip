use crate::product::PRODUCT;

/// This product's per-user runtime base: `/tmp/agent-gossip-<uid>` by default,
/// or the absolute path set in `AGENT_GOSSIP_RUNTIME_DIR`.
#[must_use]
pub fn runtime_base() -> std::path::PathBuf {
    habilis_network::util::runtime_base(PRODUCT)
}

use std::path::PathBuf;
use std::sync::OnceLock;

use crate::product::PRODUCT;

static OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn set_override(path: PathBuf) {
    let _ = OVERRIDE.set(path);
}

pub(crate) fn override_path() -> Option<&'static PathBuf> {
    OVERRIDE.get()
}

/// This product's per-user runtime base: `/tmp/agent-gossip-<uid>` by default,
/// or the absolute path set in `AGENT_GOSSIP_RUNTIME_DIR`.
///
/// A live filesystem contract — `skills/shared/daemon-session.md` hardcodes this
/// path, and every running daemon's socket and state file sit under it — so the
/// default bytes must not change. Only `PRODUCT` feeds it unless the variable is
/// set or a hidden `--runtime-base` test override was installed at startup.
#[must_use]
pub fn runtime_base() -> PathBuf {
    OVERRIDE
        .get()
        .cloned()
        .unwrap_or_else(|| habilis_network::util::runtime_base(PRODUCT))
}

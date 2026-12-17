/// The one URL a shipped binary names. It is a permanent contract: a binary
/// cannot be updated to learn a new address, so the server keeps this path.
const VERSION_ENDPOINT: &str = "https://agent-gossip.com/api/version";

/// The endpoint the update check calls. `AGENT_GOSSIP_VERSION_ENDPOINT`
/// replaces it so the tests reach a local stub; it is not documented.
pub(super) fn version_endpoint() -> String {
    std::env::var("AGENT_GOSSIP_VERSION_ENDPOINT").unwrap_or_else(|_| VERSION_ENDPOINT.to_owned())
}

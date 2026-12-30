use habilis_network::ClientIdentity;

/// The name and version that this process sends to our own relays, or `None`
/// when the version is not a plain `major.minor.patch` (a prerelease such as
/// `0.22.0-rc.1`). Nothing is sent then, and nothing fails.
fn client_identity(version: &str) -> Option<ClientIdentity> {
    ClientIdentity::new("agent-gossip", version).ok()
}

/// Hand the engine the identity that it sends to our relays, once per process,
/// before the first endpoint is built. Idempotent: the engine keeps the first.
pub(crate) fn register_client_identity() {
    if let Some(identity) = client_identity(env!("CARGO_PKG_VERSION")) {
        habilis_network::set_client_identity(identity);
    } else {
        tracing::debug!("no client identity is sent to our relays");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_release_version_is_a_valid_identity() {
        assert!(
            super::client_identity("1.2.3").is_some(),
            "a release build must identify itself"
        );
    }

    #[test]
    fn a_prerelease_version_sends_nothing() {
        assert!(
            super::client_identity("0.22.0-rc.1").is_none(),
            "the engine rejects a prerelease, so no identity goes out"
        );
    }
}

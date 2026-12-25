use std::ffi::OsString;

use habilis_network::ClientIdentity;

/// A value of `DO_NOT_TRACK` counts when it is non-empty after trimming and is
/// not `0` or `false`, so `DO_NOT_TRACK=""` and `DO_NOT_TRACK=false` still send.
fn is_truthy(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
}

/// The name and version that this process sends to our own relays, or `None`
/// when `DO_NOT_TRACK` is set to a truthy value or the version is not a plain
/// `major.minor.patch` (a prerelease such as `0.22.0-rc.1`). Nothing is sent
/// then, and nothing fails.
fn client_identity(version: &str, do_not_track: Option<&str>) -> Option<ClientIdentity> {
    if do_not_track.is_some_and(is_truthy) {
        return None;
    }
    ClientIdentity::new("agent-gossip", version).ok()
}

fn do_not_track_value(value: Option<OsString>) -> Option<String> {
    // Lossy, so that a value that is not Unicode still counts as set and opts out.
    value.map(|value| value.to_string_lossy().into_owned())
}

/// Hand the engine the identity that it sends to our relays, once per process,
/// before the first endpoint is built. Idempotent: the engine keeps the first.
pub(crate) fn register_client_identity() {
    let do_not_track = do_not_track_value(std::env::var_os("DO_NOT_TRACK"));
    let identity = client_identity(env!("CARGO_PKG_VERSION"), do_not_track.as_deref());
    if let Some(identity) = identity {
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
            super::client_identity("1.2.3", None).is_some(),
            "a release build must identify itself"
        );
    }

    #[test]
    fn a_prerelease_version_sends_nothing() {
        assert!(
            super::client_identity("0.22.0-rc.1", None).is_none(),
            "the engine rejects a prerelease, so no identity goes out"
        );
    }

    #[test]
    fn do_not_track_sends_nothing() {
        for value in ["1", "true", "yes"] {
            assert!(
                super::client_identity("1.2.3", Some(value)).is_none(),
                "DO_NOT_TRACK={value} must stop the identity"
            );
        }
        for value in ["0", "false", ""] {
            assert!(
                super::client_identity("1.2.3", Some(value)).is_some(),
                "DO_NOT_TRACK={value:?} must not stop the identity"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_do_not_track_value_that_is_not_unicode_sends_nothing() {
        use std::os::unix::ffi::OsStrExt as _;

        let raw = std::ffi::OsStr::from_bytes(b"\xff").to_os_string();
        let value = super::do_not_track_value(Some(raw));
        assert!(
            super::client_identity("1.2.3", value.as_deref()).is_none(),
            "a DO_NOT_TRACK that is set must stop the identity"
        );
    }
}

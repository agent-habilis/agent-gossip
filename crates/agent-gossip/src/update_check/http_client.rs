use std::sync::Arc;

use reqwest::redirect::Policy;
use rustls::ClientConfig;
use rustls::crypto::ring::default_provider;

/// The client of the update check, or `None` when TLS cannot be set up.
///
/// reqwest is built here with `rustls-no-provider`, which brings no crypto
/// provider. The one handed to it is `ring`, which the graph already compiles,
/// next to the platform's certificate verifier. No process-wide default is
/// installed: the engine owns that choice.
///
/// Redirects are off: the endpoint never redirects, and following one could
/// leave agent-gossip.com.
pub(super) fn http_client(user_agent: &str) -> Option<reqwest::Client> {
    // In scope here, where the one method that needs it is called.
    use rustls_platform_verifier::BuilderVerifierExt as _;

    let provider = Arc::new(default_provider());
    let versions = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?;
    let verified = versions.with_platform_verifier().ok()?;
    let tls: ClientConfig = verified.with_no_client_auth();
    let builder = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .redirect(Policy::none())
        .user_agent(user_agent);
    builder.build().ok()
}

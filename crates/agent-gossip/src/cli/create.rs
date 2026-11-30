use anyhow::Result;
use habilis_network::protocol::{MeshConfig, MeshName};
use habilis_network::runtime::CreateParams;

use super::args::CreateOpts;
use super::run_session::run_session;

/// Create a new mesh, print its identifier, and start listening.
pub(super) async fn create(options: CreateOpts) -> Result<()> {
    // Borrow-then-move: resolve the lookups and advertise selection (which
    // borrow `opts`) before moving `opts.name`/`opts.nickname` out.
    let advertise = options.advertise_selection();
    let password = super::password_flag::resolve_password_with_stdin(
        options.password.clone(),
        options.shared.password_stdin,
    )?;
    let stdin_secret = password.as_ref().map(|secret| secret.as_str().to_owned());
    // Naming no lookup takes all three; naming any restricts to those.
    let lookups = super::args::lookup::lookups_or_public(&options.lookups.lookup);
    let mesh_parts = super::args::resolved::resolve(
        &lookups,
        options.lookups.relay_url.clone(),
        &options.transport,
    )?;
    // The verifier is baked in at setup: its salt is the seed, which is
    // minted there. The flag's presence is all `resolve` needs. Likewise the
    // issuer pubkey: `set_invite` mints the keypair at setup and bakes the
    // pubkey; the `--invite-only` flag rides `CreateParams`.
    let config = MeshConfig::new(mesh_parts.lookups, None, None, mesh_parts.transport);
    // `resolve` validates `--advertise` against the config (never a silent
    // no-op) before any setup work.
    let resolved = CreateParams::new(
        options.name.unwrap_or_else(MeshName::random),
        options.nickname,
        config,
        advertise,
    )
    .password(password)
    .invite_only(options.invite_only)
    .resolve()?;
    // Boxed: the session future carries the full `EventLoopConfig` and sits
    // just over clippy's `large_futures` budget (same reason the event loop
    // itself is boxed).
    Box::pin(run_session(
        resolved,
        options.shared,
        stdin_secret.as_deref(),
    ))
    .await
}

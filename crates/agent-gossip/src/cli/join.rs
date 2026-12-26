use anyhow::Result;
use habilis_network::protocol::{JoinTarget, Nickname};
use habilis_network::runtime::JoinParams;

use super::args::SharedServerOpts;
use super::run_session::run_session;

/// Join an existing mesh by its identifier, a domain, or a
/// supported git repo URL. The mesh's config (lookups) is decoded from
/// the id — `join` takes no lookup flags.
pub(super) async fn join(
    target: JoinTarget,
    nickname: Option<Nickname>,
    password_flag: Option<super::password_flag::PasswordFlag>,
    shared: SharedServerOpts,
) -> Result<()> {
    let mut password =
        super::password_flag::resolve_password_with_stdin(password_flag, shared.password_stdin)?;
    let stdin_secret = password.as_ref().map(|secret| secret.as_str().to_owned());
    // A protected id/invite with the flag absent is a hard error naming the
    // requirement (there is no interactive prompt).
    if password.is_none()
        && let Some(what) = super::password_flag::password_requirement(&target)
    {
        password = Some(super::password_flag::require_password(what)?);
    }
    // `join` never advertises — that is a create-time decision.
    let resolved = JoinParams::new(target, nickname, password).resolve()?;
    Box::pin(run_session(resolved, shared, stdin_secret.as_deref())).await
}

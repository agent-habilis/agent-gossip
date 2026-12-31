use habilis_network::protocol::{JoinTarget, Password};

use super::tool_error::ToolError;

/// The gossip id a join target names. An invite hides it until it is redeemed, so it is redeemed
/// before anything is started: a join that finds its member already in the room must answer that
/// room, not make a second member. An invite's password goes through a slow key derivation.
pub(crate) fn gossip_of(target: JoinTarget, password: Option<&str>) -> Result<String, ToolError> {
    if let JoinTarget::Mesh(mesh_id) = &target {
        return Ok(mesh_id.to_string());
    }
    // `JoinTarget` is `non_exhaustive`: a kind this build does not know cannot be joined.
    let JoinTarget::Invite(invite) = target else {
        return Err(ToolError::bad_argument(
            "this join target is of a kind this build cannot join".to_owned(),
        ));
    };
    let password = password.map(|password| Password::new(password.to_owned()));
    let redeemed = invite.redeem(password.as_ref());
    let mesh = redeemed.map_err(|error| ToolError::bad_argument(error.to_string()))?;
    Ok(mesh.to_string())
}

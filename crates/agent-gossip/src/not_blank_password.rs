use anyhow::{Result, bail};
use habilis_network::protocol::Password;

/// The password rule of every client: a blank secret would gate a mesh with a value that anyone can
/// guess.
pub(crate) fn not_blank_password(password: Password) -> Result<Password> {
    if password.as_str().trim().is_empty() {
        bail!("password must not be empty");
    }
    Ok(password)
}

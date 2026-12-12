use std::fs::File;

use anyhow::Result;

use super::runtime_lock;
use crate::runtime_base;

const LOCK_FILE: &str = "plug.lock";

/// Hold the lock that lets one `plug`, `plug --sync`, `unplug` or skills
/// migration run at a time, for as long as the returned file lives. Every
/// harness plugin syncs at session start, so two sessions that start together
/// would otherwise write the same plugin folders and configs at once. Blocks
/// until the other run ends.
///
/// # Errors
/// The runtime folder or the lock file cannot be made, or the lock taken.
pub(crate) fn hold() -> Result<File> {
    runtime_lock::hold(&runtime_base(), LOCK_FILE)
}

/// Like [`hold`], but `None` at once while another run holds the lock.
///
/// # Errors
/// The runtime folder or the lock file cannot be made, or the lock taken.
pub(crate) fn try_hold() -> Result<Option<File>> {
    runtime_lock::try_hold(&runtime_base(), LOCK_FILE)
}

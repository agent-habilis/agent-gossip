use std::fs::File;

use anyhow::Result;

use super::runtime_lock;
use crate::runtime_base;

/// Hold the lock that lets one `plug`, `plug --sync` or `unplug` run at a
/// time, for as long as the returned file lives. Every harness plugin syncs at
/// session start, so two sessions that start together would otherwise write
/// the same plugin folders and configs at once. Blocks until the other run
/// ends.
///
/// # Errors
/// The runtime folder or the lock file cannot be made, or the lock taken.
pub(crate) fn hold() -> Result<File> {
    runtime_lock::hold(&runtime_base(), "plug.lock")
}

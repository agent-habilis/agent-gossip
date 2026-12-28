use std::fs::File;
use std::path::Path;

use anyhow::Result;

use super::runtime_lock;
use crate::runtime_base;

const LOCK_FILE: &str = "plug.lock";

/// Hold the lock that lets one `plug`, `plug --sync` or skills
/// migration run at a time, for as long as the returned file lives. Every
/// harness plugin syncs at session start, so two sessions that start together
/// would otherwise write the same plugin folders and configs at once. Blocks
/// until the other run ends.
///
/// # Errors
/// The runtime folder or the lock file cannot be made, or the lock taken.
pub(crate) fn hold() -> Result<File> {
    hold_in(&runtime_base())
}

/// Like [`hold`], in the runtime folder `base`: a test passes a folder of its own, so that it
/// neither waits on a live session's sync nor leaves the lock file in the live runtime folder.
///
/// # Errors
/// The runtime folder or the lock file cannot be made, or the lock taken.
pub(crate) fn hold_in(base: &Path) -> Result<File> {
    runtime_lock::hold(base, LOCK_FILE)
}

/// Like [`hold`], but `None` at once while another run holds the lock.
///
/// # Errors
/// The runtime folder or the lock file cannot be made, or the lock taken.
pub(crate) fn try_hold() -> Result<Option<File>> {
    runtime_lock::try_hold(&runtime_base(), LOCK_FILE)
}

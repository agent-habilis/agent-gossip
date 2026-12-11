use std::fs::{File, OpenOptions};

use anyhow::{Context, Result};

use crate::runtime_base;

/// Hold the lock that lets one `plug`, `plug --sync` or `unplug` run at a
/// time, for as long as the returned file lives. Every harness plugin syncs at
/// session start, so two sessions that start together would otherwise write
/// the same plugin folders and configs at once. Blocks until the other run
/// ends; the kernel drops the lock when a run dies.
///
/// The file is never unlinked: removing it while another run holds it would
/// split the lock across two inodes.
///
/// # Errors
/// The runtime folder or the lock file cannot be made, or the lock taken.
pub(crate) fn hold() -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    let base = runtime_base();
    habilis_network::util::ensure_runtime_base(&base)
        .with_context(|| format!("cannot make {}", base.display()))?;
    let path = base.join("plug.lock");
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true).mode(0o600);
    let file = options
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    file.lock()
        .with_context(|| format!("cannot lock {}", path.display()))?;
    Ok(file)
}

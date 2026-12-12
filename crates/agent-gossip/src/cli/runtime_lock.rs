use std::fs::{File, OpenOptions};
use std::path::Path;

use anyhow::{Context, Result};

/// Hold the lock file `file_name` in the runtime folder `base` for as long as the returned file lives.
/// Blocks until another holder lets it go; the kernel drops the lock when a holder dies.
///
/// The file is never unlinked while it can be held: removing it while another process holds it would
/// split the lock across two inodes.
///
/// # Errors
/// The runtime folder or the lock file cannot be made, or the lock taken.
pub(crate) fn hold(base: &Path, file_name: &str) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    habilis_network::util::ensure_runtime_base(base)
        .with_context(|| format!("cannot make {}", base.display()))?;
    let path = base.join(file_name);
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true).mode(0o600);
    let file = options
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    file.lock()
        .with_context(|| format!("cannot lock {}", path.display()))?;
    Ok(file)
}

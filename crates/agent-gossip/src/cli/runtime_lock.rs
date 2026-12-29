use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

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
    let (file, path) = open(base, file_name)?;
    file.lock()
        .with_context(|| format!("cannot lock {}", path.display()))?;
    Ok(file)
}

/// Like [`hold`], but `None` at once when another process holds the lock, for
/// a caller that has something better to do than wait.
///
/// # Errors
/// The runtime folder or the lock file cannot be made, or the lock taken.
pub(crate) fn try_hold(base: &Path, file_name: &str) -> Result<Option<File>> {
    let (file, path) = open(base, file_name)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("cannot lock {}", path.display()))
        }
    }
}

fn open(base: &Path, file_name: &str) -> Result<(File, PathBuf)> {
    use std::os::unix::fs::OpenOptionsExt as _;

    habilis_network::util::ensure_runtime_base(base)
        .with_context(|| format!("cannot make {}", base.display()))?;
    let path = base.join(file_name);
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true).mode(0o600);
    let file = options
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    Ok((file, path))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    #[test]
    fn try_hold_gives_way_to_a_holder_and_takes_the_lock_once_it_goes() {
        let base =
            std::env::temp_dir().join(format!("agent-gossip-try-lock-{}", std::process::id()));
        let held = super::hold(&base, "probe.lock").expect("a fresh lock is free");
        let while_held = super::try_hold(&base, "probe.lock").expect("the lock file opens");
        drop(held);
        // A child that another test starts holds a copy of the lock file until its exec.
        let deadline = Instant::now() + Duration::from_secs(5);
        let after = loop {
            let after = super::try_hold(&base, "probe.lock").expect("the lock file opens");
            if after.is_some() || Instant::now() >= deadline {
                break after;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let _ = std::fs::remove_dir_all(&base);
        assert!(while_held.is_none(), "a held lock is not taken twice");
        assert!(after.is_some(), "a released lock is free again");
    }
}

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::Duration;

use habilis_network::util::{FileStem, mesh_runtime_dir};

use super::base_check;
use crate::runtime_base;

const ACQUIRE_RETRY_FOR: Duration = Duration::from_millis(500);
const ACQUIRE_RETRY_EVERY: Duration = Duration::from_millis(10);

/// `None` for a base that cannot be trusted: no bell is armed or taken there. A bell has only an `Option`
/// to answer with, and the refusal is reported elsewhere: by `doctor`; by `leave`, `session`
/// and `bell-check` through `discover`; and by `send` for `poll` and `a2a`.
fn lock_path(base: &Path, mesh: &str, nickname: &str) -> Option<PathBuf> {
    base_check::trusted(base).ok()?;
    let folder = mesh_runtime_dir(base, &FileStem::of_mesh(mesh));
    Some(folder.join(format!("{}.bell", FileStem::of_nickname(nickname))))
}

/// Hold the bell lock for as long as the returned file lives. `None` when a
/// duplicate bell already holds it, or the mesh dir is gone (no daemon).
///
/// An OS lock, not daemon state: the kernel drops it the instant the bell
/// dies, while a daemon-side waiter carries no identity, empties between the
/// CLI's re-issues, and outlives a killed bell until its deadline. The file
/// is never unlinked: removing it while another bell holds it would split the
/// lock across two inodes.
pub(crate) async fn acquire(mesh: &str, nickname: &str) -> Option<File> {
    acquire_in(&runtime_base(), mesh, nickname).await
}

async fn acquire_in(base: &Path, mesh: &str, nickname: &str) -> Option<File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    let mut options: OpenOptions = OpenOptions::new();
    options.create(true).truncate(false).write(true).mode(0o600);
    let file: File = options.open(lock_path(base, mesh, nickname)?).ok()?;
    // Retry to ride out a probe's momentary shared lock.
    let deadline = tokio::time::Instant::now() + ACQUIRE_RETRY_FOR;
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(TryLockError::WouldBlock) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(ACQUIRE_RETRY_EVERY).await;
            }
            Err(_) => return None,
        }
    }
}

/// A shared probe, so parallel probes (duplicate hooks, `session`) never see
/// each other as a bell.
pub(crate) fn is_armed(mesh: &str, nickname: &str) -> bool {
    is_armed_in(&runtime_base(), mesh, nickname)
}

fn is_armed_in(base: &Path, mesh: &str, nickname: &str) -> bool {
    let Some(path) = lock_path(base, mesh, nickname) else {
        return false;
    };
    let Ok(file) = File::open(path) else {
        return false;
    };
    matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock))
}

#[cfg(test)]
mod tests {
    use habilis_network::util::{FileStem, mesh_runtime_dir};

    use super::{acquire_in, is_armed_in};
    use crate::cli::base_check::fixtures::Bases;

    const MESH: &str = "bellmesh";
    const NICKNAME: &str = "ringer";

    fn mesh_folder(base: &std::path::Path) -> std::path::PathBuf {
        let folder = mesh_runtime_dir(base, &FileStem::of_mesh(MESH));
        std::fs::create_dir_all(&folder).expect("the base is writable");
        folder
    }

    #[tokio::test]
    async fn a_base_that_is_a_link_or_open_to_others_gets_no_bell_file() {
        let bases = Bases::new("bell");
        for (what, base) in [("a link", &bases.linked), ("a 0777 folder", &bases.open)] {
            let folder = mesh_folder(base);
            assert!(
                acquire_in(base, MESH, NICKNAME).await.is_none(),
                "{what}: a bell must not take a lock in a base that another user can change"
            );
            assert!(
                !folder.join(format!("{NICKNAME}.bell")).exists(),
                "{what}: nothing is created in the folder that the base leads to"
            );
            assert!(
                !is_armed_in(base, MESH, NICKNAME),
                "{what}: a probe of an untrusted base never reports a bell"
            );
        }
    }

    #[tokio::test]
    async fn a_private_base_still_arms_a_bell() {
        let bases = Bases::new("bell-private");
        mesh_folder(&bases.private);
        let held = acquire_in(&bases.private, MESH, NICKNAME).await;
        assert!(held.is_some(), "a private base of this user takes the lock");
        assert!(
            is_armed_in(&bases.private, MESH, NICKNAME),
            "a held lock is an armed bell"
        );
    }
}

use std::fs::DirBuilder;
use std::io::ErrorKind;
use std::marker::PhantomData;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::counter::COUNTER;
use crate::runtime_base::OWN;

/// The number of names that [`isolated_runtime_base`] tries before it gives up.
const MAX_TRIES: u32 = 64;

/// Make the folder with mode 0700 in one call, so no other user reaches it first. `false` says that the
/// name exists already.
fn create_new(path: &Path) -> std::io::Result<bool> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

/// A runtime base that one test owns, in place of the one that every test of the process shares.
///
/// Every daemon start and every `session` or `leave` sweeps the dead members of its runtime base. A test
/// that `SIGKILL`s a member and then asserts that its files stay would lose them to any other test that
/// starts a daemon at the same time, so such a test takes a base of its own. [`crate::runtime_base()`] and
/// [`crate::test_cmd()`] then name this folder on the test's thread, and the guard removes it. Take the
/// guard first in the test, so that it drops last.
///
/// A daemon that is still running when the guard drops can make its folder again on its next write, so a
/// test that panics with a live daemon can leave an empty folder in `/tmp`.
///
/// The guard is not `Send`: the override lives in a thread-local slot, so the guard must drop on the
/// thread that made it. Dropped elsewhere, it would clear that thread's slot, remove the folder, and leave
/// the original thread naming a deleted path.
///
/// ```compile_fail
/// fn is_send<T: Send>() {}
/// is_send::<agent_gossip_test_fixtures::IsolatedBase>();
/// ```
#[derive(Debug)]
pub struct IsolatedBase {
    path: PathBuf,
    /// Makes the guard `!Send`; a raw pointer is neither `Send` nor `Sync`.
    thread_bound: PhantomData<*const ()>,
}

impl Drop for IsolatedBase {
    fn drop(&mut self) {
        OWN.with(|slot| *slot.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Give the test on this thread a runtime base of its own until the returned guard drops.
///
/// # Panics
///
/// Panics if no free folder name exists within the tries, if the folder cannot be created or secured as
/// `0o700` owned by this user, or if the thread has an isolated base already.
#[must_use]
pub fn isolated_runtime_base() -> IsolatedBase {
    assert!(
        OWN.with(|slot| slot.borrow().is_none()),
        "one test takes one isolated runtime base"
    );
    // A name in the shared temp folder can exist already: a test process that was killed left it, and its
    // pid came back, or an other user made it first. Such a folder holds records that are not ours, so
    // each try takes the next number and only a folder that this call made is a base.
    let pid = std::process::id();
    let mut names = (0..MAX_TRIES).map(|_| {
        let number = COUNTER.fetch_add(1, Ordering::Relaxed);
        PathBuf::from(format!("/tmp/ag-rt-{pid}-{number}"))
    });
    let path = names
        .find(|path| create_new(path).expect("the temp dir is writable"))
        .expect("a free folder name exists within the tries");
    habilis_network::util::ensure_runtime_base(&path)
        .expect("the test runtime base must be private and owned by this user");
    OWN.with(|slot| *slot.borrow_mut() = Some(path.clone()));
    IsolatedBase {
        path,
        thread_bound: PhantomData,
    }
}

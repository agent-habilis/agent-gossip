use std::path::PathBuf;
use std::sync::atomic::Ordering;

use crate::counter::COUNTER;
use crate::runtime_base::OWN;

/// A runtime base that one test owns, in place of the one that every test of the process shares.
///
/// Every daemon start and every `session` or `leave` sweeps the dead members of its runtime base. A test
/// that `SIGKILL`s a member and then asserts that its files stay would lose them to any other test that
/// starts a daemon at the same time, so such a test takes a base of its own. [`crate::runtime_base`] and
/// [`crate::test_cmd`] then name this folder on the test's thread, and the guard removes it. Take the
/// guard first in the test, so that it drops last.
#[derive(Debug)]
pub struct IsolatedBase {
    path: PathBuf,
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
/// Panics if the folder cannot be created or secured as `0o700` owned by this user, or if the thread
/// has an isolated base already.
#[must_use]
pub fn isolated_runtime_base() -> IsolatedBase {
    assert!(
        OWN.with(|slot| slot.borrow().is_none()),
        "one test takes one isolated runtime base"
    );
    let number = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = PathBuf::from(format!("/tmp/ag-rt-{}-{number}", std::process::id()));
    habilis_network::util::ensure_runtime_base(&path)
        .expect("the test runtime base must be private and owned by this user");
    OWN.with(|slot| *slot.borrow_mut() = Some(path.clone()));
    IsolatedBase { path }
}

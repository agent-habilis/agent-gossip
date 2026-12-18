//! A parked bell keeps the lock file that marks it armed.

use std::fs::{File, FileTimes};
use std::time::{Duration, SystemTime};

use agent_gossip_test_fixtures as common;
use common::{Node, cli_poll, park_bell, runtime_base};

/// Older than the 3 days after which the macOS /tmp cleaner deletes a file whose
/// atime, mtime and ctime are all past it.
const STALE: Duration = Duration::from_hours(4 * 24);

/// A parked bell sets the atime of its lock file on each long-poll cycle, so the
/// cleaner never deletes the file under it. It leaves the mtime alone: only the
/// atime has to be fresh to keep the file.
#[test]
fn a_parked_bell_keeps_its_lock_file_fresh() {
    let (alice, mesh) = Node::create_flags("bell-fresh", &[("--longpoll-max-ms", "300")]);
    assert!(alice.wait_ready(&mesh), "alice socket never appeared");
    let _ = cli_poll(&mesh, &alice.nickname, None);
    let mut bell = park_bell(&mesh, &alice.nickname);

    let path = habilis_network::util::mesh_runtime_dir(&runtime_base(), &mesh)
        .join(format!("{}.bell", alice.nickname));
    let stale = SystemTime::now() - STALE;
    let lock_file: File = File::options()
        .write(true)
        .open(&path)
        .expect("the parked bell made its lock file");
    lock_file
        .set_times(FileTimes::new().set_accessed(stale).set_modified(stale))
        .expect("the test owns the lock file");

    // Several cycles of 300 ms, the floor of the CLI cycle included.
    std::thread::sleep(Duration::from_secs(3));
    let metadata = std::fs::metadata(&path).expect("the lock file is still there");
    bell.kill().expect("stop the bell");
    bell.wait().expect("reap the bell");

    let accessed_age = SystemTime::now()
        .duration_since(metadata.accessed().expect("the platform reports atime"))
        .unwrap_or_default();
    assert!(
        accessed_age < Duration::from_secs(60),
        "a parked bell refreshes the atime, but it is {accessed_age:?} old"
    );
    assert_eq!(
        metadata.modified().expect("the platform reports mtime"),
        stale,
        "the refresh leaves the mtime as the test set it"
    );
}

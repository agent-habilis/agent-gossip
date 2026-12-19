#![expect(
    missing_docs,
    reason = "an integration test crate has no public docs; the module path names it"
)]

use std::os::unix::fs::DirBuilderExt as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use agent_gossip_test_fixtures::bin;

/// A folder in a private (0700) parent of its own, under /tmp. Removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = PathBuf::from(format!("/tmp/ag-ipl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .expect("the folder is writable");
        Self { root }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A `sun_path` holds 104 bytes on macOS and 108 on Linux, so a base of 120 bytes puts every socket over it.
const LONG_BASE_LEN: usize = 120;

#[test]
fn a_runtime_dir_that_puts_the_ipc_socket_over_the_path_limit_ends_the_start() {
    let scratch = Scratch::new("long");
    let mut base = scratch.root.clone();
    while base.as_os_str().len() < LONG_BASE_LEN {
        base.push("long-folder-name");
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&base)
        .expect("the long folder is writable");
    let logs = scratch.root.join("logs");
    let mut child = Command::new(bin())
        .env("AGENT_GOSSIP_RUNTIME_DIR", &base)
        .arg("--log-dir")
        .arg(&logs)
        // No `--owner-pid`: that flag detaches the daemon, and the launcher then exits 0 at once.
        .args(["create", "--nickname", "pathlimit"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the test binary is built before the suite runs");
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().expect("the child is ours to wait for") {
            break Some(status);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if status.is_none() {
        child.kill().expect("the child is still running, so it can be killed");
    }
    let output = child.wait_with_output().expect("the child has ended");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        status.is_some_and(|status| !status.success())
            && stderr.contains(&base.display().to_string())
            && stderr.contains("limit"),
        "a socket path over the limit must end the start with a non-zero exit and a message that names the path, its length and the limit; status {status:?}, stderr {stderr:?}"
    );
}

#![expect(
    missing_docs,
    reason = "an integration test crate has no public docs; the module path names it"
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use agent_gossip_test_fixtures::bin;

fn create_private_dir(path: &Path) {
    use std::os::unix::fs::DirBuilderExt as _;

    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(path).expect("the folder is writable");
}

/// A folder in a private (0700) parent of its own, under /tmp. Removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = PathBuf::from(format!("/tmp/ag-ipl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        create_private_dir(&root);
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
    create_private_dir(&base);
    let logs = scratch.root.join("logs");
    let mut command = Command::new(bin());
    command.env("AGENT_GOSSIP_RUNTIME_DIR", &base);
    // No `--owner-pid`: that flag detaches the daemon, and the launcher then exits 0 at once.
    command.args(["--log-dir"]).arg(&logs);
    command.args(["create", "--nickname", "pathlimit"]);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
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
        child
            .kill()
            .expect("the child is still running, so it can be killed");
    }
    let output = child.wait_with_output().expect("the child has ended");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let path_text = base.display().to_string();
    let refused = status.is_some_and(|status| !status.success());
    let names_path = stderr.contains(&path_text);
    let names_limit = stderr.contains("limit");
    assert!(
        refused && names_path && names_limit,
        "a socket path over the limit must end the start with a non-zero exit and a message that names the path, its length and the limit; status {status:?}, stderr {stderr:?}"
    );
}

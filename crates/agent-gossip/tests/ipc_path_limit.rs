#![expect(
    missing_docs,
    reason = "an integration test crate has no public docs; the module path names it"
)]

use std::fs::DirBuilder;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use agent_gossip_test_fixtures::test_cmd;

/// A folder in a private (0700) parent of its own, under /tmp. Removed on drop.
struct Scratch {
    root: PathBuf,
}

/// The folder and its parents with mode 0700.
fn private_folders(path: &Path) {
    use std::os::unix::fs::DirBuilderExt as _;

    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(path).expect("the parent is writable");
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = PathBuf::from(format!("/tmp/ag-ipl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        private_folders(&root);
        Self { root }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A base of this length puts each socket path under it over the limit of each Unix.
const LONG_BASE_LEN: usize = 120;

/// The bytes of `sun_path`, minus 1 for the closing NUL.
#[cfg(target_os = "linux")]
const LIMIT: usize = 107;
#[cfg(not(target_os = "linux"))]
const LIMIT: usize = 103;

#[test]
fn a_runtime_dir_that_puts_the_ipc_socket_over_the_path_limit_ends_the_start() {
    let scratch = Scratch::new("long");
    let mut base = scratch.root.clone();
    while base.as_os_str().len() < LONG_BASE_LEN {
        base.push("long-folder-name");
    }
    private_folders(&base);
    let mut command = test_cmd();
    command
        .env("AGENT_GOSSIP_RUNTIME_DIR", &base)
        // No `--owner-pid`: that flag detaches the daemon, and the launcher then exits 0 at once.
        .args(["create", "--nickname", "pathlimit"]);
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
    assert!(
        status.is_some_and(|status| !status.success()),
        "a socket path over the limit must end the start with a non-zero exit; status {status:?}, stderr {stderr:?}"
    );

    // The path is the last thing of its sentence, under the base and named for the peer.
    let base = base.display().to_string();
    let named = stderr.find(&base).and_then(|start| {
        let path = &stderr[start..];
        let suffix = "pathlimit.ipc.sock";
        path.find(suffix).map(|end| &path[..end + suffix.len()])
    });
    let named = named.unwrap_or_else(|| panic!("the error names the socket path: {stderr:?}"));
    let report = format!(
        "IPC socket path is {} bytes, over the limit of {LIMIT} bytes",
        named.len()
    );
    assert!(
        stderr.contains(&report),
        "the error gives the length of the path and the limit, as {report:?}: {stderr:?}"
    );
}

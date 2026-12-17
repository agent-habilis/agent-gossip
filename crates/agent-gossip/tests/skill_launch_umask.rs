#![expect(
    missing_docs,
    reason = "an integration test crate has no public docs; the module path names it"
)]

use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::PathBuf;
use std::process::Command;

use agent_gossip_test_fixtures::bin;

/// A test folder in a private (0700) parent of its own, under /tmp as the fixtures do: a socket path must
/// stay under the `sun_path` limit. Removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = PathBuf::from(format!("/tmp/ag-sl-{name}-{}", std::process::id()));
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

/// The two calls of the skill's launch line, as the skill writes them: name the file, make its folder with
/// `mkdir -p`, and name the file again, which the bell and the gate lines do in parallel. Under umask 002
/// the `mkdir -p` makes a base of mode 0775.
#[test]
fn the_skill_launch_line_under_umask_002_leaves_a_base_the_next_call_accepts() {
    let scratch = Scratch::new("umask");
    let base = scratch.root.join("base");
    let mut launch = Command::new("sh");
    launch
        .arg("-c")
        .arg(
            r#"umask 002; S=$("$BIN" session-file --session-pid $PPID) && mkdir -p "${S%/*}" && "$BIN" session-file --session-pid $PPID"#,
        )
        .env("BIN", bin())
        .env("AGENT_GOSSIP_RUNTIME_DIR", &base);
    launch.env("AGENT_GOSSIP_NO_UPDATE_CHECK", "1");
    let output = launch.output().expect("sh is on PATH on every unix host");

    assert!(
        output.status.success(),
        "the second session-file must accept the base that the first step left, stderr was {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let meta = std::fs::metadata(&base).expect("the launch line made the base, or it failed above");
    let mode = meta.permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o700,
        "the base is private, not left at the umask default"
    );
}

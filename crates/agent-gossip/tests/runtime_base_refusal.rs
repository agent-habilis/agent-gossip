#![expect(
    missing_docs,
    reason = "an integration test crate has no public docs; the module path names it"
)]

use std::fs::DirBuilder;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Output;

use agent_gossip_test_fixtures::test_cmd;
use habilis_network::protocol::MeshId;
use habilis_network::util::mesh_runtime_dir;

const MESH: &str = "AbCdEf1234";

/// The folder and its parents with mode 0700.
fn private_folders(path: &Path) {
    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(path).expect("the folder is writable");
}

/// A folder that a test makes in a private (0700) parent of its own, so no other user reaches the
/// base while the test builds it. Removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        // Under /tmp, as the fixtures do: a socket path must stay under the sun_path limit.
        let root = PathBuf::from(format!("/tmp/ag-brf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        private_folders(&root);
        Self { root }
    }

    /// An own folder with the given mode.
    fn folder(&self, name: &str, mode: u32) -> PathBuf {
        let path = self.root.join(name);
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .expect("the folder is new and the parent is writable");
        // The mode is set after the create, so the umask of the test run does not narrow it.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
            .expect("the folder is owned by this user");
        path
    }

    /// A link to an own 0700 folder: the base that the engine refuses.
    fn link_to_own_folder(&self) -> PathBuf {
        let target = self.folder("link-target", 0o700);
        let link = self.root.join("link");
        symlink(&target, &link).expect("the parent is writable");
        link
    }

    /// A path that does not exist.
    fn absent(&self) -> PathBuf {
        self.root.join("absent")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn run(base: &Path, args: &[&str]) -> Output {
    test_cmd()
        .env("AGENT_GOSSIP_RUNTIME_DIR", base)
        .args(args)
        .output()
        .expect("the binary spawns")
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn json_of(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).expect("a command that succeeds prints JSON")
}

/// The refusing commands, with the key that each one reports an empty list under.
const QUERIES: [(&[&str], &str); 2] = [
    (&["session", "--session-pid", "4242"], "sessions"),
    (&["leave", "--session-pid", "4242"], "left"),
];

#[test]
fn a_refused_base_fails_the_query_and_names_the_base() {
    let scratch = Scratch::new("refused");
    let link = scratch.link_to_own_folder();
    let open = scratch.folder("open", 0o777);
    let mut failures = Vec::new();
    for (label, base) in [("a link", &link), ("a folder others can write", &open)] {
        for (args, _) in QUERIES {
            let output = run(base, args);
            let named = stderr_of(&output).contains(&base.display().to_string());
            if output.status.success() || !named {
                failures.push(format!(
                    "{} under {label}: exit {:?}, stderr {:?}",
                    args[0],
                    output.status.code(),
                    stderr_of(&output)
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "a base that the engine refuses must fail the command and name the base, not report an empty list: {failures:#?}"
    );
}

#[test]
fn an_absent_or_own_private_base_reports_an_empty_list() {
    let scratch = Scratch::new("quiet");
    let absent = scratch.absent();
    let own = scratch.folder("own", 0o700);
    let mut failures = Vec::new();
    for (label, base) in [("an absent path", &absent), ("an own 0700 folder", &own)] {
        for (args, key) in QUERIES {
            let output = run(base, args);
            let report = if output.status.success() {
                json_of(&output)
            } else {
                serde_json::Value::Null
            };
            let empty = report[key].as_array().is_some_and(Vec::is_empty);
            if !empty {
                failures.push(format!(
                    "{} under {label}: exit {:?}, stdout {:?}, stderr {:?}",
                    args[0],
                    output.status.code(),
                    String::from_utf8_lossy(&output.stdout),
                    stderr_of(&output)
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "a base with no daemon is an empty list and exit 0: {failures:#?}"
    );
}

// The 2 tests below pass on the engine alone. They exist so that a later merge that moves the pin
// back below habilis-network v0.7.1 fails here (pin drift).

#[test]
fn a_send_under_a_linked_base_fails_and_names_the_base() {
    let scratch = Scratch::new("send");
    let link = scratch.link_to_own_folder();

    let output = run(
        &link,
        &[
            "a2a",
            "msg",
            "--gossip",
            MESH,
            "--nickname",
            "swift-cedar",
            "--to",
            "calm-reef",
            "--text",
            "hello",
        ],
    );

    assert!(
        !output.status.success(),
        "a send must not reach a daemon through a linked base"
    );
    assert!(
        stderr_of(&output).contains(&link.display().to_string()),
        "the error names the base, stderr was {:?}",
        stderr_of(&output)
    );
}

/// A dead member as a killed daemon leaves it: a lock file with a record of a gone process, a stale
/// socket and a chunk folder, all under `base`. The mesh id is built, not typed: the engine parses the
/// record with a checked id, and a record with a made-up id is dropped, so no sweep would ever look at
/// the files and a test on them could not fail.
fn plant_dead_member(base: &Path) -> (PathBuf, PathBuf) {
    let mesh = MeshId::from(MESH);
    let locks = base.join("locks");
    DirBuilder::new()
        .mode(0o700)
        .create(&locks)
        .expect("the base is writable");
    let record = serde_json::json!({
        "pid": 2_000_000_000_u32,
        "start": 1,
        "mesh": mesh.as_str(),
        "nickname": "swift-cedar",
        "state_file": base.join("session.json"),
    });
    std::fs::write(locks.join("dead.lock"), format!("{record}\n")).expect("writable");
    let mesh_dir = mesh_runtime_dir(base, mesh.as_str());
    private_folders(&mesh_dir);
    let socket = mesh_dir.join("swift-cedar.ipc.sock");
    drop(UnixListener::bind(&socket).expect("the folder is writable"));
    let chunks = mesh_dir.join("swift-cedar.chunks");
    std::fs::create_dir(&chunks).expect("the folder is writable");
    (socket, chunks)
}

/// The commands that sweep the dead members of their base.
const SWEEPS: [&[&str]; 2] = [
    &["session", "--session-pid", "4242"],
    &["leave", "--session-pid", "4242"],
];

/// The files of the planted member that no longer exist, as `command path` lines.
fn files_gone_after(base: &Path, args: &[&str], planted: &(PathBuf, PathBuf)) -> Vec<String> {
    let _ = run(base, args);
    let gone = [&planted.0, &planted.1]
        .into_iter()
        .filter(|path| !path.exists());
    gone.map(|path| format!("{} removed {}", args[0], path.display()))
        .collect()
}

#[test]
fn a_linked_base_keeps_the_files_of_a_dead_member() {
    let scratch = Scratch::new("keep");
    let link = scratch.link_to_own_folder();
    let behind = scratch.root.join("link-target");
    let planted = plant_dead_member(&behind);

    let mut removed = Vec::new();
    for args in SWEEPS {
        removed.extend(files_gone_after(&link, args, &planted));
    }
    assert!(
        removed.is_empty(),
        "a refused base is not swept: the files behind a link are not ours to remove: {removed:#?}"
    );
}

// The control of the test above: the same planting under an own private base IS swept. Without it,
// a planted record that the engine drops would make the guard pass for the wrong reason.
#[test]
fn an_own_private_base_sweeps_the_files_of_a_dead_member() {
    let mut kept = Vec::new();
    for args in SWEEPS {
        let scratch = Scratch::new(&format!("sweep-{}", args[0]));
        let base = scratch.folder("own", 0o700);
        let planted = plant_dead_member(&base);
        assert!(
            planted.0.exists() && planted.1.exists(),
            "the member is planted before the command runs"
        );

        let gone = files_gone_after(&base, args, &planted);

        if gone.len() != 2 {
            kept.push(format!("{} removed only {gone:?}", args[0]));
        }
    }
    assert!(
        kept.is_empty(),
        "a dead member of a private base is swept by session and by leave, socket and chunk folder: {kept:#?}"
    );
}

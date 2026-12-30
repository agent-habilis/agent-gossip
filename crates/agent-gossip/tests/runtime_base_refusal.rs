#![expect(
    missing_docs,
    reason = "an integration test crate has no public docs; the module path names it"
)]

use std::fs::DirBuilder;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Output;

use agent_gossip::TaskState;
use agent_gossip::a2a::status_update_params;
use agent_gossip_test_fixtures::{InProcNode, MSG_TIMEOUT, task_id_of, test_cmd, warm_up};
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

/// Run `args` as the session of this test process: a session pid must name a live process.
fn run_as_session(base: &Path, args: &[&str]) -> Output {
    let pid = std::process::id().to_string();
    run(base, &[args, &["--session-pid", &pid]].concat())
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn json_of(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).expect("a command that succeeds prints JSON")
}

/// The refusing commands, with the key that each one reports an empty list under.
const QUERIES: [(&[&str], &str); 2] = [(&["session"], "sessions"), (&["leave"], "left")];

#[test]
fn a_refused_base_fails_the_query_and_names_the_base() {
    let scratch = Scratch::new("refused");
    let link = scratch.link_to_own_folder();
    let open = scratch.folder("open", 0o777);
    let mut failures = Vec::new();
    for (label, base) in [("a link", &link), ("a folder others can write", &open)] {
        for (args, _) in QUERIES {
            let output = run_as_session(base, args);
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
            let output = run_as_session(base, args);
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

/// The command that sweeps the dead members of its base without starting a daemon. A daemon start
/// sweeps too; `session` does not, since the plugins ask it every few seconds.
const SWEEPS: [&[&str]; 1] = [&["leave"]];

/// The files of the planted member that no longer exist, as `command path` lines.
fn files_gone_after(base: &Path, args: &[&str], planted: &(PathBuf, PathBuf)) -> Vec<String> {
    let _ = run_as_session(base, args);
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
        "a dead member of a private base is swept by leave, socket and chunk folder: {kept:#?}"
    );
}

/// The Stop hook's probe, with a grace of 0 so a test does not wait.
const BELL_CHECK: &[&str] = &["bell-check", "--grace-ms", "0"];

#[test]
fn bell_check_under_a_refused_base_fails_names_the_base_and_blocks_nothing() {
    let scratch = Scratch::new("bell");
    let link = scratch.link_to_own_folder();
    let open = scratch.folder("open", 0o777);
    let mut failures = Vec::new();
    for (label, base) in [("a link", &link), ("a folder others can write", &open)] {
        let output = run_as_session(base, BELL_CHECK);
        let named = stderr_of(&output).contains(&base.display().to_string());
        // A decision on stdout would stop the agent from ending its turn.
        let silent = !String::from_utf8_lossy(&output.stdout).contains("decision");
        if output.status.success() || !named || !silent {
            failures.push(format!(
                "under {label}: exit {:?}, stdout {:?}, stderr {:?}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                stderr_of(&output)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "bell-check must exit non-zero, name the base and print no decision: {failures:#?}"
    );
}

/// A blob ticket that decodes, from a worker that returns a file. `a2a fetch` decodes the ticket
/// before it looks for the session of a nickname, so the test needs a real one.
async fn a_blob_ticket() -> String {
    let mut alice = InProcNode::create("t-base-ticket").await;
    let mut bob = InProcNode::join(&alice.mesh, "t-base-ticket-bob").await;
    warm_up(&alice, &mut [&mut bob]).await;
    warm_up(&bob, &mut [&mut alice]).await;
    let response = alice
        .create_task("t-base-ticket-bob", "render the report")
        .await;
    let task_id = task_id_of(&response);
    assert!(
        bob.wait_task_message(MSG_TIMEOUT).await,
        "bob saw the brief"
    );
    let path = std::env::temp_dir().join(format!("base-refusal-ticket-{}.bin", std::process::id()));
    std::fs::write(&path, vec![0x5a_u8; 128 * 1024]).expect("the temp dir is writable");
    bob.task_artifact_file(&task_id, &path).await;
    assert!(
        alice
            .wait_task_state(TaskState::InputRequired, MSG_TIMEOUT)
            .await,
        "the initiator saw the file result"
    );
    let (artifact, _) = alice
        .tasks()
        .into_iter()
        .find(|(message, _)| {
            status_update_params::frame_task_state(message) == Some(TaskState::InputRequired)
        })
        .expect("the initiator surfaced the artifact");
    let payload: serde_json::Value = serde_json::from_str(artifact.body.as_str())
        .expect("the decrypted artifact payload is JSON");
    let url = payload["artifact"]["parts"][0]["url"]
        .as_str()
        .expect("the file part carries a url")
        .to_owned();
    std::fs::remove_file(&path).ok();
    alice.leave().await;
    bob.leave().await;
    url
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a2a_fetch_by_nickname_under_a_linked_base_names_the_base() {
    let ticket = a_blob_ticket().await;
    let scratch = Scratch::new("fetch");
    let link = scratch.link_to_own_folder();

    let output = run(
        &link,
        &["a2a", "fetch", &ticket, "--nickname", "swift-cedar"],
    );

    let stderr = stderr_of(&output);
    assert!(
        !output.status.success(),
        "a fetch by nickname must fail under a refused base"
    );
    assert!(
        stderr.contains(&link.display().to_string()),
        "the error names the base, stderr was {stderr:?}"
    );
    assert!(
        !stderr.contains("no live session"),
        "a refused base is not \"no live session\", stderr was {stderr:?}"
    );
}

/// A read of a member that no base has: it fails at once, and it starts and writes nothing.
const POLL: [&str; 5] = ["poll", "--gossip", MESH, "--nickname", "swift-cedar"];

/// Run in the scratch folder, with it as the home, so a relative value and the home of the user of
/// this machine stay apart.
fn run_with_variable(scratch: &Scratch, variable: &str, args: &[&str]) -> Output {
    let mut command = test_cmd();
    command
        .env("AGENT_GOSSIP_RUNTIME_DIR", variable)
        .env("HOME", &scratch.root)
        .current_dir(&scratch.root);
    command.args(args).output().expect("the binary spawns")
}

#[test]
fn a_relative_runtime_dir_is_refused_and_named() {
    let scratch = Scratch::new("relative");

    let output = run_with_variable(&scratch, "relative-base", &POLL);

    let stderr = stderr_of(&output);
    assert!(
        !output.status.success()
            && stderr.contains("AGENT_GOSSIP_RUNTIME_DIR")
            && stderr.contains("relative-base"),
        "the engine would use the default base for it, so the error names the variable and the \
         value: exit {:?}, stderr {stderr:?}",
        output.status.code()
    );
}

#[test]
fn a_runtime_dir_that_nothing_reads_is_not_refused() {
    let scratch = Scratch::new("unread");
    let flag = scratch.absent().display().to_string();
    let with_flag = [&["--runtime-base", &flag][..], &POLL].concat();
    let mut failures = Vec::new();
    for (label, variable, args) in [
        ("an empty value", "", &POLL[..]),
        ("a value under the flag", "relative-base", &with_flag[..]),
        ("a value for the manual", "relative-base", &["man"][..]),
    ] {
        let output = run_with_variable(&scratch, variable, args);
        let stderr = stderr_of(&output);
        if stderr.contains("AGENT_GOSSIP_RUNTIME_DIR") {
            failures.push(format!("{label}: stderr {stderr:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "only a value that names the base can be refused: {failures:#?}"
    );
}

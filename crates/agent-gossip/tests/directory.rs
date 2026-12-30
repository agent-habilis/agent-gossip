//! Live advertise → discover, end to end, over the loopback ladder.
//!
//! The directory mesh is hardcoded public in normal operation, so this
//! path can't run against the public relay in CI. The `--directory-private`
//! flag flips the directory to private (loopback ladder) and relaxes the
//! `--advertise` requires-a-reachable-lookup guard, so the whole pipeline —
//! advertiser → directory mesh → discoverer → `gossip_found`/`gossip_lost`
//! — runs hermetically. This is the regression guard for the directory
//! bootstrap fix (a discoverer never co-hosts; only the advertiser does).

use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use agent_gossip::api::{CreateConfig, MeshSession};
use agent_gossip_test_fixtures as common;
use common::{CONNECT_TIMEOUT, POLL, test_cmd, tmp_log};
use habilis_network::protocol::MeshName;
use habilis_network::util::tuning::{self, Tuning};

/// Loopback directory + fast timings so the test runs in seconds:
/// short co-host grace (advertiser becomes the directory beacon fast),
/// frequent re-ads, and a short expiry (quick `gossip_lost`).
const DIR_FLAGS: [(&str, &str); 5] = [
    ("--directory-private", ""),
    ("--beacon-cohost-grace-secs", "2"),
    ("--advertise-interval-secs", "2"),
    ("--directory-expiry-secs", "4"),
    ("--alive-timeout-secs", "5"),
];

/// First log line containing `needle`, or `None` if `timeout` elapses.
fn wait_for_line(log: &Path, needle: &str, timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let content = fs::read_to_string(log).unwrap_or_default();
        if let Some(line) = content.lines().find(|line| line.contains(needle)) {
            return Some(line.to_string());
        }
        std::thread::sleep(POLL);
    }
    None
}

fn reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// A discoverer of `directory` with its own log folder: each trace under `traces` is from its member of the
/// directory, and the advertiser is the only other member there.
fn spawn_discoverer(directory: &str, log: &Path, traces: &Path) -> common::KillOnDrop {
    let file = File::create(log).expect("the test log directory is writable");
    let stdout = file.try_clone().expect("the test log file handle is open");
    let mut command = Command::new(common::bin());
    command
        .env("AGENT_GOSSIP_RUNTIME_DIR", common::runtime_base())
        .env("RUST_LOG", "habilis_network=info")
        .arg("--log-dir")
        .arg(traces);
    command
        .args(["discover", "--directory", directory])
        .args(common::flag_args(&DIR_FLAGS));
    command
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(file));
    let child = command
        .spawn()
        .expect("the test binary is built and the OS can start a child process");
    common::KillOnDrop::new(child)
}

/// Whether a trace under `folder` holds a goodbye of another member.
fn holds_a_left(folder: &Path) -> bool {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.into_iter().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return holds_a_left(&path);
        }
        let trace = fs::read_to_string(path).unwrap_or_default();
        trace
            .lines()
            .any(|line| line.contains("dir=\"in\"") && line.contains("presence=left"))
    })
}

fn waits_for_a_left(folder: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if holds_a_left(folder) {
            return true;
        }
        std::thread::sleep(POLL);
    }
    false
}

#[test]
fn an_advertiser_that_quits_says_goodbye_to_its_directory() {
    let traces = std::env::temp_dir().join(format!("dir-quit-{}", std::process::id()));
    let adv_log = tmp_log("dir-quit-adv");
    let adv_file = File::create(&adv_log).expect("the test log directory is writable");
    let adv_stdout = adv_file
        .try_clone()
        .expect("the test log file handle is open");
    let mut advertiser_command = test_cmd();
    advertiser_command
        .args(["create", "--advertise", "dquit", "--nickname", "quitter"])
        .args(common::flag_args(&DIR_FLAGS))
        .stdout(Stdio::from(adv_stdout))
        .stderr(Stdio::from(adv_file));
    let advertiser: Child = advertiser_command
        .spawn()
        .expect("the test binary is built and the OS can start a child process");
    let advertiser = common::KillOnDrop::new(advertiser);
    let ready = wait_for_line(&adv_log, "\"event\":\"ready\"", CONNECT_TIMEOUT)
        .expect("the advertiser never became ready");
    let ready: serde_json::Value = serde_json::from_str(&ready)
        .expect("the daemon prints exactly one JSON line when it is ready");
    let listed_id = ready["gossip"]
        .as_str()
        .expect("a ready line names the gossip that the daemon made")
        .to_string();

    let disc_log = tmp_log("dir-quit-disc");
    let discoverer = spawn_discoverer("dquit", &disc_log, &traces);
    let found = wait_for_line(&disc_log, "\"event\":\"gossip_found\"", CONNECT_TIMEOUT);
    assert!(
        found.is_some_and(|line| line.contains(&listed_id)),
        "discoverer never reported gossip_found for {listed_id}"
    );

    let left = test_cmd().args(["leave", &listed_id]).output();
    let left = left.expect("the test binary is built and the OS can start a child process");
    assert!(
        left.status.success(),
        "leave failed: {}",
        String::from_utf8_lossy(&left.stderr)
    );
    let said_goodbye = waits_for_a_left(&traces, Duration::from_secs(10));
    let trace = common::trace_log(&listed_id, "quitter");
    drop(advertiser);
    drop(discoverer);
    let _ = fs::remove_dir_all(&traces);
    let _ = fs::remove_file(&adv_log);
    let _ = fs::remove_file(&disc_log);
    assert!(
        said_goodbye,
        "a run that ends is a member of no mesh, so each one must hear from it"
    );
    assert!(
        !trace.contains("without calling"),
        "the daemon dropped an endpoint that it did not close"
    );
}

/// A library session that leaves an advertised mesh says goodbye to its directory. The switch that lets a
/// loopback mesh advertise is set once for this test process; each other test of this file runs its sessions in
/// processes of their own.
#[tokio::test(flavor = "multi_thread")]
async fn a_leave_of_an_advertised_session_says_goodbye_to_its_directory() {
    let mut settings = Tuning::DEFAULTS;
    settings.directory_private = true;
    settings.advertise_interval = Duration::from_secs(2);
    tuning::init(settings);
    let directory_name = format!("dlib{}", std::process::id());
    let traces = std::env::temp_dir().join(format!("dir-library-{}", std::process::id()));
    let disc_log = tmp_log("dir-library-disc");
    let discoverer = spawn_discoverer(&directory_name, &disc_log, &traces);
    let base = std::env::temp_dir().join(format!("agp-lib-{}", std::process::id()));
    DirBuilder::new()
        .mode(0o700)
        .create(&base)
        .expect("the temp dir is writable");
    let name = MeshName::try_new("library").expect("valid name");
    let directory = MeshName::try_new(&directory_name).expect("valid name");
    let config = CreateConfig::new(name).with_advertise(true);
    let config = config.with_directory(Some(directory));
    let session = MeshSession::create_in(config, base.clone())
        .await
        .expect("a private directory lets a loopback mesh advertise");

    let listed_id = session.mesh_id().as_str().to_string();
    let found = wait_for_line(&disc_log, "\"event\":\"gossip_found\"", CONNECT_TIMEOUT);
    assert!(
        found.is_some_and(|line| line.contains(&listed_id)),
        "discoverer never reported gossip_found for {listed_id}"
    );
    session.leave().await.expect("the advertised mesh leaves");
    let said_goodbye = waits_for_a_left(&traces, Duration::from_secs(10));
    drop(discoverer);
    let _ = fs::remove_dir_all(&traces);
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_file(&disc_log);
    assert!(
        said_goodbye,
        "a member that left must not stay in the roster of the others"
    );
}

#[test]
fn directory_advertise_then_discover() {
    // Advertiser: a private mesh that lists itself in directory `dtest`.
    let adv_log = tmp_log("dir-adv");
    let adv_file = File::create(&adv_log).expect("the test log directory is writable");
    let advertiser_stdout = adv_file
        .try_clone()
        .expect("the test log file handle is open");
    let mut advertiser_command = test_cmd();
    advertiser_command
        .args(["create", "--advertise", "dtest", "--nickname", "adv"])
        .args(common::flag_args(&DIR_FLAGS))
        .stdout(Stdio::from(advertiser_stdout))
        .stderr(Stdio::from(adv_file));
    let mut advertiser: Child = advertiser_command
        .spawn()
        .expect("the test binary is built and the OS can start a child process");

    // Pull the advertised mesh id out of the advertiser's `ready` event.
    let ready = wait_for_line(&adv_log, "\"event\":\"ready\"", CONNECT_TIMEOUT);
    let Some(ready) = ready else {
        reap(&mut advertiser);
        panic!(
            "advertiser never became ready\nlog:\n{}",
            fs::read_to_string(&adv_log).unwrap_or_default()
        );
    };
    let ready: serde_json::Value = serde_json::from_str(&ready)
        .expect("the daemon prints exactly one JSON line when it is ready");
    let listed_id = ready["gossip"].as_str().expect("mesh id").to_string();

    // Discoverer: browse `dtest` and stream directory events.
    let disc_log = tmp_log("dir-disc");
    let disc_file = File::create(&disc_log).expect("the test log directory is writable");
    let discoverer_stdout = disc_file
        .try_clone()
        .expect("the test log file handle is open");
    let mut discoverer_command = test_cmd();
    discoverer_command
        .args(["discover", "--directory", "dtest"])
        .args(common::flag_args(&DIR_FLAGS))
        .stdout(Stdio::from(discoverer_stdout))
        .stderr(Stdio::from(disc_file));
    let mut discoverer: Child = discoverer_command
        .spawn()
        .expect("the test binary is built and the OS can start a child process");

    // The advertised mesh should surface as `gossip_found`.
    let found = wait_for_line(&disc_log, "\"event\":\"gossip_found\"", CONNECT_TIMEOUT);
    let found_ok = found
        .as_deref()
        .is_some_and(|line| line.contains(&listed_id));
    if !found_ok {
        let adv = fs::read_to_string(&adv_log).unwrap_or_default();
        let disc = fs::read_to_string(&disc_log).unwrap_or_default();
        reap(&mut advertiser);
        reap(&mut discoverer);
        panic!(
            "discoverer never reported gossip_found for {listed_id}\nadv:\n{adv}\ndisc:\n{disc}"
        );
    }

    // Advertiser exits → ads stop → the listing ages out → `gossip_lost`.
    reap(&mut advertiser);
    let lost = wait_for_line(
        &disc_log,
        "\"event\":\"gossip_lost\"",
        Duration::from_secs(30),
    );
    let lost_ok = lost
        .as_deref()
        .is_some_and(|line| line.contains(&listed_id));

    let disc = fs::read_to_string(&disc_log).unwrap_or_default();
    reap(&mut discoverer);
    let _ = fs::remove_file(&adv_log);
    let _ = fs::remove_file(&disc_log);

    assert!(
        lost_ok,
        "discoverer never reported gossip_lost for {listed_id}\ndisc:\n{disc}"
    );
}

/// A running `discover` must exit on a plain **SIGTERM** (`kill <pid>`),
/// not only on SIGINT. The api directory session registers its own
/// SIGTERM handler (suppressing the OS default-terminate), so `discover`'s
/// own loop has to break on SIGTERM too — otherwise `kill` hangs it.
/// Regression for that hang.
#[test]
fn discover_stops_on_sigterm() {
    // Advertiser so the discoverer fully comes up (and thus has the api
    // session — and its SIGTERM handler — running) before we signal it.
    let adv_log = tmp_log("term-adv");
    let adv_file = File::create(&adv_log).expect("the test log directory is writable");
    let advertiser_stdout = adv_file
        .try_clone()
        .expect("the test log file handle is open");
    let mut advertiser_command = test_cmd();
    advertiser_command
        .args([
            "create",
            "--advertise",
            // Own directory so this runs in parallel with
            // `directory_advertise_then_discover` (a shared private
            // directory derives the same loopback ports → contention).
            "stoptest",
            "--nickname",
            "adv",
        ])
        .args(common::flag_args(&DIR_FLAGS))
        .stdout(Stdio::from(advertiser_stdout))
        .stderr(Stdio::from(adv_file));
    let mut advertiser: Child = advertiser_command
        .spawn()
        .expect("the test binary is built and the OS can start a child process");
    if wait_for_line(&adv_log, "\"event\":\"ready\"", CONNECT_TIMEOUT).is_none() {
        reap(&mut advertiser);
        panic!("advertiser never became ready");
    }

    let disc_log = tmp_log("term-disc");
    let disc_file = File::create(&disc_log).expect("the test log directory is writable");
    let discoverer_stdout = disc_file
        .try_clone()
        .expect("the test log file handle is open");
    let mut discoverer_command = test_cmd();
    discoverer_command
        .args(["discover", "--directory", "stoptest"])
        .args(common::flag_args(&DIR_FLAGS))
        .stdout(Stdio::from(discoverer_stdout))
        .stderr(Stdio::from(disc_file));
    let mut discoverer: Child = discoverer_command
        .spawn()
        .expect("the test binary is built and the OS can start a child process");

    // Proven fully up once it surfaces the advertised mesh.
    let up = wait_for_line(&disc_log, "\"event\":\"gossip_found\"", CONNECT_TIMEOUT).is_some();
    reap(&mut advertiser);
    if !up {
        reap(&mut discoverer);
        panic!(
            "discoverer never surfaced a mesh\ndisc:\n{}",
            fs::read_to_string(&disc_log).unwrap_or_default()
        );
    }

    // Plain SIGTERM — the conventional stop. (std `Child` has no SIGTERM.)
    let _ = Command::new("kill")
        .arg(discoverer.id().to_string())
        .status();

    // Must exit promptly, not hang.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut exited = false;
    while Instant::now() < deadline {
        if discoverer
            .try_wait()
            .expect("polling a child we own and have not reaped cannot hit an OS error")
            .is_some()
        {
            exited = true;
            break;
        }
        std::thread::sleep(POLL);
    }
    // Always reap (harmless if it already exited) — guarantees `wait`.
    reap(&mut discoverer);
    let _ = fs::remove_file(&adv_log);
    let _ = fs::remove_file(&disc_log);

    assert!(
        exited,
        "discover did not exit within 5s of SIGTERM (hang regressed)"
    );
}

/// `discover --window-secs N` still streams events but exits 0 on its own
/// once the window closes — no signal, no external kill.
#[test]
fn discover_window_exits_on_its_own() {
    let adv_log = tmp_log("win-adv");
    let adv_file = File::create(&adv_log).expect("the test log directory is writable");
    let advertiser_stdout = adv_file
        .try_clone()
        .expect("the test log file handle is open");
    let mut advertiser_command = test_cmd();
    advertiser_command
        .args([
            "create",
            "--advertise",
            // Own directory so this runs in parallel with the other
            // directory tests (a shared private directory derives the
            // same loopback ports → contention).
            "wintest",
            "--nickname",
            "adv",
        ])
        .args(common::flag_args(&DIR_FLAGS))
        .stdout(Stdio::from(advertiser_stdout))
        .stderr(Stdio::from(adv_file));
    let mut advertiser: Child = advertiser_command
        .spawn()
        .expect("the test binary is built and the OS can start a child process");
    let ready = wait_for_line(&adv_log, "\"event\":\"ready\"", CONNECT_TIMEOUT);
    let Some(ready) = ready else {
        reap(&mut advertiser);
        panic!("advertiser never became ready");
    };
    let ready: serde_json::Value = serde_json::from_str(&ready)
        .expect("the daemon prints exactly one JSON line when it is ready");
    let listed_id = ready["gossip"].as_str().expect("mesh id").to_string();

    // Window wide enough for directory join + one 2s ad cycle even when the
    // sibling directory tests run in parallel (contended loopback ladder).
    let disc_log = tmp_log("win-disc");
    let disc_file = File::create(&disc_log).expect("the test log directory is writable");
    let discoverer_stdout = disc_file
        .try_clone()
        .expect("the test log file handle is open");
    let mut discoverer_command = test_cmd();
    discoverer_command
        .args(["discover", "--directory", "wintest", "--window-secs", "30"])
        .args(common::flag_args(&DIR_FLAGS))
        .stdout(Stdio::from(discoverer_stdout))
        .stderr(Stdio::from(disc_file));
    let mut discoverer: Child = discoverer_command
        .spawn()
        .expect("the test binary is built and the OS can start a child process");

    // The bounded run must still surface the advertised mesh.
    let found = wait_for_line(&disc_log, "\"event\":\"gossip_found\"", CONNECT_TIMEOUT);
    let found_ok = found
        .as_deref()
        .is_some_and(|line| line.contains(&listed_id));
    if !found_ok {
        let disc = fs::read_to_string(&disc_log).unwrap_or_default();
        reap(&mut advertiser);
        reap(&mut discoverer);
        panic!("windowed discover never reported gossip_found for {listed_id}\ndisc:\n{disc}");
    }

    // The window clock starts when the directory session comes up, which is
    // strictly before the found line can appear — so anchoring at the found
    // guarantees the exit lands within one window (30s) + grace, no matter
    // how slow the contended bootstrap was.
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut status = None;
    while Instant::now() < deadline {
        if let Some(exit) = discoverer
            .try_wait()
            .expect("polling a child we own and have not reaped cannot hit an OS error")
        {
            status = Some(exit);
            break;
        }
        std::thread::sleep(POLL);
    }
    reap(&mut advertiser);
    // Always reap (harmless if it already exited) — guarantees `wait`.
    reap(&mut discoverer);
    let _ = fs::remove_file(&adv_log);
    let _ = fs::remove_file(&disc_log);

    let Some(status) = status else {
        panic!("discover did not exit on its own after the 30s window");
    };
    assert!(status.success(), "windowed discover exited with {status}");
}

/// A daemon that a newer run of its member replaced is no member of its mesh, so it lists the mesh no more.
#[test]
fn a_replaced_advertiser_lists_its_mesh_no_more() {
    let dir = std::env::temp_dir().join(format!("dir-replaced-{}", std::process::id()));
    let [first_state, second_state] =
        ["first", "second"].map(|name| dir.join(name).join("node.json"));
    for state in [&first_state, &second_state] {
        fs::create_dir_all(state.parent().expect("the state file has a folder"))
            .expect("the test temp dir is writable");
    }
    // A short path: the control socket of the second daemon lives under it.
    let other_base = std::path::PathBuf::from(format!("/tmp/ag-ad-{}", std::process::id()));
    habilis_network::util::ensure_runtime_base(&other_base).expect("a private runtime base");

    let adv_log = tmp_log("dir-replaced-adv");
    let adv_file = File::create(&adv_log).expect("the test log directory is writable");
    let adv_stdout = adv_file
        .try_clone()
        .expect("the test log file handle is open");
    let mut advertiser_command = test_cmd();
    advertiser_command
        .args(["create", "--advertise", "dreplaced", "--nickname", "adv"])
        .args(common::flag_args(&DIR_FLAGS));
    advertiser_command
        .arg("--state-file")
        .arg(&first_state)
        .stdout(Stdio::from(adv_stdout))
        .stderr(Stdio::from(adv_file));
    let advertiser: Child = advertiser_command
        .spawn()
        .expect("the test binary is built and the OS can start a child process");
    let advertiser = common::KillOnDrop::new(advertiser);
    let ready = wait_for_line(&adv_log, "\"event\":\"ready\"", CONNECT_TIMEOUT)
        .expect("the advertiser never became ready");
    let ready: serde_json::Value = serde_json::from_str(&ready)
        .expect("the daemon prints exactly one JSON line when it is ready");
    let listed_id = ready["gossip"]
        .as_str()
        .expect("a ready line names the gossip that the daemon made")
        .to_string();

    let traces = dir.join("discoverer");
    let disc_log = tmp_log("dir-replaced-disc");
    let discoverer = spawn_discoverer("dreplaced", &disc_log, &traces);
    assert!(
        wait_for_line(&disc_log, "\"event\":\"gossip_found\"", CONNECT_TIMEOUT)
            .is_some_and(|line| line.contains(&listed_id)),
        "discoverer never reported gossip_found for {listed_id}"
    );

    for extension in ["key", "run"] {
        fs::copy(
            first_state.with_extension(extension),
            second_state.with_extension(extension),
        )
        .expect("the first daemon wrote both files before it was ready");
    }
    let agent = Command::new("sleep").arg("600").spawn();
    let agent =
        common::KillOnDrop::new(agent.expect("a long sleep stands in for an agent process"));
    let agent_pid = agent.id().to_string();
    let mut join_command = test_cmd();
    join_command
        .env("AGENT_GOSSIP_RUNTIME_DIR", &other_base)
        .args(["join", &listed_id, "--nickname", "adv", "--detach"]);
    join_command
        .args(["--session-pid", &agent_pid, "--state-file"])
        .arg(&second_state);
    let joined = join_command
        .output()
        .expect("the test binary is built and the OS can start a child process");
    assert!(
        joined.status.success(),
        "the second daemon did not start: {}",
        String::from_utf8_lossy(&joined.stderr)
    );
    assert!(
        wait_for_line(&adv_log, "\"event\":\"superseded\"", CONNECT_TIMEOUT).is_some(),
        "the advertiser was never replaced"
    );

    // The second daemon lists nothing: only the replaced one could keep the listing.
    let lost = wait_for_line(
        &disc_log,
        "\"event\":\"gossip_lost\"",
        Duration::from_secs(30),
    );
    let said_goodbye = waits_for_a_left(&traces, Duration::from_secs(10));
    let disc = fs::read_to_string(&disc_log).unwrap_or_default();
    let trace = common::trace_log(&listed_id, "adv");
    drop(advertiser);
    drop(discoverer);
    drop(agent);
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&other_base);
    let _ = fs::remove_file(&adv_log);
    let _ = fs::remove_file(&disc_log);
    assert!(
        lost.is_some_and(|line| line.contains(&listed_id)),
        "the replaced daemon still lists its mesh\ndisc:\n{disc}"
    );
    assert!(
        said_goodbye,
        "the directory got no goodbye of the replaced daemon"
    );
    assert!(
        !trace.contains("without calling"),
        "the replaced daemon dropped an endpoint that it did not close"
    );
}

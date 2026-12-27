#![expect(
    missing_docs,
    reason = "an integration test crate has no public docs; the module path names it"
)]

use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
use std::{env, process, thread};

use agent_gossip_test_fixtures::InProcNode;

/// The test binary runs a case again, in a process of its own, when this variable names it.
const CASE: &str = "AGENT_GOSSIP_TEST_SESSION_SIGNALS_CASE";

/// SIGTERM, as the status of a process that it ended reports it.
const SIGTERM: i32 = 15;

fn signal_self() {
    let sent: ExitStatus = Command::new("kill")
        .args(["-TERM", &process::id().to_string()])
        .status()
        .expect("kill can be run");
    assert!(sent.success(), "kill could not signal this process");
}

/// The child: a session that runs, or one that left, then a SIGTERM to its own process.
fn run_child(left: bool) {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.worker_threads(2).enable_all();
    let runtime: tokio::runtime::Runtime = builder
        .build()
        .expect("a child with 2 worker threads can start a runtime");
    runtime.block_on(async {
        let node = InProcNode::create("session-signals").await;
        if left {
            node.session
                .leave()
                .await
                .expect("a session whose loop runs ends within the leave bound");
            println!("REACHED");
            signal_self();
        } else {
            assert!(
                node.session.peers().await.is_ok(),
                "the loop of the session runs"
            );
            // The default action ends the child with no unwind, so the parent removes the base.
            println!("BASE {}", node.session.base().display());
            println!("REACHED");
            signal_self();
            // The session stays: its loop runs when the signal comes.
            tokio::time::sleep(Duration::from_secs(2)).await;
            println!("SURVIVED");
        }
    });
    thread::sleep(Duration::from_secs(2));
    println!("SURVIVED");
}

/// Run the case in a child, or be that child. A session registers no signal handler, so SIGTERM
/// keeps its default action while it runs and after it left. A child, because the default action
/// ends the process: a child that prints `SURVIVED` caught the signal and dropped it.
fn check(name: &str, left: bool) {
    // For `read_to_string` on the pipe of the child.
    use std::io::Read as _;
    // For `ExitStatus::signal`, the signal that ended the child.
    use std::os::unix::process::ExitStatusExt as _;
    if env::var(CASE).as_deref() == Ok(name) {
        run_child(left);
        return;
    }
    let mut command = Command::new(env::current_exe().expect("the test binary"));
    command
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CASE, name)
        .stdout(Stdio::piped());
    let mut child = command.spawn().expect("run the test binary");
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().expect("the child can be polled") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the child of {name} did not end within 60 s");
        }
        thread::sleep(Duration::from_millis(50));
    };
    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_string(&mut stdout)
            .expect("the output of the child can be read");
    }
    // libtest can print the name of the test on the same line, before the path.
    if let Some(base) = stdout
        .lines()
        .find_map(|line| line.split_once("BASE ").map(|(_, base)| base))
    {
        drop(std::fs::remove_dir_all(base));
    }
    assert!(
        stdout.contains("REACHED"),
        "the child of {name} did not reach its end state (child {status}): {stdout}"
    );
    assert_eq!(
        status.signal(),
        Some(SIGTERM),
        "{name}: SIGTERM must take its default action and end the process (child {status}): {stdout}"
    );
}

#[test]
fn sigterm_ends_the_process_while_a_session_runs() {
    check("sigterm_ends_the_process_while_a_session_runs", false);
}

#[test]
fn sigterm_ends_the_process_after_a_session_left() {
    check("sigterm_ends_the_process_after_a_session_left", true);
}

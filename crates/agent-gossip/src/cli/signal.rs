//! Signal helpers for the foreground streaming commands (`discover`,
//! `a2a discover`). A directory session registers no signal handler, so a
//! streaming loop listens for SIGINT/SIGTERM itself: it leaves the mesh on
//! them, where the default action would end the process without the leave.

use std::future::Future;

use tokio::signal::unix::{Signal, SignalKind, signal};

/// Resolves on SIGINT (ctrl-c) or SIGTERM — the signals a supervisor or an
/// agent uses to stop a foreground stream.
pub(super) async fn interrupted(sigterm: &mut Signal) -> SignalKind {
    tokio::select! {
        _ = tokio::signal::ctrl_c() => SignalKind::interrupt(),
        _ = sigterm.recv() => SignalKind::terminate(),
    }
}

/// Runs `leave` to its end. A signal in that time ends the process at once, with the status that a
/// shell gives for it: the handlers of `tokio` keep the default action off.
pub(super) async fn leave_or_exit(leave: impl Future, sigterm: &mut Signal) {
    tokio::select! {
        // The handlers are in place before the leave does its first step.
        biased;
        kind = interrupted(sigterm) => std::process::exit(128 + kind.as_raw_value()),
        _ = leave => {}
    }
}

/// A SIGTERM stream (the project is Unix-only). Held across a loop and polled
/// via [`interrupted`].
pub(super) fn sigterm_stream() -> Signal {
    signal(SignalKind::terminate()).expect("register SIGTERM handler")
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use tokio::signal::unix::{SignalKind, signal};

    use super::{interrupted, leave_or_exit, sigterm_stream};

    const CHILD: &str = "AGENT_GOSSIP_SIGNAL_CHILD";

    /// The process that the test below signals: it takes 1 signal, then it leaves and never ends.
    #[tokio::test]
    async fn a_leave_that_hangs() {
        if std::env::var_os(CHILD).is_none() {
            return;
        }
        let mut sigterm = sigterm_stream();
        // Installs the SIGINT handler before the parent reads "ready".
        let _sigint = signal(SignalKind::interrupt()).expect("register SIGINT handler");
        println!("\nready");
        interrupted(&mut sigterm).await;
        let leave = async {
            println!("leaving");
            std::future::pending::<()>().await;
        };
        leave_or_exit(leave, &mut sigterm).await;
    }

    #[test]
    fn a_second_signal_ends_a_leave_that_hangs() {
        let module = module_path!()
            .split_once("::")
            .expect("a module path starts with the crate name")
            .1;
        let mut ends = Vec::new();
        for kind in ["-INT", "-TERM"] {
            let mut command = Command::new(std::env::current_exe().expect("a test has a binary"));
            command
                .args([
                    &format!("{module}::a_leave_that_hangs"),
                    "--exact",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .stdout(Stdio::piped());
            let mut child = command.spawn().expect("the test binary can start itself");
            let pid = child.id().to_string();
            let mut lines = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
            for marker in ["ready", "leaving"] {
                assert!(
                    lines.any(|line| line.expect("the pipe holds text") == marker),
                    "the child ended before it printed {marker}"
                );
                Command::new("kill")
                    .args([kind, &pid])
                    .status()
                    .expect("kill is on each Unix");
            }
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut status = None;
            while status.is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
                status = child.try_wait().expect("the child is ours");
            }
            let _ = child.kill();
            let _ = child.wait();
            ends.push(status.and_then(|status| status.code()));
        }

        assert_eq!(
            ends,
            [Some(130), Some(143)],
            "the status a shell gives for SIGINT and for SIGTERM"
        );
    }
}

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use habilis_network::util::tuning;
use tokio::time::Instant;

use super::args::SharedServerOpts;
use super::print_ready_identity::print_ready_identity;
use super::{ready_state_file, session};
use crate::emission;

/// The folder under the runtime base for the stderr of a daemon while its launcher waits. The file is
/// the launch's own: it holds the reason of a failed start, and the launcher removes it once the daemon
/// serves.
const LAUNCH_DIR: &str = "launches";

/// How long the launcher waits for the daemon to serve. A start reaches its lookups and binds its
/// endpoint in a few seconds; past this the launch reports a failure instead of hanging its caller.
const READY_TIMEOUT: Duration = Duration::from_secs(30);

/// How often the launcher looks for the daemon's record and checks whether the daemon ended.
const CHECK_EVERY: Duration = Duration::from_millis(100);

/// With `--detach`, start this command again as a daemon in its own session, wait until it serves,
/// print its identity, and exit. The caller runs it after every argument is resolved, so an argument
/// error exits from the launcher, and before the mesh is set up. The daemon itself only takes its
/// own session and goes on.
pub(super) async fn detach_if_asked(
    shared: &SharedServerOpts,
    stdin_secret: Option<&str>,
) -> Result<()> {
    if shared.launcher_pid.is_some() {
        // Claude Code walks processes by session id, so a process group alone is not enough. Failing
        // here means a session is already led, which is fine.
        let _ = rustix::process::setsid();
        return Ok(());
    }
    if !shared.detach {
        return Ok(());
    }
    let base = crate::ensure_runtime_base().context("prepare the runtime folder")?;
    let (stderr_file, stderr) = launch_stderr_file(&base)?;
    let launched = launch(shared, stdin_secret, &stderr_file, stderr).await;
    let _ = std::fs::remove_file(&stderr_file);
    print_ready_identity(&launched?);
    std::process::exit(0)
}

async fn launch(
    shared: &SharedServerOpts,
    stdin_secret: Option<&str>,
    stderr_file: &Path,
    stderr: std::fs::File,
) -> Result<ready_state_file::ReadyStateFile> {
    let deadline = Instant::now() + READY_TIMEOUT;
    let child = spawn_daemon(shared, stdin_secret, stderr)?;
    serve_or_end(child, stderr_file, deadline).await
}

async fn serve_or_end(
    mut child: std::process::Child,
    stderr_file: &Path,
    deadline: Instant,
) -> Result<ready_state_file::ReadyStateFile> {
    let served = serves(&mut child, stderr_file, deadline).await;
    if served.is_err() {
        // A dropped `Child` keeps its process running, and a daemon that serves after its launcher
        // reported a failure has no caller that knows it.
        let _ = child.kill();
        let _ = child.wait();
    }
    served
}

async fn serves(
    child: &mut std::process::Child,
    stderr_file: &Path,
    deadline: Instant,
) -> Result<ready_state_file::ReadyStateFile> {
    // The daemon writes its state file where it would in the foreground, beside its member key, so a
    // relaunch with the same nickname is the same member. Its record in the registry names the file.
    use std::io::Write as _;

    let mut deadline = deadline;
    let mut limit = READY_TIMEOUT;
    let mut waits = false;
    let state_file = loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(failed_start(stderr_file, status));
        }
        if !waits && let Some(line) = wait_line_of(stderr_file) {
            waits = true;
            drop(writeln!(std::io::stderr(), "{line}"));
            // The wait for the earlier daemon does not take from the time to start.
            deadline += tuning::earlier_run_wait();
            limit += tuning::earlier_run_wait();
        }
        if let Some(path) = session::state_file_of_pid(child.id()) {
            break path;
        }
        if Instant::now() >= deadline {
            anyhow::bail!("the daemon did not start within {} s", limit.as_secs());
        }
        tokio::time::sleep(CHECK_EVERY).await;
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    tokio::select! {
        ready = ready_state_file::wait_for_ready(
            &state_file,
            ready_state_file::Writer::Pid(child.id()),
            remaining.as_secs().max(1),
        ) => ready,
        status = ended(child) => Err(failed_start(stderr_file, status)),
    }
}

/// The stderr of a failed start can name the user's paths or secrets, so it lives in the private
/// runtime base, in a file that is new and only the user reads.
fn launch_stderr_file(base: &Path) -> Result<(PathBuf, std::fs::File)> {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};

    let folder = base.join(LAUNCH_DIR);
    match std::fs::DirBuilder::new().mode(0o700).create(&folder) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("create the launch folder {}", folder.display()));
        }
    }
    let path = folder.join(format!("{}.stderr", uuid::Uuid::new_v4().simple()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let file = options
        .open(&path)
        .with_context(|| format!("create {}", path.display()))?;
    Ok((path, file))
}

fn spawn_daemon(
    shared: &SharedServerOpts,
    stdin_secret: Option<&str>,
    stderr: std::fs::File,
) -> Result<std::process::Child> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.args(daemon_args(std::env::args_os().skip(1), std::process::id()));
    let pipe_secret = shared.password_stdin && stdin_secret.is_some();
    command.stdin(if pipe_secret {
        std::process::Stdio::piped()
    } else {
        std::process::Stdio::null()
    });
    // The event stream carries message bodies and has no reader once the launcher exits. Errors go
    // to a file of this launch only, so a failed start can say why; the daemon logs to its log file.
    command.stdout(std::process::Stdio::null()).stderr(stderr);
    let mut child = command
        .spawn()
        .map_err(|error| anyhow::anyhow!("failed to start the detached daemon: {error}"))?;
    if pipe_secret
        && let Some(secret) = stdin_secret
        && let Some(mut stdin) = child.stdin.take()
    {
        use std::io::Write as _;
        let framed = super::password_flag::stdin_frame(secret);
        stdin.write_all(framed.as_bytes()).map_err(|error| {
            anyhow::anyhow!("failed to pass password to detached daemon: {error}")
        })?;
    }
    Ok(child)
}

/// The daemon gets the launcher's arguments, with its own side of the start in place of `--detach`. The
/// values after `--` are positional, so they are copied as they are, and the flag goes before them.
fn daemon_args(
    launcher_args: impl Iterator<Item = std::ffi::OsString>,
    launcher_pid: u32,
) -> Vec<std::ffi::OsString> {
    let mut options: Vec<std::ffi::OsString> = Vec::new();
    let mut positional: Vec<std::ffi::OsString> = Vec::new();
    for arg in launcher_args {
        if !positional.is_empty() || arg == "--" {
            positional.push(arg);
        } else if arg != "--detach" {
            options.push(arg);
        }
    }
    options.push("--launcher-pid".into());
    options.push(launcher_pid.to_string().into());
    options.extend(positional);
    options
}

/// The line of a daemon that waits for an earlier one, when it wrote it.
fn wait_line_of(stderr_file: &Path) -> Option<String> {
    let written = std::fs::read_to_string(stderr_file).ok()?;
    written
        .lines()
        .find(|line| emission::is_wait_line(line))
        .map(str::to_owned)
}

/// The error of a daemon that ended before it served: what it wrote on stderr, or its exit status.
fn failed_start(stderr_file: &Path, status: std::process::ExitStatus) -> anyhow::Error {
    let written = std::fs::read_to_string(stderr_file).unwrap_or_default();
    // The launcher forwarded the wait line when it came, so the reason does not repeat it.
    let said: Vec<&str> = written
        .lines()
        .filter(|line| !emission::is_wait_line(line))
        .collect();
    let reason = said.join("\n");
    let reason = reason.trim();
    if reason.is_empty() {
        anyhow::anyhow!("the daemon exited ({status}) before it was ready")
    } else {
        anyhow::anyhow!("the daemon ended before it was ready: {reason}")
    }
}

/// Resolve when the daemon process ends, with its exit status.
async fn ended(child: &mut std::process::Child) -> std::process::ExitStatus {
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return status;
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs::DirBuilder;
    use std::os::unix::fs::DirBuilderExt as _;
    use std::process::Command;
    use std::time::Duration;

    use habilis_network::embed::HeldByEarlierRun;
    use habilis_network::util::process_start::ProcessStart;
    use habilis_network::util::{process, tuning};
    use tokio::time::Instant;

    /// The caller gets a failure and no identity, so a daemon that starts later serves nobody.
    #[tokio::test]
    async fn a_start_that_fails_ends_the_daemon() {
        let stderr_file =
            std::env::temp_dir().join(format!("detach-{}.stderr", std::process::id()));
        let child = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep is on PATH on every unix host");
        let pid = child.id();

        let started = super::serve_or_end(
            child,
            &stderr_file,
            Instant::now() + Duration::from_millis(300),
        )
        .await;

        let left = process::start_of(pid);
        if matches!(left, ProcessStart::Live(_))
            && let Some(pid) = rustix::process::Pid::from_raw(pid.cast_signed())
        {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
        assert!(started.is_err(), "a child with no record never serves");
        assert!(
            matches!(left, ProcessStart::Gone),
            "the launcher ends and reaps the child of a failed start: {left:?}"
        );
    }

    /// The wait for an earlier daemon makes the limit longer, and the error names the limit that ran out.
    #[tokio::test(start_paused = true)]
    async fn a_start_that_waited_for_an_earlier_daemon_names_the_longer_limit() {
        // A new folder of the test's own: nobody else put a file or a link at the path.
        let base = std::env::temp_dir().join(format!("agent-gossip-waits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        DirBuilder::new()
            .mode(0o700)
            .create(&base)
            .expect("the temp folder is writable");
        let stderr_file = base.join("daemon.stderr");
        let wait = crate::emission::wait_line(HeldByEarlierRun::StateFile);
        std::fs::write(&stderr_file, format!("{wait}\n")).expect("the temp folder is writable");
        let child = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep is on PATH on every unix host");

        let started =
            super::serve_or_end(child, &stderr_file, Instant::now() + super::READY_TIMEOUT).await;

        let _ = std::fs::remove_dir_all(&base);
        let limit = super::READY_TIMEOUT + tuning::earlier_run_wait();
        assert_eq!(
            started.err().map(|error| error.to_string()),
            Some(format!(
                "the daemon did not start within {} s",
                limit.as_secs()
            )),
            "a user who reads a shorter limit looks for the fault in the wrong place"
        );
    }

    #[test]
    fn the_launch_stderr_file_is_new_and_only_the_user_reads_it() {
        use std::os::unix::fs::PermissionsExt as _;

        // A folder of the test's own: the live runtime folder keeps no launch folder from a test.
        let base = std::env::temp_dir().join(format!("agent-gossip-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("the test temp directory is writable");
        let (_path, file) =
            super::launch_stderr_file(&base).expect("the test temp directory is writable");
        let mode = file
            .metadata()
            .expect("the file was just made")
            .permissions()
            .mode();
        drop(file);
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(mode & 0o777, 0o600, "a failed start's reason is the user's");
    }

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_flags_of_the_daemon_go_before_the_positional_values() {
        let launcher = args(&["topic", "--detach", "--session-pid", "9", "--", "--detach"]);

        let daemon = super::daemon_args(launcher.into_iter(), 42);

        assert_eq!(
            daemon,
            args(&[
                "topic",
                "--session-pid",
                "9",
                "--launcher-pid",
                "42",
                "--",
                "--detach"
            ]),
            "a topic named like a flag stays the topic, and the launcher flag stays a flag"
        );
    }
}

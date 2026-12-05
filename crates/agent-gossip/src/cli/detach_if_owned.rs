use anyhow::Result;

use super::args::SharedServerOpts;
use super::detached_stdio::detached_stdio;

/// With `--owner-pid`, re-spawn this process as a daemon in its own session and
/// exit. The caller runs it after every argument is resolved, so an argument
/// error exits from the launcher, and before the mesh is set up, so no log
/// buffer is flushed into the caller's `.stderr` file.
pub(super) fn detach_if_owned(shared: &SharedServerOpts, stdin_secret: Option<&str>) -> Result<()> {
    let Some(owner) = shared.owner_pid else {
        return Ok(());
    };
    if shared.detached_child {
        // The launcher spawned this process without a new session. Take one before
        // anything else. Claude Code walks processes by session id, so a process group
        // alone is not enough. Failing here means a session is already led, which is fine.
        let _ = rustix::process::setsid();
        return Ok(());
    }
    habilis_network::runtime::validate_owner_pid(owner)?;
    let mut child = std::process::Command::new(std::env::current_exe()?);
    let pipe_secret = shared.password_stdin && stdin_secret.is_some();
    child
        .args(std::env::args_os().skip(1))
        .arg("--detached-child")
        .stdin(if pipe_secret {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        });
    child
        .stdout(detached_stdio(&std::io::stdout()))
        .stderr(detached_stdio(&std::io::stderr()));
    let mut spawned = child
        .spawn()
        .map_err(|error| anyhow::anyhow!("failed to start the detached daemon: {error}"))?;
    if pipe_secret
        && let Some(secret) = stdin_secret
        && let Some(mut stdin) = spawned.stdin.take()
    {
        use std::io::Write as _;
        stdin.write_all(secret.as_bytes()).map_err(|error| {
            anyhow::anyhow!("failed to pass password to detached daemon: {error}")
        })?;
        drop(stdin);
    }
    std::process::exit(0)
}

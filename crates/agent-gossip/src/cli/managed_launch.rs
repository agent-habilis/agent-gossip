use std::fs::{DirBuilder, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::Path;

use anyhow::{Context, Result};

use super::agent_pid::AgentPid;
use super::args::SharedServerOpts;
use super::session_key::SessionKey;

/// Turn `--managed`, `--session` and `--detach` into the state file, the owner
/// pid and the redirected output that the old flags give by hand.
///
/// The launcher does this once. The detached child gets the resolved key from
/// the launcher (`child_args`), because its own ancestors are not the agent's.
pub(super) fn prepare(shared: &mut SharedServerOpts) -> Result<()> {
    if shared.detached_child {
        if let Some(key) = &shared.launch.session {
            shared.state_file = Some(key.state_path(&crate::runtime_base()));
        }
        return Ok(());
    }
    let needs_agent =
        shared.launch.detach || (shared.launch.managed && shared.launch.session.is_none());
    let agent: Option<AgentPid> = needs_agent.then(AgentPid::of_this_process).transpose()?;
    let key = match (shared.launch.session.take(), agent.as_ref()) {
        (Some(key), _) => Some(key),
        (None, Some(agent)) if shared.launch.managed => Some(SessionKey::of_pid(agent.pid())),
        (None, Some(_) | None) => None,
    };
    if let Some(key) = key {
        let base = crate::runtime_base();
        open_session_files(&key, &base)?;
        shared.state_file = Some(key.state_path(&base));
        shared.launch.session = Some(key);
    }
    if let Some(agent) = agent {
        eprintln!("agent process {} ({})", agent.pid(), agent.name());
        if shared.launch.detach {
            shared.owner_pid = Some(agent.pid());
        }
    }
    Ok(())
}

/// Create the sessions folder, keep the last `.stderr` as `.stderr.prev`, and
/// send this process's stderr to a new `.stderr` and its stdout to nowhere. A
/// launch that cannot keep the old errors stops: a failed move must not erase them.
fn open_session_files(key: &SessionKey, base: &Path) -> Result<()> {
    let sessions = base.join("sessions");
    let mut folder = DirBuilder::new();
    folder.recursive(true).mode(0o700);
    folder
        .create(&sessions)
        .with_context(|| format!("creating {}", sessions.display()))?;
    let stderr_path = key.stderr_path(base);
    if stderr_path.exists() {
        let previous = stderr_path.with_extension("stderr.prev");
        std::fs::rename(&stderr_path, &previous).with_context(|| {
            format!(
                "moving {} to {}: the old errors stay where they are",
                stderr_path.display(),
                previous.display()
            )
        })?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let stderr_file: File = options
        .open(&stderr_path)
        .with_context(|| format!("creating {}", stderr_path.display()))?;
    let null = File::options()
        .write(true)
        .open("/dev/null")
        .context("opening /dev/null")?;
    rustix::stdio::dup2_stderr(&stderr_file).context("sending stderr to the session file")?;
    rustix::stdio::dup2_stdout(&null).context("sending stdout to /dev/null")?;
    Ok(())
}

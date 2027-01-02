use std::process::Stdio;

use agent_gossip_dash::{check_terminal, screen};
use anyhow::{Context as _, Result, bail};
use habilis_network::protocol::{JoinTarget, MeshId, Nickname};
use serde_json::Value;
use tokio::process::Command;

use super::live_source::{Daemon, LiveSource};
use super::local_gossip::LocalGossip;
use super::{join, live_command, password_flag, session};
use crate::runtime_base;

/// The start of the nickname of a screen, so that the others see what it is.
const NICKNAME_PREFIX: &str = "observer-";

/// Open the screen on a gossip: with a daemon of its own that only watches, and that ends with it.
pub(super) async fn observe(given: Option<&str>, password_stdin: bool) -> Result<()> {
    let local = session::local_gossips().context("list the gossips of this machine")?;
    let target = chosen(given, &local)?;
    // Before the password and the join: a run with nowhere to show asks for nothing and leaves no
    // trace in the gossip.
    check_terminal()?;
    let password = password_of(&target, password_stdin)?;
    let (daemon, pid) = start_daemon(&target, password.as_deref()).await?;
    let shown = view(daemon);
    stop_daemon(pid);
    shown
}

fn view(daemon: Daemon) -> Result<()> {
    let (first, source) = LiveSource::start(daemon)?;
    Ok(screen::show(first, source)?)
}

/// What `join` gets for `given`: an id or an invite as it is, or the id of the local gossip of
/// that name. With nothing given, the only local gossip.
fn chosen(given: Option<&str>, local: &[LocalGossip]) -> Result<String> {
    use std::str::FromStr as _;

    let Some(given) = given else {
        return match local {
            [] => bail!(
                "no gossip on this machine. Give one: `agent-gossip dash <gossip id or invite>`"
            ),
            [only] => Ok(only.mesh.clone()),
            several => bail!(
                "several gossips on this machine. Run one of:\n{}",
                commands(several)
            ),
        };
    };
    let parsed = JoinTarget::from_str(given);
    if parsed.is_ok() {
        return Ok(given.to_owned());
    }
    let wanted = given.strip_prefix('#').unwrap_or(given);
    let named = local
        .iter()
        .filter(|gossip| gossip.name.as_deref() == Some(wanted));
    let named: Vec<&LocalGossip> = named.collect();
    match named.as_slice() {
        [only] => Ok(only.mesh.clone()),
        [] => bail!(
            "no gossip named {wanted} on this machine. Give its id or an invite: \
             `agent-gossip dash <gossip id or invite>`"
        ),
        several => bail!(
            "several gossips are named {wanted}. Run one of:\n{}",
            commands(several.iter().copied())
        ),
    }
}

fn commands<'local>(gossips: impl IntoIterator<Item = &'local LocalGossip>) -> String {
    let lines = gossips.into_iter().map(|gossip| {
        let name = gossip.name.as_deref().unwrap_or("?");
        format!("  {}  # {name}", live_command::of(&gossip.mesh))
    });
    let lines: Vec<String> = lines.collect();
    lines.join("\n")
}

/// The password of `target`, typed at the terminal or read from stdin, and never in argv.
fn password_of(target: &str, from_stdin: bool) -> Result<Option<String>> {
    use std::str::FromStr as _;

    let parsed = JoinTarget::from_str(target)?;
    let needed = join::password_need(&parsed);
    if needed.is_none() && !from_stdin {
        return Ok(None);
    }
    if !from_stdin {
        if !rustix::termios::isatty(std::io::stdin()) {
            bail!("this gossip is password-protected: give the password with --password-stdin");
        }
        eprint!("Password: ");
    }
    let password = password_flag::resolve_password_with_stdin(None, true)?;
    if !from_stdin {
        eprintln!();
    }
    Ok(password.map(|password| password.as_str().to_owned()))
}

/// Run `command` with the password on its stdin, and give what it said.
async fn output_of(mut command: Command, password: Option<&str>) -> Result<std::process::Output> {
    use tokio::io::AsyncWriteExt as _;

    let mut child = command.spawn().context("start the daemon of the screen")?;
    if let Some(password) = password
        && let Some(mut stdin) = child.stdin.take()
    {
        let framed = password_flag::stdin_frame(password);
        // A join that ended already closed the pipe, and its output says why.
        let _ = stdin.write_all(framed.as_bytes()).await;
    }
    let output = child.wait_with_output().await?;
    Ok(output)
}

/// Start the observer daemon, bound to this process, and give it with its pid.
async fn start_daemon(target: &str, password: Option<&str>) -> Result<(Daemon, u32)> {
    let random = uuid::Uuid::new_v4().simple().to_string();
    let nickname = format!("{NICKNAME_PREFIX}{}", &random[..6]);
    let owner = std::process::id().to_string();
    let mut command = Command::new(std::env::current_exe()?);
    // The screen looks for its daemon under its own base, and a `--runtime-base` is in no
    // environment that the daemon would read it from.
    if let Some(base) = runtime_base::explicit() {
        command.arg("--runtime-base").arg(base);
    }
    command.args(["join", target, "--nickname", &nickname, "--detach"]);
    command.args(["--role", "observer", "--session-pid", &owner]);
    command.stdin(Stdio::null());
    if password.is_some() {
        command.arg("--password-stdin").stdin(Stdio::piped());
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = output_of(command, password).await?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        // The daemon prints its own `Error: `, and this error gets one too.
        let reason = reason.trim();
        let reason = reason.strip_prefix("Error: ").unwrap_or(reason);
        bail!("could not join the gossip: {reason}");
    }
    identity_of(&output.stdout)
}

fn identity_of(printed: &[u8]) -> Result<(Daemon, u32)> {
    use std::str::FromStr as _;

    let identity: Value = serde_json::from_slice(printed)?;
    let text = |key: &str| identity[key].as_str().with_context(|| format!("no {key}"));
    let pid = identity["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok());
    let daemon = Daemon {
        mesh: MeshId::from_str(text("gossip")?)?,
        name: text("name")?.to_owned(),
        nickname: Nickname::from_str(text("nickname")?)?,
        pubkey: text("pubkey")?.to_owned(),
    };
    Ok((daemon, pid.context("no pid")?))
}

/// Ask the daemon to leave. If this process is killed before, the daemon sees its owner gone.
fn stop_daemon(pid: u32) {
    // Only a pid that the registry still holds as a daemon: a reused pid is another program.
    if session::state_file_of_pid(pid).is_none() {
        return;
    }
    if let Some(pid) = rustix::process::Pid::from_raw(pid.cast_signed()) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;

    use habilis_network::protocol::MeshId;

    use crate::cli::local_gossip::LocalGossip;
    use crate::cli::{live_command, observe};

    fn gossip(seed: &str, name: &str) -> LocalGossip {
        LocalGossip {
            mesh: MeshId::from(seed).to_string(),
            name: Some(name.to_owned()),
        }
    }

    #[test]
    fn with_no_gossip_here_the_error_says_how_to_give_one() {
        let error = observe::chosen(None, &[]).expect_err("there is nothing to watch");
        assert!(
            error.to_string().contains("agent-gossip dash <gossip id"),
            "got: {error}"
        );
    }

    #[test]
    fn the_only_gossip_of_the_machine_needs_no_argument() {
        let one = [gossip("one", "steady")];
        let target = observe::chosen(None, &one).expect("there is one");
        assert_eq!(target, one[0].mesh, "its id");
    }

    #[test]
    fn several_gossips_are_listed_with_the_command_of_each() {
        let two = [gossip("one", "steady"), gossip("two", "relay")];
        let error = observe::chosen(None, &two)
            .expect_err("the choice is the user's")
            .to_string();
        for listed in &two {
            let command = live_command::of(&listed.mesh);
            assert!(error.contains(&command), "{command} is missing in: {error}");
        }
    }

    #[test]
    fn a_name_of_this_machine_gives_its_id_and_an_id_passes_as_it_is() {
        let two = [gossip("one", "steady"), gossip("two", "relay")];
        let by_name = observe::chosen(Some("#relay"), &two).expect("one has this name");
        assert_eq!(by_name, two[1].mesh, "the # of the name is not part of it");
        let elsewhere = MeshId::from("elsewhere").to_string();
        let by_id = observe::chosen(Some(&elsewhere), &two).expect("an id needs no daemon here");
        assert_eq!(by_id, elsewhere, "as it was given");
        let error = observe::chosen(Some("nobody"), &two).expect_err("no gossip has this name");
        assert!(error.to_string().contains("nobody"), "got: {error}");
    }

    #[tokio::test]
    async fn a_join_that_ends_before_it_reads_the_password_still_says_why() {
        let mut command = tokio::process::Command::new("sh");
        command.args(["-c", "exec 0<&-; echo why >&2; exit 1"]);
        command.stdin(Stdio::piped()).stderr(Stdio::piped());
        // More than a pipe holds, so the write cannot end before the read side closes.
        let password = "x".repeat(1 << 20);
        let output = super::output_of(command, Some(&password))
            .await
            .expect("the write error does not hide the output");
        let said = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            said.trim(),
            "why",
            "the reason of the join is what the user reads"
        );
    }
}

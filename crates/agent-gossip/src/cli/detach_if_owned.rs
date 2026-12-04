use std::ffi::OsString;

use anyhow::Result;

use super::args::SharedServerOpts;
use super::detached_stdio::detached_stdio;
use super::session_key::SessionKey;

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
    let args = child_args(
        std::env::args_os().skip(1).collect(),
        shared.launch.session.as_ref(),
        shared.launch.detach.then_some(owner),
    );
    child.args(args).stdin(if pipe_secret {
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

/// The arguments of the detached child. `--managed`, `--session` and `--detach`
/// rely on the launcher's process tree, which the child does not share, so the
/// launcher swaps them for the values it resolved: the literal key and the owner pid.
///
/// The match is on whole tokens, not on the parsed command line: a token that
/// equals one of these flags is dropped even when it is the value of another
/// flag. No other flag takes such a value, so the limit is not reachable today.
fn child_args(
    raw: Vec<OsString>,
    session: Option<&SessionKey>,
    detach_owner: Option<u32>,
) -> Vec<OsString> {
    let mut kept = Vec::with_capacity(raw.len() + 5);
    let mut tokens = raw.into_iter();
    while let Some(token) = tokens.next() {
        match token.to_str() {
            Some("--managed" | "--detach") => {}
            Some("--session") => {
                tokens.next();
            }
            Some(spelled) if spelled.starts_with("--session=") => {}
            Some(_) | None => kept.push(token),
        }
    }
    if let Some(key) = session {
        kept.push(OsString::from("--session"));
        kept.push(OsString::from(key.as_str()));
    }
    if let Some(owner) = detach_owner {
        kept.push(OsString::from("--owner-pid"));
        kept.push(OsString::from(owner.to_string()));
    }
    kept.push(OsString::from("--detached-child"));
    kept
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::{SessionKey, child_args};

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    fn key(raw: &str) -> SessionKey {
        raw.parse()
            .expect("a test key is a literal of the allowed characters")
    }

    #[test]
    fn an_owner_pid_launch_keeps_its_arguments_and_adds_the_child_marker() {
        let raw = args(&["join", "H", "--owner-pid", "7", "--state-file", "/s.json"]);
        assert_eq!(
            child_args(raw.clone(), None, None),
            [raw, args(&["--detached-child"])].concat(),
            "the old form is unchanged"
        );
    }

    #[test]
    fn detach_becomes_the_resolved_owner_pid() {
        assert_eq!(
            child_args(args(&["join", "H", "--detach"]), None, Some(77)),
            args(&["join", "H", "--owner-pid", "77", "--detached-child"]),
            "the child cannot walk to the agent, so it gets the pid"
        );
    }

    #[test]
    fn managed_becomes_the_resolved_literal_key() {
        assert_eq!(
            child_args(
                args(&["create", "--managed", "--detach"]),
                Some(&key("501")),
                Some(501)
            ),
            args(&[
                "create",
                "--session",
                "501",
                "--owner-pid",
                "501",
                "--detached-child"
            ]),
            "a child cannot walk, so the launcher gives it the key"
        );
    }

    #[test]
    fn a_given_session_in_either_spelling_is_replaced_once() {
        for raw in [
            args(&["join", "H", "--session", "old", "--detach"]),
            args(&["join", "H", "--session=old", "--detach"]),
        ] {
            assert_eq!(
                child_args(raw, Some(&key("old")), Some(9)),
                args(&[
                    "join",
                    "H",
                    "--session",
                    "old",
                    "--owner-pid",
                    "9",
                    "--detached-child"
                ]),
                "clap refuses a repeated --session, so the old one goes"
            );
        }
    }

    #[test]
    fn other_arguments_keep_their_order_and_values() {
        assert_eq!(
            child_args(
                args(&[
                    "join",
                    "H",
                    "--nickname",
                    "n",
                    "--detach",
                    "--managed",
                    "--filter-self"
                ]),
                Some(&key("5")),
                Some(5)
            ),
            args(&[
                "join",
                "H",
                "--nickname",
                "n",
                "--filter-self",
                "--session",
                "5",
                "--owner-pid",
                "5",
                "--detached-child"
            ]),
            "only our three flags go, and the rest keep their order"
        );
    }
}

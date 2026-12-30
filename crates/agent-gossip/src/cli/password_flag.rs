use std::str::FromStr;

use anyhow::{Result, bail};
use clap::builder::{StringValueParser, TypedValueParser};
use habilis_network::protocol::{JoinTarget, LockedMesh, Password};

/// The `default_missing_value` a bare `--password` (no `=value`) resolves to.
/// A lone NUL can't be typed on a command line — the shell terminates the
/// argument at it — so it can never collide with a real inline password, and
/// it stays distinct from an explicit empty `--password=` (which remains an
/// "empty password" error).
pub(crate) const BARE: &str = "\0";

/// A `--password` optional-value flag resolved by clap: bare `--password` vs
/// `--password=<pw>` (inline). The *absent* flag is `Option::None` at the
/// field, so this type models only the two present forms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PasswordFlag {
    /// Bare `--password` with no value. The CLI is agent-driven with no TTY to
    /// prompt, so a bare flag is a hard error — [`resolve_password`] rejects it.
    Bare,
    /// `--password=<pw>`: the inline value (possibly empty, which
    /// [`resolve_password`] rejects).
    Inline(String),
}

fn parse_password_flag(text: String) -> PasswordFlag {
    if text == BARE {
        PasswordFlag::Bare
    } else {
        PasswordFlag::Inline(text)
    }
}

pub(crate) fn password_flag_parser() -> impl TypedValueParser<Value = PasswordFlag> {
    StringValueParser::new().map(parse_password_flag)
}

/// Resolve a clap optional-value `--password` flag (absent / bare / valued)
/// into a [`Password`]. A bare `--password` is a hard error — the CLI is
/// agent-driven with no TTY to prompt, so the value must be passed inline.
pub(crate) fn resolve_password(flag: Option<PasswordFlag>) -> Result<Option<Password>> {
    match flag {
        None => Ok(None),
        Some(PasswordFlag::Inline(value)) => validated(value).map(Some),
        Some(PasswordFlag::Bare) => bail!("--password needs an inline value: --password=<pw>"),
    }
}

/// Resolve either an inline `--password=<pw>` flag or, when `from_stdin` is
/// set, a password passed over private stdin (used by the MCP launcher and by
/// the terminal join that a protected `join_gossip` hands the user, so secrets
/// never enter process argv).
pub(crate) fn resolve_password_with_stdin(
    flag: Option<PasswordFlag>,
    from_stdin: bool,
) -> Result<Option<Password>> {
    if flag.is_some() || !from_stdin {
        return resolve_password(flag);
    }
    let raw = read_stdin_secret()?;
    validated(without_line_end(raw)).map(Some)
}

/// A user at a terminal types the password and presses Enter, so it ends at that line, with echo
/// off. A pipe (the MCP launcher, `printf pw |`) is read to its end, so a password with a newline
/// inside it survives.
fn read_stdin_secret() -> Result<String> {
    let stdin = std::io::stdin();
    let mut raw = String::new();
    if rustix::termios::isatty(&stdin) {
        let _echo_off = EchoOff::on(&stdin)?;
        stdin.read_line(&mut raw)?;
    } else {
        std::io::Read::read_to_string(&mut stdin.lock(), &mut raw)?;
    }
    Ok(raw)
}

/// The Enter that ends a typed password, or the newline of `echo pw |`, is not part of it: kept, it
/// fails the check with a "wrong password" that hides the cause. Only one line end goes, so the
/// rest of the value stays as given.
fn without_line_end(mut raw: String) -> String {
    let end = if raw.ends_with("\r\n") {
        2
    } else {
        usize::from(raw.ends_with('\n'))
    };
    raw.truncate(raw.len() - end);
    raw
}

/// The bytes a launcher writes to the `--password-stdin` of the process it starts. The reader drops
/// one line end, so each hop adds one: a password that ends in a newline keeps it through the
/// `--detach` launcher and its daemon, which read stdin one after the other. The line end is `\r\n`,
/// the longest the reader drops, so a password's own last `\r` is never taken for part of a line end.
pub(crate) fn stdin_frame(secret: &str) -> String {
    format!("{secret}\r\n")
}

/// Echo off on a terminal while a password is typed, so it never shows on the screen. Drop puts
/// the saved mode back, on an error path too.
struct EchoOff<'terminal> {
    terminal: &'terminal std::io::Stdin,
    saved: rustix::termios::Termios,
}

impl<'terminal> EchoOff<'terminal> {
    fn on(terminal: &'terminal std::io::Stdin) -> Result<Self> {
        let saved = rustix::termios::tcgetattr(terminal)?;
        let mut quiet = saved.clone();
        quiet.local_modes.remove(rustix::termios::LocalModes::ECHO);
        rustix::termios::tcsetattr(terminal, rustix::termios::OptionalActions::Now, &quiet)?;
        Ok(Self { terminal, saved })
    }
}

impl Drop for EchoOff<'_> {
    fn drop(&mut self) {
        // A terminal that refuses the saved mode leaves nothing to do: the command ends next.
        let _ = rustix::termios::tcsetattr(
            self.terminal,
            rustix::termios::OptionalActions::Now,
            &self.saved,
        );
    }
}

/// The target (a mesh id or ticket) is password-protected but the flag
/// was absent. `what` names the artifact for the error ("gossip", "ticket").
///
/// # Errors
/// Always errors: a password-protected target needs an explicit
/// `--password=<pw>` (there is no interactive prompt).
pub(crate) fn require_password(what: &str) -> Result<Password> {
    bail!("this {what} is password-protected — pass --password=<pw>")
}

fn validated(value: String) -> Result<Password> {
    if value.trim().is_empty() {
        bail!("password must not be empty");
    }
    Ok(Password::new(value))
}

/// What of a join `target` asks for a password, as an error names it: a gossip id and an invite each say so
/// themselves. `None` for a target that needs none.
pub(crate) fn password_requirement(target: &JoinTarget) -> Option<&'static str> {
    match target {
        JoinTarget::Mesh(id) => {
            let mesh = LockedMesh::from_str(id.as_str());
            mesh.is_ok_and(|mesh| mesh.requires_password())
                .then_some("gossip")
        }
        JoinTarget::Invite(invite) => invite.requires_password().then_some("invite"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PasswordFlag, parse_password_flag, resolve_password, stdin_frame, without_line_end,
    };

    /// `printf 'pw\n\n' | create --detach --password-stdin`: the launcher reads stdin, then writes the
    /// password to the daemon's stdin, which reads it again.
    #[test]
    fn a_password_keeps_its_line_ends_through_both_stdin_hops() {
        for typed in ["hunter2\n", "hunter2\n\n", "hunter2"] {
            let launcher = without_line_end(typed.to_owned());
            let daemon = without_line_end(stdin_frame(&launcher));
            assert_eq!(
                daemon, launcher,
                "the daemon must check the password the launcher read, from {typed:?}"
            );
        }
        for secret in ["secret", "secret\n", "secret\n\n", "secret\r", "secret\r\n"] {
            let launcher = without_line_end(stdin_frame(secret));
            let daemon = without_line_end(stdin_frame(&launcher));
            assert_eq!(
                daemon, secret,
                "a password from the MCP server keeps every byte through the launcher and the daemon"
            );
        }
    }

    #[test]
    fn one_line_end_is_not_part_of_the_password() {
        assert_eq!(
            without_line_end("hunter2\n".to_owned()),
            "hunter2",
            "Enter at a terminal, or `echo pw |`, adds a newline the user never meant"
        );
        assert_eq!(
            without_line_end("hunter2\r\n".to_owned()),
            "hunter2",
            "a CRLF line ends with both bytes"
        );
        assert_eq!(
            without_line_end("hunter2\n\n".to_owned()),
            "hunter2\n",
            "only the line end the reader adds goes; the rest is the password"
        );
        assert_eq!(
            without_line_end("hunter2".to_owned()),
            "hunter2",
            "`printf pw |` has no line end to drop"
        );
    }

    #[test]
    fn absent_flag_is_no_password() {
        assert!(
            resolve_password(None)
                .expect("no password source is set in this test")
                .is_none(),
            "no password flag resolves to no password"
        );
    }

    #[test]
    fn inline_value_resolves() {
        let password = resolve_password(Some(PasswordFlag::Inline("hunter2".to_owned())))
            .expect("no password source is set in this test")
            .expect("no password source is set in this test");
        assert_eq!(
            password.as_str(),
            "hunter2",
            "the inline password is kept as given"
        );
    }

    #[test]
    fn empty_and_whitespace_values_are_rejected() {
        assert!(
            resolve_password(Some(PasswordFlag::Inline(String::new()))).is_err(),
            "a blank secret would gate the mesh with a value anyone can guess"
        );
        assert!(
            resolve_password(Some(PasswordFlag::Inline("   ".to_owned()))).is_err(),
            "a whitespace-only inline password is rejected"
        );
    }

    #[test]
    fn bare_flag_is_a_hard_error() {
        let error = resolve_password(Some(PasswordFlag::Bare))
            .expect_err("a bare flag has no value to read");
        assert!(
            error.to_string().contains("--password=<pw>"),
            "got: {error}"
        );
    }

    #[test]
    fn bare_sentinel_parses_to_bare() {
        assert!(
            parse_password_flag(super::BARE.to_owned()) == PasswordFlag::Bare,
            "the sentinel marks a flag given without a value, which later fails with a hint"
        );
        assert!(
            parse_password_flag("hunter2".to_owned()) == PasswordFlag::Inline("hunter2".to_owned()),
            "a plain value parses to an inline password"
        );
    }

    #[test]
    fn require_password_names_the_artifact() {
        let error =
            super::require_password("ticket").expect_err("no password source is set in this test");
        assert!(
            error.to_string().contains("ticket is password-protected"),
            "got: {error}"
        );
    }
}

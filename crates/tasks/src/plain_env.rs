use std::ffi::OsStr;
use std::process::{Command, ExitCode};
use std::{env, io};

/// Under `cargo run`, run this program again without the variables that describe its package,
/// and return the exit of that run.
///
/// An inner cargo passes them to build scripts, and one that watches them (`ring`) builds again,
/// with each crate above it, at each switch between `cargo task` and a plain cargo command. The
/// restart covers each command of the runner at once, and a change of the environment of this
/// process is `unsafe`.
pub(crate) fn restarted() -> io::Result<Option<ExitCode>> {
    if !env::vars_os().any(|(name, _)| of_cargo_run(&name)) {
        return Ok(None);
    }
    let mut command = Command::new(env::current_exe()?);
    command.args(env::args_os().skip(1));
    remove_cargo_run_variables(&mut command);
    replace_with(command).map(Some)
}

fn of_cargo_run(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        name.starts_with("CARGO_PKG_")
            || [
                "CARGO_MANIFEST_DIR",
                "CARGO_MANIFEST_PATH",
                "CARGO_BIN_NAME",
                "CARGO_CRATE_NAME",
                "CARGO_PRIMARY_PACKAGE",
            ]
            .contains(&name)
    })
}

fn remove_cargo_run_variables(command: &mut Command) {
    for (name, _) in env::vars_os() {
        if of_cargo_run(&name) {
            command.env_remove(name);
        }
    }
}

/// Become `command`: its signals and its exit are those of the runner.
#[cfg(unix)]
fn replace_with(mut command: Command) -> io::Result<ExitCode> {
    use std::os::unix::process::CommandExt as _;

    Err(command.exec())
}

#[cfg(not(unix))]
fn replace_with(mut command: Command) -> io::Result<ExitCode> {
    let succeeded = command.status()?.success();
    Ok(if succeeded {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::ffi::OsStr;
    use std::process::Command;

    use super::{self as plain_env};

    #[test]
    fn a_command_sees_no_variable_of_cargo_run() {
        assert!(
            env::var_os("CARGO_PKG_NAME").is_some(),
            "cargo sets it for this test as `cargo run` does for the task runner"
        );
        let mut command = Command::new("env");
        plain_env::remove_cargo_run_variables(&mut command);
        let output = command.output().expect("every unix has env").stdout;
        let lines = String::from_utf8_lossy(&output);
        let ours = lines
            .lines()
            .filter(|line| line.starts_with("CARGO_PKG_") || line.starts_with("CARGO_MANIFEST_"));
        let seen: Vec<&str> = ours.collect();
        assert_eq!(
            seen,
            Vec::<&str>::new(),
            "ring builds again when one differs"
        );
    }

    #[test]
    fn a_variable_that_a_person_sets_stays() {
        for name in [
            "CARGO_TARGET_DIR",
            "CARGO_HOME",
            "CARGO_INCREMENTAL",
            "PATH",
        ] {
            assert!(
                !plain_env::of_cargo_run(OsStr::new(name)),
                "{name} steers the build on purpose"
            );
        }
    }
}

use std::env;
use std::error::Error;
use std::ffi::OsStr;
use std::process::{Command, Stdio};

/// One child process. Unless `quiet`, `run` and `read` echo the command line
/// to stderr.
pub(crate) struct Invocation {
    command: Command,
    quiet: bool,
    silent: bool,
}

impl Invocation {
    pub(crate) fn new(program: impl AsRef<OsStr>) -> Self {
        let mut command = Command::new(program);
        // `cargo run` sets these for the task runner. A cargo below it would hand them to each
        // build script, and ring builds again, with each crate above it, when one of them changes.
        for (name, _) in env::vars_os() {
            if name.to_str().is_some_and(set_by_cargo_run) {
                command.env_remove(name);
            }
        }
        Self {
            command,
            quiet: false,
            silent: false,
        }
    }

    pub(crate) fn cargo<I>(args: I) -> Self
    where
        I: IntoIterator,
        I::Item: AsRef<OsStr>,
    {
        Self::new("cargo").args(args)
    }

    pub(crate) fn args<I>(mut self, args: I) -> Self
    where
        I: IntoIterator,
        I::Item: AsRef<OsStr>,
    {
        self.command.args(args);
        self
    }

    pub(crate) fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.command.env(key, value);
        self
    }

    #[cfg(feature = "app")]
    pub(crate) fn current_dir(mut self, dir: impl AsRef<std::path::Path>) -> Self {
        self.command.current_dir(dir);
        self
    }

    pub(crate) fn quiet(mut self) -> Self {
        self.quiet = true;
        self
    }

    /// Discard the child's stdout and stderr, and do not echo the command.
    pub(crate) fn silent(mut self) -> Self {
        self.quiet = true;
        self.silent = true;
        self
    }

    pub(crate) fn run(mut self) -> Result<(), Box<dyn Error>> {
        self.echo();
        if self.silent {
            self.command.stdout(Stdio::null()).stderr(Stdio::null());
        }
        let status = self
            .command
            .status()
            .map_err(|error| self.failure(&error))?;
        if status.success() {
            Ok(())
        } else {
            Err(self.failure(&status))
        }
    }

    /// Stdout of the child, trimmed. Stderr goes to the terminal.
    pub(crate) fn read(mut self) -> Result<String, Box<dyn Error>> {
        self.echo();
        let output = self
            .command
            .stderr(Stdio::inherit())
            .output()
            .map_err(|error| self.failure(&error))?;
        if !output.status.success() {
            return Err(self.failure(&output.status));
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    fn line(&self) -> String {
        let mut words: Vec<String> =
            vec![self.command.get_program().to_string_lossy().into_owned()];
        for arg in self.command.get_args() {
            words.push(arg.to_string_lossy().into_owned());
        }
        words.join(" ")
    }

    fn echo(&self) {
        if !self.quiet {
            eprintln!("$ {}", self.line());
        }
    }

    fn failure(&self, cause: &dyn std::fmt::Display) -> Box<dyn Error> {
        format!("command `{}` failed: {cause}", self.line()).into()
    }
}

fn set_by_cargo_run(name: &str) -> bool {
    name.starts_with("CARGO_PKG_")
        || [
            "CARGO_MANIFEST_DIR",
            "CARGO_MANIFEST_PATH",
            "CARGO_BIN_NAME",
            "CARGO_CRATE_NAME",
            "CARGO_PRIMARY_PACKAGE",
        ]
        .contains(&name)
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::{Invocation, set_by_cargo_run};

    #[test]
    fn a_variable_that_a_person_sets_stays() {
        for name in [
            "CARGO_TARGET_DIR",
            "CARGO_HOME",
            "CARGO_INCREMENTAL",
            "PATH",
        ] {
            assert!(
                !set_by_cargo_run(name),
                "{name} steers the build on purpose"
            );
        }
    }

    #[test]
    fn a_child_sees_no_variable_of_the_package_that_cargo_runs() {
        assert!(
            env::var_os("CARGO_PKG_NAME").is_some(),
            "cargo sets it for this test as `cargo run` does for the task runner"
        );
        let env = Invocation::new("env")
            .quiet()
            .read()
            .expect("every unix has env");
        let names = env
            .lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name));
        let set: Vec<&str> = names
            .filter(|name| {
                name.starts_with("CARGO_PKG_")
                    || ["CARGO_MANIFEST_DIR", "CARGO_MANIFEST_PATH"].contains(name)
            })
            .collect();
        assert_eq!(
            set,
            Vec::<&str>::new(),
            "ring builds again when one differs"
        );
    }
}

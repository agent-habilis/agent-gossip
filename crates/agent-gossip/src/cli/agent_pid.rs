use std::fmt;

use habilis_network::util::process;

/// Names that a shell reports as its process name. The walk skips them: a shell sits between an agent and the command.
const SHELLS: [&str; 12] = [
    "sh", "bash", "zsh", "dash", "fish", "ksh", "ash", "tcsh", "csh", "nu", "pwsh", "elvish",
];

/// How many ancestors the walk reads before it gives up, so a parent cycle from a reused pid cannot loop.
const MAX_DEPTH: usize = 64;

/// The agent process that runs a command: the nearest ancestor that is not a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentPid {
    pid: u32,
    name: String,
}

/// Why no agent process was found above a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgentPidError {
    Unreadable { pid: u32 },
    NoAgent,
    TooDeep,
}

impl AgentPid {
    pub(crate) fn of_this_process() -> Result<Self, AgentPidError> {
        Self::walk(std::process::id(), process::parent_of, process::comm_of)
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    fn walk(
        start: u32,
        parent_of: impl Fn(u32) -> Option<u32>,
        comm_of: impl Fn(u32) -> Option<String>,
    ) -> Result<Self, AgentPidError> {
        let mut candidate = parent_of(start).ok_or(AgentPidError::Unreadable { pid: start })?;
        for _ in 0..MAX_DEPTH {
            if candidate == 0 {
                return Err(AgentPidError::NoAgent);
            }
            let name = comm_of(candidate).ok_or(AgentPidError::Unreadable { pid: candidate })?;
            if !is_shell(&name) {
                return Ok(Self {
                    pid: candidate,
                    name,
                });
            }
            if candidate == 1 {
                return Err(AgentPidError::NoAgent);
            }
            candidate = parent_of(candidate).ok_or(AgentPidError::Unreadable { pid: candidate })?;
        }
        Err(AgentPidError::TooDeep)
    }
}

/// A login shell reports `-zsh`, and some systems report the full path.
fn is_shell(name: &str) -> bool {
    let without_dash = name.trim_start_matches('-');
    let file_name = without_dash.rsplit('/').next().unwrap_or(without_dash);
    SHELLS.contains(&file_name)
}

impl fmt::Display for AgentPidError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable { pid } => write!(
                formatter,
                "cannot read process {pid} in the process table: a sandbox can block the read. \
                 Pass the agent with --session <KEY>."
            ),
            Self::NoAgent => write!(
                formatter,
                "no agent process runs above this command: every ancestor is a shell. \
                 Pass the agent with --session <KEY>."
            ),
            Self::TooDeep => write!(
                formatter,
                "this command has more than {MAX_DEPTH} ancestors. Pass the agent with --session <KEY>."
            ),
        }
    }
}

impl std::error::Error for AgentPidError {}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{AgentPid, AgentPidError};

    /// A process table of `(pid, parent, name)` rows, read the way the real one is: by pid.
    struct Table(HashMap<u32, (u32, &'static str)>);

    impl Table {
        fn of(rows: &[(u32, u32, &'static str)]) -> Self {
            let entries: HashMap<u32, (u32, &'static str)> = rows
                .iter()
                .map(|&(pid, parent, name)| (pid, (parent, name)))
                .collect();
            Self(entries)
        }

        fn parent(&self, pid: u32) -> Option<u32> {
            self.0.get(&pid).map(|&(parent, _)| parent)
        }

        fn name(&self, pid: u32) -> Option<String> {
            let &(_, name) = self.0.get(&pid)?;
            Some(name.to_owned())
        }

        fn agent_of(&self, start: u32) -> Result<AgentPid, AgentPidError> {
            AgentPid::walk(start, |pid| self.parent(pid), |pid| self.name(pid))
        }
    }

    fn found(pid: u32, name: &str) -> AgentPid {
        AgentPid {
            pid,
            name: name.to_owned(),
        }
    }

    /// Claude Code: the command runs in a `zsh -c`, and the agent is the parent of that shell.
    #[test]
    fn the_agent_is_the_parent_of_the_shell_that_runs_the_command() {
        let table = Table::of(&[
            (300, 200, "agent-gossip"),
            (200, 100, "zsh"),
            (100, 50, "claude"),
        ]);
        assert_eq!(
            table.agent_of(300),
            Ok(found(100, "claude")),
            "the first ancestor that runs no shell is the agent"
        );
    }

    /// A shell that `exec`s the command leaves the agent as the direct parent.
    #[test]
    fn a_direct_parent_that_is_no_shell_is_the_agent() {
        let table = Table::of(&[(300, 100, "agent-gossip"), (100, 50, "claude")]);
        assert_eq!(
            table.agent_of(300),
            Ok(found(100, "claude")),
            "an exec of the command leaves the agent as the parent"
        );
    }

    #[test]
    fn nested_shells_are_all_skipped() {
        let table = Table::of(&[
            (400, 300, "agent-gossip"),
            (300, 200, "sh"),
            (200, 150, "bash"),
            (150, 100, "zsh"),
            (100, 50, "antigravity"),
        ]);
        assert_eq!(
            table.agent_of(400),
            Ok(found(100, "antigravity")),
            "the walk climbs past each nested shell"
        );
    }

    /// A login shell reports its name with a leading dash, and a path is not a name.
    #[test]
    fn a_login_shell_and_a_path_are_still_a_shell() {
        let table = Table::of(&[
            (400, 300, "agent-gossip"),
            (300, 200, "-zsh"),
            (200, 100, "/bin/bash"),
            (100, 50, "codex"),
        ]);
        assert_eq!(
            table.agent_of(400),
            Ok(found(100, "codex")),
            "a leading dash and a directory do not hide a shell"
        );
    }

    /// A wrapper that is no shell and does not `exec` is taken for the agent. The caller prints the name, so the user sees it.
    #[test]
    fn a_wrapper_that_is_no_shell_is_taken_for_the_agent() {
        let table = Table::of(&[
            (400, 300, "agent-gossip"),
            (300, 200, "xargs"),
            (200, 100, "zsh"),
            (100, 50, "claude"),
        ]);
        assert_eq!(
            table.agent_of(400),
            Ok(found(300, "xargs")),
            "a wrapper without exec stands in for the agent, and the caller prints it"
        );
    }

    /// In a container the agent can be pid 1.
    #[test]
    fn pid_1_is_the_agent_when_it_is_no_shell() {
        let table = Table::of(&[(300, 200, "agent-gossip"), (200, 1, "zsh"), (1, 0, "node")]);
        assert_eq!(
            table.agent_of(300),
            Ok(found(1, "node")),
            "a container runs the agent as init"
        );
    }

    #[test]
    fn a_chain_of_shells_up_to_the_root_has_no_agent() {
        let table = Table::of(&[(300, 200, "agent-gossip"), (200, 1, "zsh"), (1, 0, "sh")]);
        assert_eq!(
            table.agent_of(300),
            Err(AgentPidError::NoAgent),
            "nothing above the shells can be the agent"
        );
    }

    /// A sandbox that denies the process table makes the read fail. The walk says so and does not guess.
    #[test]
    fn a_parent_that_cannot_be_read_is_an_error_that_names_the_pid() {
        let table = Table::of(&[(300, 200, "agent-gossip")]);
        assert_eq!(
            table.agent_of(300),
            Err(AgentPidError::Unreadable { pid: 200 }),
            "a sandbox that denies the process table stops the walk"
        );
    }

    #[test]
    fn a_name_that_cannot_be_read_is_an_error_that_names_the_pid() {
        let table = Table::of(&[(300, 200, "agent-gossip"), (200, 100, "zsh")]);
        assert_eq!(
            table.agent_of(300),
            Err(AgentPidError::Unreadable { pid: 100 }),
            "a name that is denied stops the walk at that pid"
        );
    }

    /// A reused pid can make the parents form a loop.
    #[test]
    fn a_parent_cycle_ends_in_an_error() {
        let table = Table::of(&[
            (300, 200, "agent-gossip"),
            (200, 100, "zsh"),
            (100, 200, "zsh"),
        ]);
        assert_eq!(
            table.agent_of(300),
            Err(AgentPidError::TooDeep),
            "a reused pid cannot make the walk loop"
        );
    }

    #[test]
    fn the_error_text_tells_the_user_how_to_name_the_agent() {
        for error in [
            AgentPidError::Unreadable { pid: 7 },
            AgentPidError::NoAgent,
            AgentPidError::TooDeep,
        ] {
            assert!(
                error.to_string().contains("--session <KEY>"),
                "{error:?} must say how to pass the agent by hand"
            );
        }
    }
}

use habilis_network::util::process;
use habilis_network::util::process_start::ProcessStart;
use serde::{Deserialize, Serialize};

/// One process instance: a pid with the start time the kernel gave it. A pid that a later process takes
/// has another start, so a `ProcessRef` never names the wrong process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProcessRef {
    pub(crate) pid: u32,
    pub(crate) start: u64,
}

impl ProcessRef {
    /// The process `pid` as it runs now, or `None` if no process has that pid.
    pub(crate) fn live(pid: u32) -> Option<Self> {
        match process::start_of(pid) {
            ProcessStart::Live(start) => Some(Self { pid, start }),
            ProcessStart::Gone | ProcessStart::Unknown(_) => None,
        }
    }

    pub(crate) fn life(self) -> ProcessLife {
        match process::start_of(self.pid) {
            ProcessStart::Live(start) if start == self.start => ProcessLife::Runs,
            ProcessStart::Live(_) | ProcessStart::Gone => ProcessLife::Ended,
            ProcessStart::Unknown(_) => ProcessLife::Unknown,
        }
    }
}

/// What the system says about one process instance. A pid with another start is a later process, so
/// the instance has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessLife {
    Runs,
    Ended,
    /// The read of its start failed, so the instance can still run.
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::{ProcessLife, ProcessRef};

    #[test]
    fn a_reused_pid_with_another_start_is_another_process() {
        let own = ProcessRef::live(std::process::id())
            .expect("the test process runs, so its start time is readable");
        assert_eq!(
            own.life(),
            ProcessLife::Runs,
            "the test process names itself"
        );
        let reused = ProcessRef {
            start: own.start + 1,
            ..own
        };
        assert_eq!(
            reused.life(),
            ProcessLife::Ended,
            "the same pid with another start time names a process that has ended"
        );
    }
}

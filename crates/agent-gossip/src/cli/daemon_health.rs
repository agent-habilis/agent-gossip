use super::ready_state_file;

/// The binary a running daemon started from, against the binary that reads its state file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DaemonVersion {
    Current,
    Other(String),
    /// The state file has no `version`, which this binary always writes.
    Unrecorded,
}

/// Whether a serving daemon still writes its state file, which it does on a timer of its event loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LastWrite {
    Fresh,
    /// `None` when the file has no time of a write.
    Stale {
        age_secs: Option<u64>,
    },
}

/// What the state file of a serving daemon says without a question to the daemon, so that it
/// also holds for a daemon that answers nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DaemonHealth {
    pub(super) version: DaemonVersion,
    pub(super) last_write: LastWrite,
}

impl DaemonHealth {
    /// The health that `document` records for a reader whose version is `binary`, at `now` in Unix
    /// seconds. `None` for a daemon that does not serve yet: it has no state file, or one that is
    /// not `ready`, and its writes have not started.
    pub(super) fn of(document: Option<&serde_json::Value>, binary: &str, now: i64) -> Option<Self> {
        let document = document?;
        if document.get("ready").and_then(serde_json::Value::as_bool) != Some(true) {
            return None;
        }
        let version = match document.get("version").and_then(serde_json::Value::as_str) {
            Some(recorded) if recorded == binary => DaemonVersion::Current,
            Some(recorded) => DaemonVersion::Other(recorded.to_owned()),
            None => DaemonVersion::Unrecorded,
        };
        let written = document
            .get("last_updated")
            .and_then(serde_json::Value::as_u64);
        let last_write = match written {
            Some(written) if ready_state_file::is_fresh_at(written, now) => LastWrite::Fresh,
            Some(written) => LastWrite::Stale {
                age_secs: Some(age_secs(written, now)),
            },
            None => LastWrite::Stale { age_secs: None },
        };
        Some(Self {
            version,
            last_write,
        })
    }

    /// Why the daemon of process `pid` does not answer, and what ends it. `None` while it writes.
    pub(super) fn silence(&self, pid: u32) -> Option<String> {
        let age = match self.last_write {
            LastWrite::Fresh => return None,
            LastWrite::Stale {
                age_secs: Some(age),
            } => format!("wrote no state for {age} s"),
            LastWrite::Stale { age_secs: None } => "records no time of a state write".to_owned(),
        };
        Some(format!(
            "the daemon {age}, so it does not answer. A signal that it must handle has no \
             effect: end it with `kill -9 {pid}`, then join again"
        ))
    }

    /// Why a restart is due for a reader whose version is `binary`. `None` for the same version.
    pub(super) fn version_gap(&self, binary: &str) -> Option<String> {
        let runs = match &self.version {
            DaemonVersion::Current => return None,
            DaemonVersion::Other(recorded) => format!("runs {recorded}"),
            DaemonVersion::Unrecorded => "records no version".to_owned(),
        };
        Some(format!(
            "the daemon {runs}, and this binary is {binary}. A daemon keeps the binary of its \
             start: leave and join again to run this one"
        ))
    }
}

/// The distance between `written` and `now`, in either direction: a clock that stepped back
/// puts the write in the future, and that file is as old as its distance says.
fn age_secs(written: u64, now: i64) -> u64 {
    let written = i64::try_from(written).unwrap_or(i64::MAX);
    now.abs_diff(written)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{DaemonHealth, DaemonVersion, LastWrite};

    const BINARY: &str = "0.24.0 (abc1234 dirty:false)";
    const NOW: i64 = 1_800_000_000;

    fn health(document: &serde_json::Value) -> Option<DaemonHealth> {
        DaemonHealth::of(Some(document), BINARY, NOW)
    }

    #[test]
    fn a_daemon_that_does_not_serve_yet_has_no_health() {
        assert_eq!(
            DaemonHealth::of(None, BINARY, NOW),
            None,
            "no state file is there before the daemon is ready"
        );
        let failed = json!({"ready": false, "last_updated": 5, "version": BINARY});
        assert_eq!(
            health(&failed),
            None,
            "a start that failed never began the writes, so an old time says nothing"
        );
    }

    #[test]
    fn the_version_is_compared_as_the_whole_text() {
        let table = [
            (json!(BINARY), DaemonVersion::Current),
            (
                json!("0.24.0 (abc1234 dirty:true)"),
                DaemonVersion::Other("0.24.0 (abc1234 dirty:true)".to_owned()),
            ),
            (
                json!("0.19.1 (a33cc7f4 dirty:true)"),
                DaemonVersion::Other("0.19.1 (a33cc7f4 dirty:true)".to_owned()),
            ),
            (json!(null), DaemonVersion::Unrecorded),
            (json!(7), DaemonVersion::Unrecorded),
        ];
        for (recorded, expected) in table {
            let document = json!({"ready": true, "last_updated": NOW, "version": recorded});
            let found = health(&document).map(|health| health.version);
            assert_eq!(
                found,
                Some(expected),
                "version {recorded}: another commit of one release is another binary"
            );
        }
        let absent = json!({"ready": true, "last_updated": NOW});
        assert_eq!(
            health(&absent).map(|health| health.version),
            Some(DaemonVersion::Unrecorded),
            "a file with no version key comes from a binary that wrote none"
        );
    }

    #[test]
    fn a_write_outside_of_the_fresh_window_is_stale_with_its_age() {
        let stale = |age_secs| LastWrite::Stale {
            age_secs: Some(age_secs),
        };
        let table = [
            (NOW, LastWrite::Fresh),
            (NOW - 20, LastWrite::Fresh),
            (NOW - 21, stale(21)),
            (NOW - 172_800, stale(172_800)),
            (NOW + 20, LastWrite::Fresh),
            (NOW + 3600, stale(3600)),
        ];
        for (written, expected) in table {
            let document = json!({"ready": true, "last_updated": written, "version": BINARY});
            assert_eq!(
                health(&document).map(|health| health.last_write),
                Some(expected),
                "a write at now{:+}: the window is 2 refreshes of 10 s, in both directions",
                written - NOW
            );
        }
        let untimed = json!({"ready": true, "version": BINARY});
        assert_eq!(
            health(&untimed).map(|health| health.last_write),
            Some(LastWrite::Stale { age_secs: None }),
            "a ready file with no time proves no write"
        );
    }

    #[test]
    fn only_a_stale_write_gives_a_silence_line_and_it_names_the_process() {
        let fresh = json!({"ready": true, "last_updated": NOW, "version": BINARY});
        assert_eq!(
            health(&fresh).and_then(|health| health.silence(4703)),
            None,
            "a daemon that writes needs no line"
        );
        let stale = json!({"ready": true, "last_updated": NOW - 172_800, "version": BINARY});
        let line = health(&stale)
            .and_then(|health| health.silence(4703))
            .expect("a daemon 2 days without a write is silent");
        assert!(
            line.contains("172800 s") && line.contains("kill -9 4703"),
            "the line gives the age and the one stop that works on a held event loop, got {line}"
        );
    }

    #[test]
    fn only_another_version_gives_a_gap_line_and_it_names_both_versions() {
        let same = json!({"ready": true, "last_updated": NOW, "version": BINARY});
        assert_eq!(
            health(&same).and_then(|health| health.version_gap(BINARY)),
            None,
            "the same binary needs no restart"
        );
        let old =
            json!({"ready": true, "last_updated": NOW, "version": "0.19.1 (a33cc7f4 dirty:true)"});
        let line = health(&old)
            .and_then(|health| health.version_gap(BINARY))
            .expect("a daemon started by an older release keeps that code until a restart");
        assert!(
            line.contains("0.19.1 (a33cc7f4 dirty:true)") && line.contains(BINARY),
            "the reader sees which binary the daemon has and which one it would get, got {line}"
        );
        let unrecorded = json!({"ready": true, "last_updated": NOW});
        let unrecorded_line = health(&unrecorded)
            .and_then(|health| health.version_gap(BINARY))
            .expect("no recorded version is a gap");
        assert!(
            unrecorded_line.contains("records no version"),
            "the line does not invent a version that the file does not hold, got {unrecorded_line}"
        );
    }
}

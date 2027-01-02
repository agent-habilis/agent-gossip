use std::path::Path;

use anyhow::Result;
use habilis_network::runtime::tuning;
use tokio::sync::oneshot;

use super::args::ReadyOpts;
use super::print_ready_identity::print_ready_identity;
use super::start_failure;

/// The longest state file a check reads. A daemon writes a few hundred bytes;
/// a longer file is not buffered, and the check finds it not ready.
const MAX_STATE_FILE_BYTES: u64 = 64 * 1024;

/// A state file that `wait_for_ready` saw report a fresh `ready: true`, as
/// that one read found it. Only `wait_for_ready` builds one, and every field
/// comes from the document that passed the check: a read after it could find
/// the file of another daemon that has since written over it.
pub(crate) struct ReadyStateFile {
    document: serde_json::Value,
}

impl ReadyStateFile {
    /// A text field of the state file, such as `gossip`, `nickname` or `pubkey`.
    pub(crate) fn field(&self, key: &str) -> Option<&str> {
        self.document.get(key).and_then(serde_json::Value::as_str)
    }

    /// The stable member key in hex, or `null`: a file with no key proves no member.
    pub(super) fn member(&self) -> serde_json::Value {
        self.field("member")
            .map_or(serde_json::Value::Null, Into::into)
    }

    pub(super) fn pid(&self) -> Option<u32> {
        let pid = self.document.get("pid").and_then(serde_json::Value::as_u64);
        pid.and_then(|pid| u32::try_from(pid).ok())
    }
}

/// Which daemon's `ready: true` a wait takes.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Writer {
    /// Whichever daemon serves through the file: a caller that names a file, not a process.
    Any,
    /// The daemon with this pid. A daemon killed a moment ago leaves a `ready: true` that is still
    /// fresh, and a launcher that waits for its own child must not take it.
    Pid(u32),
}

impl Writer {
    fn wrote(self, document: &serde_json::Value) -> bool {
        match self {
            Writer::Any => true,
            Writer::Pid(pid) => {
                document.get("pid").and_then(serde_json::Value::as_u64) == Some(u64::from(pid))
            }
        }
    }
}

/// What 1 check of the state file found.
enum Check {
    /// A fresh `ready: true` that the awaited writer wrote, in the document read.
    Ready(serde_json::Value),
    /// The error of a start that failed: it will never serve.
    Failed(String),
    /// Not ready yet, or unreadable for now: the daemon may be mid-overwrite.
    NotYet,
}

/// Block until `state_file` reports a fresh `ready: true` that `writer` wrote,
/// or fail at the deadline. The wait behind the `ready` gate, `poll
/// --state-file` and `--detach`.
pub(crate) async fn wait_for_ready(
    state_file: &Path,
    writer: Writer,
    timeout_secs: u64,
) -> Result<ReadyStateFile> {
    // Saturating add: an absurd `--timeout-secs` must not panic the gate
    // (`Instant + Duration` panics on overflow); clamp to a far-future
    // deadline instead.
    let now = tokio::time::Instant::now();
    let began = start_failure::now_secs();
    let deadline = now
        .checked_add(std::time::Duration::from_secs(timeout_secs))
        .unwrap_or_else(|| now + tuning::READY_MAX);
    loop {
        let Ok(Ok(check)) =
            tokio::time::timeout_at(deadline, check_off_runtime(state_file, writer, began)).await
        else {
            anyhow::bail!(
                "daemon at {} not ready within {timeout_secs}s",
                state_file.display()
            );
        };
        match check {
            Check::Ready(document) => return Ok(ReadyStateFile { document }),
            // A start that failed will never serve: say why now, not at the deadline. A daemon
            // that is killed or panics leaves no such error, and the wait runs to its limit.
            Check::Failed(reason) => anyhow::bail!(
                "the daemon at {} ended before it was ready: {reason}",
                state_file.display()
            ),
            Check::NotYet => {}
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!(
                "daemon at {} not ready within {timeout_secs}s",
                state_file.display()
            );
        }
        tokio::time::sleep(tuning::READY_POLL_INTERVAL).await;
    }
}

/// Check the state file on a plain thread. A file on a mount that hangs blocks its read with no end, and the
/// runtime waits for its blocking tasks when it drops, so a read in its pool would keep the process from
/// exiting. A plain thread dies with the process.
fn check_off_runtime(state_file: &Path, writer: Writer, began: u64) -> oneshot::Receiver<Check> {
    let path = state_file.to_path_buf();
    let (sender, receiver) = oneshot::channel();
    std::thread::spawn(move || {
        let check = match read_document(&path) {
            Ok(document) => check(document, writer, began),
            Err(error) => {
                // A persistent error (a bad path) can't heal and spins to the deadline, so it is
                // logged for the cause to be found.
                tracing::debug!(%error, path = %path.display(), "agent-gossip ready: state-file read failed; retrying");
                Check::NotYet
            }
        };
        let _ = sender.send(check);
    });
    receiver
}

/// The 1 read of a check: readiness, writer and a failed start are all judged on this one document,
/// so an overwrite between 2 reads cannot pair the `ready` of one daemon with the pid of another. A
/// caller names the file, so a link to it is followed. A missing file reads as `null`.
fn read_document(path: &Path) -> std::io::Result<serde_json::Value> {
    use std::io::Read as _;

    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(serde_json::Value::Null);
        }
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_STATE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_err(std::io::Error::other)? > MAX_STATE_FILE_BYTES {
        return Err(std::io::Error::other("the state file is past its size cap"));
    }
    serde_json::from_slice(&bytes).map_err(std::io::Error::other)
}

fn check(document: serde_json::Value, writer: Writer, began: u64) -> Check {
    let ready = document.get("ready").and_then(serde_json::Value::as_bool) == Some(true);
    let last_updated = document
        .get("last_updated")
        .and_then(serde_json::Value::as_u64);
    if ready {
        // Another daemon's `ready: true` is not ready yet for this wait, and no failure either.
        let fresh = last_updated.is_some_and(ready_is_fresh);
        return if fresh && writer.wrote(&document) {
            Check::Ready(document)
        } else {
            Check::NotYet
        };
    }
    start_failure::failure_of(&document, began).map_or(Check::NotYet, Check::Failed)
}

pub(super) fn ready_is_fresh(last_updated: u64) -> bool {
    is_fresh_at(
        last_updated,
        habilis_network::protocol::UnixSecs::now().as_secs(),
    )
}

/// True when a `ready: true` state-file write is recent enough to trust —
/// `last_updated` within `READY_FRESH` of `now` in *either* direction. A
/// live daemon refreshes `last_updated` every `STATE_REFRESH`, so a value
/// older than the window means the writer is gone (e.g. a leftover file from a
/// daemon killed by SIGKILL). A value far in the *future* is equally
/// untrustworthy — a stale file whose age only looks recent because the wall
/// clock stepped backward (NTP correction, VM restore) — so it is rejected
/// too. A Unix time is non-negative, so the `i64` math below cannot
/// underflow into the past.
pub(super) fn is_fresh_at(last_updated: u64, now: i64) -> bool {
    let last_updated = i64::try_from(last_updated).unwrap_or(i64::MAX);
    let skew = now - last_updated; // >0: file is in the past; <0: in the future
    let window = i64::try_from(tuning::READY_FRESH.as_secs()).unwrap_or(i64::MAX);
    skew.abs() <= window
}

/// Block until the daemon's `--state-file` reports it is *freshly* serving
/// (the `ready` flag is `true` and `last_updated` is recent), then exit 0.
/// Prints `{mesh,name,nickname}` on success, so the gate doubles as the
/// identity read instead of the caller parsing the file. Times out non-zero.
///
/// Robustness: a missing, unreadable, malformed, or stale-but-not-yet-ready
/// file is "not ready yet, keep polling" — only the deadline fails the gate.
/// This tolerates a half-written or old-schema file the daemon is about to
/// atomically overwrite, and the freshness check rejects a `ready: true`
/// left behind by a prior daemon that was killed with SIGKILL.
pub(super) async fn ready(options: ReadyOpts) -> Result<()> {
    let ReadyOpts {
        state_file,
        timeout_secs,
    } = options;
    let ready = wait_for_ready(&state_file, Writer::Any, timeout_secs).await?;
    print_ready_identity(&ready);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    use crate::cli::start_failure;

    #[tokio::test]
    async fn a_start_that_failed_ends_the_wait_at_once_with_its_error() {
        let dir = std::env::temp_dir().join(format!("ready-failed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the temp dir is writable");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("the temp dir is owned by this user");
        let state_file = dir.join("session.json");
        let text = "max connections is 4: the lowest value is 8 (the default is 16)";
        start_failure::record(&state_file, &anyhow::anyhow!(text));

        let started = Instant::now();
        let outcome = super::wait_for_ready(&state_file, super::Writer::Any, 5).await;
        let waited = started.elapsed();

        let error = outcome
            .err()
            .expect("a daemon that never served is not ready");
        assert!(
            waited < Duration::from_secs(2),
            "ready must not wait its 5 s limit for a daemon that already ended: waited {waited:?}"
        );
        assert!(
            error.to_string().contains(text),
            "the error of the failed start reaches the caller: {error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_wait_for_one_daemon_does_not_take_the_ready_of_another() {
        let dir = std::env::temp_dir().join(format!("ready-writer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the temp dir is writable");
        let state_file = dir.join("session.json");
        let snapshot = serde_json::json!({
            "ready": true,
            "last_updated": start_failure::now_secs(),
            "pid": 41,
        });
        std::fs::write(&state_file, snapshot.to_string()).expect("the temp dir is writable");

        let other = super::wait_for_ready(&state_file, super::Writer::Pid(42), 1).await;
        let own = super::wait_for_ready(&state_file, super::Writer::Pid(41), 1).await;
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            other.is_err(),
            "a fresh ready left by a killed daemon is not the new child's"
        );
        assert!(own.is_ok(), "the daemon that wrote it is ready");
    }

    /// The fields of a ready file are the ones the check passed: a daemon that writes over the file
    /// after the check does not change what the caller prints.
    #[tokio::test]
    async fn the_identity_is_the_document_that_passed_the_check() {
        let dir = std::env::temp_dir().join(format!("ready-document-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the temp dir is writable");
        let state_file = dir.join("session.json");
        let snapshot = serde_json::json!({
            "ready": true,
            "last_updated": start_failure::now_secs(),
            "pid": 41,
            "nickname": "first",
            "member": "ab12",
        });
        std::fs::write(&state_file, snapshot.to_string()).expect("the temp dir is writable");

        let ready = super::wait_for_ready(&state_file, super::Writer::Pid(41), 1)
            .await
            .expect("pid 41 wrote a fresh ready");
        let later = r#"{"ready": false, "pid": 42, "nickname": "second"}"#;
        std::fs::write(&state_file, later).expect("the temp dir is writable");
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(ready.field("nickname"), Some("first"), "no second read");
        assert_eq!(
            ready.pid(),
            Some(41),
            "the pid is the writer's that was checked"
        );
        assert_eq!(
            ready.member(),
            serde_json::json!("ab12"),
            "so is the member"
        );
    }

    #[test]
    fn a_check_judges_ready_writer_and_failure_on_one_document() {
        let now = start_failure::now_secs();
        let ready_of =
            |pid: u32| serde_json::json!({"ready": true, "last_updated": now, "pid": pid});
        let checks = [
            super::check(ready_of(41), super::Writer::Pid(41), now),
            super::check(ready_of(41), super::Writer::Pid(42), now),
            super::check(
                serde_json::json!({"ready": false, "last_updated": now, "error": "bad port"}),
                super::Writer::Any,
                now,
            ),
            super::check(serde_json::Value::Null, super::Writer::Any, now),
        ];
        assert!(
            matches!(checks[0], super::Check::Ready(_)),
            "its own writer's ready passes"
        );
        assert!(
            matches!(checks[1], super::Check::NotYet),
            "another writer's ready is neither ready nor a failure"
        );
        assert!(
            matches!(&checks[2], super::Check::Failed(reason) if reason == "bad port"),
            "a fresh recorded error ends the wait"
        );
        assert!(
            matches!(checks[3], super::Check::NotYet),
            "no file is not yet ready"
        );
    }

    /// 10 times the cap: the read stops past it, buffers no more, and the file is not ready.
    #[test]
    fn a_state_file_past_the_cap_is_not_read_whole() {
        let dir = std::env::temp_dir().join(format!("ready-huge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the temp dir is writable");
        let state_file = dir.join("session.json");
        let padding = " ".repeat(
            usize::try_from(super::MAX_STATE_FILE_BYTES * 10).expect("640 KiB fits a usize"),
        );
        std::fs::write(&state_file, format!(r#"{{"ready": true{padding}}}"#))
            .expect("the temp dir is writable");
        let read = super::read_document(&state_file);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(read.is_err(), "a file past the cap is refused, not parsed");
    }

    fn keep_opening_for_write(fifo: &std::path::Path) {
        while std::fs::OpenOptions::new().write(true).open(fifo).is_ok() {}
    }

    /// A FIFO with no writer blocks every open for read, as a state file on a mount that hangs does.
    #[tokio::test]
    async fn a_read_that_blocks_ends_at_the_deadline() {
        let dir = std::env::temp_dir().join(format!("ready-blocked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the temp dir is writable");
        let fifo = dir.join("session.json");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo is on PATH on every unix host");
        assert!(made.success(), "a FIFO can be made in the temp dir");

        let outcome = tokio::time::timeout(
            Duration::from_secs(4),
            super::wait_for_ready(&fifo, super::Writer::Any, 1),
        )
        .await;

        // A writer that opens and closes ends each read that blocks, so the test runtime can stop. 1 check
        // opens the file more than once, and each open for write waits for a reader, so a thread of its
        // own opens it until the process exits. The FIFO stays, as a removed path would strand a reader.
        let writer_fifo = fifo.clone();
        std::thread::spawn(move || keep_opening_for_write(&writer_fifo));
        let error = outcome
            .expect("the 1 s deadline ends the wait before the 4 s limit of the test")
            .err()
            .expect("a state file that cannot be read is not ready");
        assert!(
            error.to_string().contains("not ready within"),
            "the deadline names the wait: {error}"
        );
    }
}

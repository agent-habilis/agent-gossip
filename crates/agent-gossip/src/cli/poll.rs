use anyhow::Result;
use habilis_network::protocol::{MeshId, Nickname};
use habilis_network::runtime::tuning;

use super::args::{PollIdentity, PollOpts};
use super::ready_state_file;
use crate::a2a;
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::poll_read::PollRead;
use crate::a2a::surfaced_event;

pub(super) async fn poll(mut options: PollOpts) -> Result<()> {
    // First, so `--max-secs` counts from the process start like the harness
    // clock does, readiness wait included.
    let poll_started = tokio::time::Instant::now();
    if options.watch {
        return ask_for_a_restart().await;
    }
    let identity = options.identity()?;
    let PollOpts {
        after,
        long,
        push,
        settle_secs,
        max_secs,
        ..
    } = options;
    // The state-file form waits for readiness first so a poll can be armed
    // before the daemon has minted its identity.
    let (mesh, nickname) = match identity {
        PollIdentity::StateFile(path) => {
            let ready = ready_state_file::wait_for_ready(
                &path,
                ready_state_file::Writer::Any,
                tuning::READY_MAX.as_secs(),
            )
            .await?;
            let missing = |field: &'static str| {
                anyhow::anyhow!("state file {} carries no {field}", path.display())
            };
            let mesh: MeshId = ready
                .field("gossip")
                .ok_or_else(|| missing("gossip id"))?
                .parse()?;
            let nick: Nickname = ready
                .field("nickname")
                .ok_or_else(|| missing("nickname"))?
                .parse()?;
            (mesh, nick)
        }
        PollIdentity::Session { gossip, nickname } => (gossip, nickname),
    };
    if push {
        return push_once(mesh, &nickname).await;
    }
    let bell_mesh = mesh.to_string();
    let mut bell_lock = None;
    let mut settle = settle_secs.map(std::time::Duration::from_secs);
    let max_duration = max_secs.map(std::time::Duration::from_secs);
    let command = IpcCommand::Poll {
        mesh,
        read: PollRead::new(after, long, false),
    };

    loop {
        // A duplicate bell takes the lock over once the first one exits, so
        // the flag does not go false while this one is still parked.
        if long && bell_lock.is_none() {
            bell_lock = super::bell::acquire(&bell_mesh, nickname.as_str()).await;
        }
        // After the lock, so the bell counts as armed while it settles. The
        // wait stops at `--max-secs`, or a long settle would outlast the bound.
        if let Some(wait) = settle.take() {
            let left = max_duration.map_or(wait, |max| {
                wait.min(max.saturating_sub(poll_started.elapsed()))
            });
            tokio::time::sleep(left).await;
        }
        // A quiet ring that ends the bell before a harness time limit stops
        // it: the same `[]` and exit 0 as any empty ring, so the agent re-arms
        // without a notice. Checked before each new request, never after a
        // response, so a request already parked still delivers its event.
        if max_duration.is_some_and(|max| poll_started.elapsed() >= max) {
            println!("[]");
            return Ok(());
        }
        let started = tokio::time::Instant::now();
        let response = super::send::send(&command, &nickname).await?;
        // An empty response is the daemon closing the connection without
        // writing (shutdown mid-park) — `round_trip` maps that EOF to `""`.
        // Surface it instead of printing a blank line / retrying forever.
        anyhow::ensure!(
            !response.is_empty(),
            "gossip daemon closed the connection without a response (shutting down?)"
        );
        // Clean daemon shutdown: end the poll with the truthful empty batch
        // and exit 0 — re-issuing would hit a socket that is about to vanish.
        // The sentinel is a control response and never reaches stdout. A
        // daemon that dies WITHOUT sending it (crash, SIGKILL) still errors.
        if response == surfaced_event::SHUTDOWN_SENTINEL {
            println!("[]");
            return Ok(());
        }
        // A batch is a JSON array, and a refusal of the daemon is an object.
        if response.starts_with('{') {
            return super::reply::print_reply(&response);
        }
        if !(long && response == "[]") {
            println!("{response}");
            return Ok(());
        }
        // Both empty paths render exactly `[]`. Floor the cycle so a daemon
        // degrading long reads to immediate empties (waiter registry full)
        // can't spin this loop hot — the unchanged cursor re-reads anything
        // that lands during the sleep.
        let min_cycle = tuning::POLL_LONG_MIN_CYCLE;
        if let Some(remaining) = min_cycle.checked_sub(started.elapsed()) {
            tokio::time::sleep(remaining).await;
        }
    }
}

/// One watch request: the daemon answers at once when the session has news, else parks it. A batch
/// is printed with the daemon's task list read after it, so the list holds every task leg of the
/// batch. The shutdown marker and an error are printed as they came, so the plugin tells a stopped
/// daemon from a quiet park. The bell lock is held meanwhile: a watching plugin is the reader
/// `peers` reports.
async fn push_once(mesh: MeshId, nickname: &Nickname) -> Result<()> {
    let _bell_lock = super::bell::acquire(mesh.as_ref(), nickname.as_str()).await;
    let command = IpcCommand::Poll {
        mesh: mesh.clone(),
        read: PollRead::Watch,
    };
    let response = super::send::send(&command, nickname).await?;
    anyhow::ensure!(
        !response.is_empty(),
        "gossip daemon closed the connection without a response (shutting down?)"
    );
    // A refusal and the shutdown notice are objects too, and go out as they are.
    let Some(batch) = response
        .strip_suffix('}')
        .filter(|_| response.starts_with(r#"{"events":"#))
    else {
        println!("{response}");
        return Ok(());
    };
    // Without a list, the plugin keeps the rows it has: an empty one would read as no tasks.
    match task_rows(mesh, nickname).await {
        Some(tasks) => println!(r#"{batch},"tasks":{tasks}}}"#),
        None => println!("{response}"),
    }
    Ok(())
}

/// The answer to `--watch`: a plugin that passes it does not read the answers of `--push`, so its session would get
/// nothing and say nothing. The wait keeps its loop slow.
async fn ask_for_a_restart() -> Result<()> {
    tokio::time::sleep(std::time::Duration::from_millis(
        a2a::tuning::longpoll_max_ms(),
    ))
    .await;
    println!(
        "{}",
        serde_json::json!({ "events": [{
            "event": "events_lost",
            "lost": 0,
            "display": "💬 restart this session: its agent-gossip plugin does not match the program",
        }] })
    );
    Ok(())
}

/// The rows of the daemon's task list, as JSON. `None` when the daemon keeps no list or did not
/// answer.
async fn task_rows(mesh: MeshId, nickname: &Nickname) -> Option<String> {
    let response = super::send::send(&IpcCommand::TaskList { mesh }, nickname)
        .await
        .ok()?;
    let list: serde_json::Value = serde_json::from_str(&response).ok()?;
    let rows = list.get("tasks")?;
    rows.is_array().then(|| rows.to_string())
}

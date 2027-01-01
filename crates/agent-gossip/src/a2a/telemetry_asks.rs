use std::time::Duration;

use habilis_network::embed::{EventLoopState, HandlerCtx};
use habilis_network::protocol::AuthorKey;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::Instant as TokioInstant;

use crate::a2a::a2a_app::{A2aApp, A2aResponder};
use crate::a2a::broadcast_params::{BroadcastA2aCallParams, broadcast_a2a_call};
use crate::a2a::rpc_error::PeerRef;
use crate::a2a::served::TELEMETRY_GET;
use crate::a2a::status_update_params;
use crate::a2a::telemetry_report::{self, LINKS_MAX, PATH_KINDS, TASKS_MAX, TelemetryReport};
use crate::a2a::tuning::POLL_WAITERS_CAP;

/// The most peers that one command asks. The other half of the waiter registry is for real
/// `a2a call`s. The reply names the peers that were asked, so the asker sends the rest again.
pub(crate) const BATCH_MAX: usize = POLL_WAITERS_CAP / 2 - 1;

/// How long the asks of one command wait for their answers, all together.
pub(crate) const ASK_TIMEOUT: Duration = Duration::from_secs(2);

/// Asks that are on their way.
pub(crate) struct TelemetryAsks {
    pending: Vec<(AuthorKey, oneshot::Receiver<Value>)>,
    deadline: TokioInstant,
}

/// Send `mesh/telemetry.get` to each of `keys` that is a live peer.
pub(crate) async fn ask_telemetry(
    keys: Vec<AuthorKey>,
    state: &mut EventLoopState,
    app: &mut A2aApp,
    context: &HandlerCtx<'_>,
) -> TelemetryAsks {
    let room = (POLL_WAITERS_CAP / 2)
        .saturating_sub(app.a2a_waiters.len())
        .min(BATCH_MAX);
    let snapshot = state.roster_snapshot();
    let live: Vec<AuthorKey> = snapshot
        .peers
        .iter()
        .filter(|entry| !entry.quiet)
        .map(|entry| entry.key)
        .collect();
    let deadline = TokioInstant::now() + ASK_TIMEOUT;
    let mut pending = Vec::new();
    for key in chosen(keys, &live, room) {
        let (reply_tx, reply_rx) = oneshot::channel();
        broadcast_a2a_call(
            BroadcastA2aCallParams {
                mesh: context.mesh,
                author: context.author,
                peer: PeerRef::Key(key),
                method: TELEMETRY_GET,
                params: json!({}),
                timeout: ASK_TIMEOUT,
                responder: A2aResponder::Typed(reply_tx),
                file: None,
            },
            state,
            app,
            context.sender,
        )
        .await;
        pending.push((key, reply_rx));
    }
    TelemetryAsks { pending, deadline }
}

/// The live ones of `keys`, as many as there is room for.
fn chosen(keys: Vec<AuthorKey>, live: &[AuthorKey], room: usize) -> Vec<AuthorKey> {
    let live_keys = keys.into_iter().filter(|key| live.contains(key));
    live_keys.take(room).collect()
}

impl TelemetryAsks {
    /// Answer the command once the peers did, on a task of its own: the event loop must not wait.
    pub(crate) fn answer(self, resp_tx: oneshot::Sender<String>) {
        let Self { pending, deadline } = self;
        tokio::spawn(async move {
            let asked: Vec<AuthorKey> = pending.iter().map(|(key, _)| *key).collect();
            let peers = answered(pending, deadline).await;
            let reply = json!({ "ok": true, "asked": asked, "peers": peers });
            let _ = resp_tx.send(reply.to_string());
        });
    }
}

async fn answered(
    pending: Vec<(AuthorKey, oneshot::Receiver<Value>)>,
    deadline: TokioInstant,
) -> Vec<Value> {
    let mut peers = Vec::new();
    for (key, reply_rx) in pending {
        let reply = tokio::time::timeout_at(deadline, reply_rx).await;
        let report = reply.ok().and_then(Result::ok);
        let report = report.as_ref().and_then(report_of);
        peers.extend(report.map(|report| json!({ "key": key, "report": report })));
    }
    peers
}

/// The report of a reply, cut to what one report may hold. An error or another shape gives none.
fn report_of(reply: &Value) -> Option<TelemetryReport> {
    let result = reply.get("result")?;
    let mut report: TelemetryReport = serde_json::from_value(result.clone()).ok()?;
    report.cut |= report.tasks.len() > TASKS_MAX;
    report.tasks.truncate(TASKS_MAX);
    report.links.truncate(LINKS_MAX);
    // A member writes its own reply, so each field is held to what a daemon of this kind sends.
    report
        .tasks
        .retain(|task| telemetry_report::is_digest(&task.digest));
    for task in &mut report.tasks {
        let label = status_update_params::clean_label(&task.label);
        task.label = status_update_params::label_or_data(label);
    }
    for link in &mut report.links {
        link.paths.truncate(PATH_KINDS);
    }
    Some(report)
}

#[cfg(test)]
mod tests {
    use habilis_network::protocol::AuthorKey;
    use serde_json::json;

    use crate::a2a::tuning::TASK_LABEL_MAX_CHARS;

    #[test]
    fn the_asks_stop_at_the_room_and_pass_over_a_peer_that_is_not_live() {
        let key = |byte: u8| AuthorKey::from([byte; 32]);
        let keys = vec![key(1), key(2), key(3), key(4)];
        let live = [key(1), key(3), key(4)];
        let two = super::chosen(keys.clone(), &live, 2);
        assert_eq!(two, [key(1), key(3)], "2 gets no ask, so 3 takes its place");
        assert!(super::chosen(keys, &live, 0).is_empty(), "a full registry");
    }

    #[test]
    fn a_label_of_control_characters_only_still_describes_the_task() {
        let task = json!({"digest": "0123456789abcdef0123456789abcdef",
            "peer": AuthorKey::from([7; 32]), "role": "worker", "state": "TASK_STATE_WORKING",
            "review": false, "overdue": false, "waiting": "nobody", "percent": null,
            "age_secs": 1, "label": "\u{1}\u{2}"});
        let reply = json!({"result": {"tasks": [task], "cut": false, "links": []}});
        let report = super::report_of(&reply).expect("a reply of this shape");
        assert_eq!(
            report.tasks[0].label, "data",
            "a task always has a description"
        );
    }

    #[test]
    fn a_report_is_cut_to_what_one_node_would_tell() {
        let key = AuthorKey::from([7; 32]);
        let task = |digest: &str| {
            json!({"digest": digest, "peer": key, "role": "worker", "state": "TASK_STATE_WORKING",
                "review": false, "overdue": false, "waiting": "nobody", "percent": null,
                "age_secs": 1, "label": "x".repeat(TASK_LABEL_MAX_CHARS * 10)})
        };
        let good = "0123456789abcdef0123456789abcdef";
        let tasks = [
            task(good),
            task("short"),
            task(&"g".repeat(32)),
            task(&good.repeat(2)),
        ];
        let links = json!([{"peer": key, "paths": vec!["udp"; 1000]}]);
        let report =
            super::report_of(&json!({"result": {"tasks": tasks, "cut": false, "links": links}}))
                .expect("a reply of this shape");
        let digests: Vec<&str> = report.tasks.iter().map(|row| row.digest.as_str()).collect();
        assert_eq!(digests, [good], "a digest is 32 hex digits");
        assert_eq!(
            report.tasks[0].label.len(),
            TASK_LABEL_MAX_CHARS,
            "a member is not trusted"
        );
        assert_eq!(report.links[0].paths.len(), 3, "there are 3 kinds of path");
    }
}

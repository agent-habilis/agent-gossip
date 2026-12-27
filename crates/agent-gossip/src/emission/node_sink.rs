use std::sync::Arc;

use habilis_network::embed::HeldByEarlierRun;

use super::{Output, PingPeer, ReadyParams, StateChangedParams};

/// The lines of a start that waits for an earlier daemon, by what that daemon holds. A `--detach` launcher reads
/// them from the stderr of its daemon.
const WAITS_ON_STATE_FILE: &str = "waits for the earlier daemon on this state file to end";
const WAITS_ON_NICKNAME: &str = "waits for the earlier daemon of this nickname to end";

pub(crate) fn wait_line(held: HeldByEarlierRun) -> &'static str {
    if held == HeldByEarlierRun::StateFile {
        WAITS_ON_STATE_FILE
    } else {
        WAITS_ON_NICKNAME
    }
}

pub(crate) fn is_wait_line(line: &str) -> bool {
    line == WAITS_ON_STATE_FILE || line == WAITS_ON_NICKNAME
}

/// The app renders the engine's generic
/// [`NodeEvent`](habilis_network::embed::NodeEvent)s by mapping each onto the
/// existing `Output` method, so the stdout JSON and tap forms stay
/// byte-identical. This seam lets the engine emit surfacings without naming the
/// concrete `Output`.
impl habilis_network::embed::NodeSink for Output {
    fn emit(&self, event: habilis_network::embed::NodeEvent) {
        use habilis_network::embed::NodeEvent;
        match event {
            // Bare identity: startup diagnostics (the `--a2a-serve` port)
            // are ours, not the engine's, and are spliced in by
            // `StartupSink` for the paths that have them. Reached directly only
            // by a session with none.
            NodeEvent::Ready {
                mesh,
                name,
                nickname,
            } => self.ready(ReadyParams {
                mesh: &mesh,
                name: &name,
                nickname: &nickname,
                a2a_port: None,
            }),
            NodeEvent::Info(message) => self.info(&message),
            NodeEvent::Error(message) => self.error(&message),
            NodeEvent::NicknameHeld(refusal) => self.nickname_held(&refusal),
            NodeEvent::PeerTimeout {
                nickname,
                key,
                last_seen_secs_ago,
            } => self.peer_timeout(&nickname, &key, last_seen_secs_ago),
            NodeEvent::PeerReturn { nickname, key } => self.peer_return(&nickname, &key),
            NodeEvent::Presence { message, peer, .. } => self.print_presence(&message, &peer),
            NodeEvent::PingReport { peers, known } => self.ping_report(
                peers
                    .into_iter()
                    .map(|(nickname, rtt_ms)| PingPeer { nickname, rtt_ms })
                    .collect(),
                known,
            ),
            NodeEvent::StateChanged {
                channel,
                event,
                document,
                is_self,
            } => self.state_changed(StateChangedParams {
                channel,
                event: &event,
                document: &Arc::new(document),
                is_self,
            }),
            NodeEvent::Superseded { nickname, run } => {
                self.superseded(nickname.as_str(), run, None);
            }
            NodeEvent::WaitsForEarlierRun { held } => self.info(wait_line(held)),
            NodeEvent::JoinStalled { cause, topic } => self.join_stalled(cause, topic),
            _ => {}
        }
    }
}

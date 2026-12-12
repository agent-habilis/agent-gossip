use habilis_network::protocol::Nickname;
use tokio::sync::oneshot;
use tokio::sync::oneshot::error::TryRecvError;

/// IPC pings that wait on 1 round at most. When full, a new waiter is refused, not queued: each
/// waiter is an open IPC request, and a client that floods pings gets an error back at once.
pub(crate) const MAX_PING_WAITERS: usize = 64;

/// The ping round that an IPC `ping { wait: true }` armed, while it runs. The engine keeps 1 round with
/// 1 responder, and arming a new round drops the responder of the old one. So a ping that comes while
/// this round runs joins it instead of arming its own, and every waiter gets the same reply.
///
/// The engine answers the round on the event loop, and the loop settles it here, on the same thread,
/// before it serves the next request: a round that ended is never taken for one that runs.
#[derive(Default)]
pub(crate) struct WaitedPingRound {
    round: Option<ArmedRound>,
}

struct ArmedRound {
    rows: oneshot::Receiver<Vec<(Nickname, u64)>>,
    render: fn(Vec<(Nickname, u64)>) -> String,
    canceled: String,
    waiters: Vec<oneshot::Sender<String>>,
}

impl WaitedPingRound {
    /// Whether a waited round runs now. It settles first, so a round the engine just ended answers its
    /// waiters and does not count.
    pub(crate) fn runs(&mut self) -> bool {
        self.settle();
        self.round.is_some()
    }

    /// Track a round that was just armed. Its RTT rows come on `rows`, `render` makes the reply, and
    /// `canceled` is the reply when the engine drops the round.
    pub(crate) fn arm(
        &mut self,
        rows: oneshot::Receiver<Vec<(Nickname, u64)>>,
        render: fn(Vec<(Nickname, u64)>) -> String,
        canceled: String,
    ) {
        if let Some(old) = self.round.take() {
            let reply = old.canceled.clone();
            old.answer_all(&reply);
        }
        self.round = Some(ArmedRound {
            rows,
            render,
            canceled,
            waiters: Vec::new(),
        });
    }

    /// Add `responder` to the round in flight. With no round, or with [`MAX_PING_WAITERS`] waiting,
    /// it is answered `refused` at once.
    pub(crate) fn join(&mut self, responder: oneshot::Sender<String>, refused: String) {
        match self.round.as_mut() {
            Some(round) if round.waiters.len() < MAX_PING_WAITERS => round.waiters.push(responder),
            Some(_) | None => {
                let _ = responder.send(refused);
            }
        }
    }

    /// Answer the waiters of a round that the engine ended or dropped. The event loop calls it on
    /// each turn.
    pub(crate) fn settle(&mut self) {
        let Some(round) = self.round.as_mut() else {
            return;
        };
        let reply = match round.rows.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(rows) => (round.render)(rows),
            Err(TryRecvError::Closed) => round.canceled.clone(),
        };
        if let Some(ended) = self.round.take() {
            ended.answer_all(&reply);
        }
    }
}

impl ArmedRound {
    fn answer_all(self, reply: &str) {
        for waiter in self.waiters {
            let _ = waiter.send(reply.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use habilis_network::protocol::Nickname;
    use tokio::sync::oneshot;
    use tokio::sync::oneshot::error::TryRecvError;

    use super::{MAX_PING_WAITERS, WaitedPingRound};

    fn render(rows: Vec<(Nickname, u64)>) -> String {
        let cells: Vec<String> = rows
            .into_iter()
            .map(|(nickname, rtt)| format!("{nickname}:{rtt}"))
            .collect();
        cells.join(",")
    }

    fn armed() -> (WaitedPingRound, oneshot::Sender<Vec<(Nickname, u64)>>) {
        let mut round = WaitedPingRound::default();
        let (rows_tx, rows_rx) = oneshot::channel();
        round.arm(rows_rx, render, "canceled".to_owned());
        (round, rows_tx)
    }

    #[test]
    fn two_waiters_of_one_round_get_the_same_reply() {
        let (mut round, rows_tx) = armed();
        assert!(round.runs(), "a round whose rows are not in yet still runs");
        let (first_tx, mut first_rx) = oneshot::channel();
        let (second_tx, mut second_rx) = oneshot::channel();
        round.join(first_tx, "refused".to_owned());
        round.join(second_tx, "refused".to_owned());
        rows_tx
            .send(Vec::new())
            .expect("the round still holds the receiver");
        round.settle();
        assert_eq!(
            first_rx
                .try_recv()
                .expect("settle answers each waiter at once"),
            "",
            "the first waiter gets the rendered rows of the round"
        );
        assert_eq!(
            second_rx
                .try_recv()
                .expect("settle answers each waiter at once"),
            "",
            "a joined waiter gets the same reply, not a canceled round"
        );
    }

    #[test]
    fn a_round_the_engine_just_ended_does_not_run() {
        let (mut round, rows_tx) = armed();
        let (waiter_tx, mut waiter_rx) = oneshot::channel();
        round.join(waiter_tx, "refused".to_owned());
        rows_tx
            .send(Vec::new())
            .expect("the round still holds the receiver");
        assert!(
            !round.runs(),
            "the next ping must arm a new round, not join one whose rows are in"
        );
        assert_eq!(
            waiter_rx
                .try_recv()
                .expect("runs settles the ended round first"),
            "",
            "the waiter of the ended round still gets its rows"
        );
    }

    #[test]
    fn a_round_dropped_by_the_engine_answers_canceled() {
        let (mut round, rows_tx) = armed();
        let (waiter_tx, mut waiter_rx) = oneshot::channel();
        round.join(waiter_tx, "refused".to_owned());
        drop(rows_tx);
        assert!(!round.runs(), "a round whose responder is gone is over");
        assert_eq!(
            waiter_rx
                .try_recv()
                .expect("runs settles the dropped round first"),
            "canceled",
            "a dropped round must not leave the waiter hanging"
        );
    }

    #[test]
    fn waiters_past_the_cap_are_refused() {
        let (mut round, _rows_tx) = armed();
        let mut receivers = Vec::new();
        for _ in 0..MAX_PING_WAITERS * 10 {
            let (waiter_tx, waiter_rx) = oneshot::channel();
            round.join(waiter_tx, "refused".to_owned());
            receivers.push(waiter_rx);
        }
        let replies: Vec<Result<String, TryRecvError>> = receivers
            .iter_mut()
            .map(oneshot::Receiver::try_recv)
            .collect();
        let refused = replies
            .iter()
            .filter(|reply| matches!(reply.as_deref(), Ok("refused")))
            .count();
        assert_eq!(
            refused,
            MAX_PING_WAITERS * 9,
            "a flood of pings past the cap is answered at once, and the round holds only the cap"
        );
    }
}

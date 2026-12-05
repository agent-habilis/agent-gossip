use habilis_network::protocol::Nickname;
use tokio::sync::{oneshot, watch};

/// The ping round that an IPC `ping { wait: true }` armed, while it runs. The engine keeps 1 round with
/// 1 responder, and arming a new round drops the responder of the old one. So a second waiting ping
/// joins the round in flight instead of arming its own, and every waiter gets the same reply. It
/// holds 1 round at most: the bound of the waiters is the bound of the IPC requests in flight.
#[derive(Default)]
pub(crate) struct WaitedPingRound {
    reply: Option<watch::Receiver<Option<String>>>,
}

impl WaitedPingRound {
    /// Whether a waited round runs now: its reply is not in yet and its sender still lives.
    pub(crate) fn runs(&self) -> bool {
        let Some(reply) = self.reply.as_ref() else {
            return false;
        };
        let reply_pending = reply.borrow().is_none();
        reply_pending && reply.has_changed().is_ok()
    }

    /// Track a round that was just armed. Its RTT rows come on `rows`, and `render` makes the reply.
    pub(crate) fn arm(
        &mut self,
        rows: oneshot::Receiver<Vec<(Nickname, u64)>>,
        render: fn(Vec<(Nickname, u64)>) -> String,
    ) {
        let (sender, receiver) = watch::channel(None);
        tokio::spawn(async move {
            if let Ok(rows) = rows.await {
                let _ = sender.send(Some(render(rows)));
            }
        });
        self.reply = Some(receiver);
    }

    /// Answer `responder` with the reply of the round in flight, or with `canceled` if the round
    /// ends with no reply.
    pub(crate) fn join(&self, responder: oneshot::Sender<String>, canceled: String) {
        let Some(mut reply) = self.reply.clone() else {
            let _ = responder.send(canceled);
            return;
        };
        tokio::spawn(async move {
            let answer = match reply.wait_for(Option::is_some).await {
                Ok(value) => value.clone().unwrap_or(canceled),
                Err(_) => canceled,
            };
            let _ = responder.send(answer);
        });
    }
}

#[cfg(test)]
mod tests {
    use habilis_network::protocol::Nickname;
    use tokio::sync::oneshot;

    use super::WaitedPingRound;

    fn render(rows: Vec<(Nickname, u64)>) -> String {
        let cells: Vec<String> = rows
            .into_iter()
            .map(|(nickname, rtt)| format!("{nickname}:{rtt}"))
            .collect();
        cells.join(",")
    }

    #[tokio::test]
    async fn two_waiters_of_one_round_get_the_same_reply() {
        let mut round = WaitedPingRound::default();
        let (rows_tx, rows_rx) = oneshot::channel();
        round.arm(rows_rx, render);
        assert!(round.runs(), "a round whose reply is not in yet still runs");
        let (first_tx, first_rx) = oneshot::channel();
        let (second_tx, second_rx) = oneshot::channel();
        round.join(first_tx, "canceled".to_owned());
        round.join(second_tx, "canceled".to_owned());
        rows_tx
            .send(Vec::new())
            .expect("the round task still waits for the rows");
        assert_eq!(
            first_rx.await.expect("the join task answers"),
            "",
            "the first waiter gets the rendered rows of the round"
        );
        assert_eq!(
            second_rx.await.expect("the join task answers"),
            "",
            "a joined waiter gets the same reply, not a canceled round"
        );
        assert!(!round.runs(), "a round with its reply in is over");
    }

    #[tokio::test]
    async fn a_round_dropped_by_the_engine_answers_canceled() {
        let mut round = WaitedPingRound::default();
        let (rows_tx, rows_rx) = oneshot::channel();
        round.arm(rows_rx, render);
        let (waiter_tx, waiter_rx) = oneshot::channel();
        round.join(waiter_tx, "canceled".to_owned());
        drop(rows_tx);
        assert_eq!(
            waiter_rx.await.expect("the join task answers"),
            "canceled",
            "a dropped round must not leave the waiter hanging"
        );
        assert!(!round.runs(), "a round whose sender is gone is over");
    }
}

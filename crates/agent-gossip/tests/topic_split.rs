//! Topic split-brain regression, in-process over the real event loop + iroh
//! mesh (`InProcNode`): two members join the same topic **simultaneously**, so
//! both probe the shared seed-derived rendezvous before either has bound it,
//! and both claim the beacon (each same-id co-host captures its own bootstrap
//! dial). The holder's periodic ask, which member serves
//! the rendezvous, must merge them: a holder yields to a lower rival and claims again
//! against a higher one, and it never releases its beacon while it asks.
//!
//! Own integration binary: the process-global `Tuning` is a `OnceLock`, and
//! this suite needs the heal cadence collapsed to seconds plus the
//! `topic_mdns_only` lane (public-shaped rendezvous, LAN-only reach — CI has
//! no public relay, and the narrowed config also derives a topic id no
//! production peer on the same string can land in).

use std::time::{Duration, Instant};

use agent_gossip_test_fixtures as common;
use common::{InProcNode, MSG_TIMEOUT};
use habilis_network::runtime::tuning::{Tuning, init, mdns_service_for_test};

/// Serialize the two tests (the fixtures' `serial_guard` is a sync guard that
/// can't be held across `await`): each spawns real mDNS responders and probes
/// with second-scale budgets, and running them concurrently on one host
/// starves both convergences past their deadlines.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn init_short_tuning() {
    // Surface the daemon's tracing under `RUST_LOG=…` when debugging a
    // convergence failure; a no-op (Err) when a subscriber is already set.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();
    // Probe budget self-clamps to min(HEAL_PROBE, heal_interval);
    // keep it at the full 5s — an mDNS resolve of the rendezvous id
    // takes a query round, and a too-short probe re-binds a duplicate.
    let mut tuning = Tuning::DEFAULTS.heal_interval(Duration::from_secs(5));
    tuning.topic_mdns_only = true;
    // A node of another process on the LAN takes no part in this run.
    let run: u64 = rand::random();
    tuning.mdns_service = Some(format!("ag-test-{run:x}").leak());
    init(tuning);
    // The first test of this process sets the tuning, so the name can be the one of the other test.
    assert!(
        mdns_service_for_test().is_some(),
        "the tuning of this process has no mDNS service of its own"
    );
}

/// Each node writes its own meta entry, then waits until each node holds the entry of the other,
/// within `deadline`. Split-merge convergence spans several asks of the holders, which is longer than the
/// fixed `MSG_TIMEOUT` of the fixtures.
async fn await_entries_bounded(left: &InProcNode, right: &InProcNode, deadline: Duration) {
    left.meta_merge(serde_json::json!({ "nickname": left.nickname }))
        .await;
    right
        .meta_merge(serde_json::json!({ "nickname": right.nickname }))
        .await;
    let until = Instant::now() + deadline;
    loop {
        let left_doc = left.meta_get().await;
        let left_crossed = common::meta_slot_of(&left_doc, &right.nickname).is_some();
        let right_doc = right.meta_get().await;
        let crossed: bool =
            left_crossed && common::meta_slot_of(&right_doc, &left.nickname).is_some();
        if crossed {
            return;
        }
        assert!(
            Instant::now() < until,
            "the two topic joiners never merged within {deadline:?}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Convergence budget. A quiet run crosses the entries in ~15-25s. With the heal interval at 5 s,
/// the engine model ends a contest of 2 holders within 4 periods (20 s), or within 7 periods (35 s)
/// when a holder acts on the answer of the period before. This suite keeps the probe budget at 5 s,
/// equal to the period, so that case is the expected one here. The regraft of the overlay comes
/// on top of both numbers. 75s holds over both, and a host that simply cannot converge (no working
/// multicast) burns 150s of CI proving it: 2 tests of 75s.
const MERGE_BUDGET: Duration = Duration::from_secs(75);

/// `false` (plus a loud note) when this host cannot send LAN multicast, so the
/// mDNS-only lane is unrunnable here. Returning early would otherwise report a
/// silent pass, so the reason is printed; the CI shard for this binary runs
/// with `--nocapture` to keep that visible in the log.
fn mdns_lane_runnable(test: &str) -> bool {
    if common::mdns_multicast_available() {
        return true;
    }
    eprintln!(
        "SKIP {test}: this host cannot send to the mDNS multicast groups \
         (no route for 224.0.0.251 or ff02::fb), and the topic lane discovers \
         peers only over LAN multicast. Not a product failure — the split-brain \
         regression is simply unverifiable here."
    );
    false
}

/// A topic string no other run (or parallel CI runner on the same LAN — mDNS
/// crosses process and machine boundaries) can collide with.
fn unique_topic() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    format!("topic-split-{}-{nanos}", std::process::id())
}

/// Control for the lane itself: a *staggered* second joiner takes the
/// no-race path (its startup probe finds the first joiner's live beacon and
/// yields), so this converging proves mDNS resolution works in-process —
/// isolating any simultaneous-test failure to the contest/merge logic.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn staggered_topic_joiners_converge() {
    if !mdns_lane_runnable("staggered_topic_joiners_converge") {
        return;
    }
    let _serial = SERIAL.lock().await;
    init_short_tuning();
    let topic = unique_topic();

    let alice = InProcNode::topic(&topic, "stag-alice").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let bob = InProcNode::topic(&topic, "stag-bob").await;
    assert_eq!(
        alice.mesh, bob.mesh,
        "both topic joiners derive the same gossip id"
    );

    // Same bound as the simultaneous test, not the fixture's fixed 60s
    // helper: when host mDNS is slow, even the no-race path may fall back
    // to a duplicate claim repaired by the asks of the holders.
    await_entries_bounded(&alice, &bob, MERGE_BUDGET).await;

    alice.leave().await;
    bob.leave().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_simultaneous_topic_joiners_converge() {
    if !mdns_lane_runnable("two_simultaneous_topic_joiners_converge") {
        return;
    }
    let _serial = SERIAL.lock().await;
    init_short_tuning();
    let topic = unique_topic();

    // Join in the same instant so both startup probes run before either
    // beacon exists — the maximal-race shape of the field failure (two agents
    // told to meet on a topic start within seconds of each other).
    let (mut alice, mut bob) = tokio::join!(
        InProcNode::topic(&topic, "topic-alice"),
        InProcNode::topic(&topic, "topic-bob"),
    );
    assert_eq!(
        alice.mesh, bob.mesh,
        "same string must derive the same gossip id"
    );

    // Convergence = each side holds the other's entry in its meta doc (the
    // 2-peer roster + entry-exchange marker). With no merge, both nodes sit
    // alone in their own overlay and the entries never cross.
    // The merge takes several asks (each holder asks once per heal interval, and a rival
    // answer makes one holder yield or claim again), so the bound is several periods, not one
    // fixture timeout.
    // Generous for a loaded host (the full suite runs other binaries in
    // parallel and a busy machine stretches every mDNS query round); a
    // quiet run converges in ~15-25s.
    await_entries_bounded(&alice, &bob, MERGE_BUDGET).await;

    // And traffic flows across the merged overlay, both directions.
    alice.broadcast("after-merge-a").await;
    assert!(
        bob.wait_body("after-merge-a", MSG_TIMEOUT).await,
        "bob never saw alice's post-merge broadcast"
    );
    bob.broadcast("after-merge-b").await;
    assert!(
        alice.wait_body("after-merge-b", MSG_TIMEOUT).await,
        "alice never saw bob's post-merge broadcast"
    );

    alice.leave().await;
    bob.leave().await;
}

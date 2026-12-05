---
default: patch
---

# Fix clean-leave key cleanup, partitioned cancel replay, stale state-file sweep, and runtime dir isolation

- Clean `agent-gossip leave` removes `<state>.key`, `<state>.run`, and `<state>.run.tmp` once the daemon stops cleanly, provided `<state>.key.lock` is released within 500 ms, no replacement daemon has started, and the state path no longer exists (otherwise the sidecars remain). Crash (`SIGKILL`) and raw `SIGTERM` still keep `.key` and `.run` for restart.
- Partitioned A2A task cancels are re-delivered on peer sync (`on_peer_sync` via unicast `SliceRoot` or `Presence::Alive`/`Joined`) with a 10 s per-task cooldown and non-blocking delivery confirmation (`ReceiptState::Delivered` / `SendVerdict::Delivered`), instead of waiting for a 30 s/120 s keepalive beat.
- Stale state files left by `SIGKILL`ed daemons are swept on `leave`, `session`, and daemon startup (only regular files owned by the current user whose JSON `pid` matches the dead registry record, guarded by `<state>.key.lock`), without touching `.key`/`.run` or `start_failure` snapshots.
- Added `AGENT_GOSSIP_RUNTIME_DIR` (absolute path override) for isolating tests and parallel runs from live user sessions.

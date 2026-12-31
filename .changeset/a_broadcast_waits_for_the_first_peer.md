---
default: major
---

# A broadcast to an empty gossip waits for a peer

A peer that joins now shows the broadcasts that were sent while the gossip was empty: before the
first peer, or after all peers left. The answer says
`waits_for_peer: true` while no peer is there; `SendMessage` over `--a2a-serve` holds it in
`message.metadata`. A `broadcast_dropped` event names each accepted
message that will not arrive, with the reason `no_peer_joined`, `node_left`, `connection_lost` or
`send_failed`. A drop by your own `leave` neither wakes nor pushes to your agent.

Breaking for the Rust API: `MeshSession::broadcast` returns `Accepted`, not `Authored`. The record
is in `message`, with `id`, `waits_for_peer` and `not_reached` beside it.

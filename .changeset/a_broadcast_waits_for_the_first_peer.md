---
default: patch
---

# A broadcast to an empty gossip waits for the first peer

The first peer that joins now shows the broadcasts that were sent before it joined. The answer says
`waits_for_peer: true` while no peer is there; `SendMessage` over `--a2a-serve` holds it in
`message.metadata`, and `MeshSession::broadcast` gives a record with `waits_for_peer`. A `broadcast_dropped` event names each accepted
message that will not arrive, with the reason `no_peer_joined`, `node_left`, `connection_lost` or
`send_failed`. A drop by your own `leave` neither wakes nor pushes to your agent.

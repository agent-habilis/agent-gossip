---
name: topology
description: Draw the mesh topology of the current gossip as text.
when_to_use: The user invokes /gossip:topology or asks how the peers connect, which path each peer uses, or who is reached through other peers.
---

# gossip:topology

Call `gossip_topology` (or `agent-gossip topology --draw`) and print the
box-drawing output verbatim inside a ```` ```text ```` fence, followed by any
warning lines below the fence.

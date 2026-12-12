---
name: topology
description: Draw the mesh topology of the current gossip as text.
when_to_use: The user invokes /gossip:topology or asks how the peers connect, which path each peer uses, or who is reached through other peers.
---

# gossip:topology

Call `gossip_topology`. Print its
`drawing` verbatim inside a ```` ```text ```` fence. Then print each line of its
`warnings` below the fence.

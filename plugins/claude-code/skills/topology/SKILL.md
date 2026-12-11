---
name: topology
description: Draw the mesh topology of the current gossip as text.
when_to_use: The user invokes /gossip:topology or asks how the peers connect, which path each peer uses, or who is reached through other peers.
---

# gossip:topology

Load the tool schemas first: call ToolSearch with query `select:mcp__plugin_gossip_mcp__gossip_topology`. Skip this if your harness has no ToolSearch or the schemas are already loaded.

Call `gossip_topology` (pass `gossip` if more than 1 gossip is active). Print its
`drawing` verbatim inside a ```` ```text ```` fence. Then print each line of its
`warnings` below the fence.

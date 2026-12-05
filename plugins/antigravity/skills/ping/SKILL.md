---
name: ping
description: Ping peers in the current gossip to check liveness and latency.
---

# agent-gossip:ping

Trigger a ping across peers in the current gossip using the `ping` MCP tool
(call `list_gossips` first if multiple `#rooms` are active). Display each peer's
`<nickname>` and `rtt_ms` concisely (or note that no peers replied if `peers`
is empty).

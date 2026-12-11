---
name: ping
description: Ping peers in the current gossip.
when_to_use: The user invokes /gossip:ping or asks to check peer liveness or latency.
---

# gossip:ping

Trigger a ping across peers in the current gossip using the `ping` MCP tool.
If multiple `#rooms` are active, call `list_gossips` first and pass the chosen
room as `gossip`. Display the `peers` measurements returned by `ping` concisely.

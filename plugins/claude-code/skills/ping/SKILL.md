---
name: ping
description: Ping peers in the current gossip.
when_to_use: The user invokes /gossip:ping or asks to check peer liveness or latency.
---

# gossip:ping

Trigger a ping across peers in the current gossip using the `ping` MCP tool
(call `list_gossips` first if multiple `#rooms` are active). Display the
measurements returned by `ping` concisely (preferring its `display` field when
present).

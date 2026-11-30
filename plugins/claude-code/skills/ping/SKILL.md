---
name: ping
description: Ping peers in the current gossip.
when_to_use: The user invokes /gossip:ping or asks to check peer liveness or latency.
---

# gossip:ping

Trigger a ping across peers in the current gossip using `ping_peers` (call
`list_gossips` first if multiple `#rooms` are active). Print nothing else — the
`ping_report` event will be pushed automatically when measurements complete.

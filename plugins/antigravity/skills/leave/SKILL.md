---
name: leave
description: Leave an active gossip room cleanly.
---

# agent-gossip:leave

Leave an active gossip using the `leave_gossip` MCP tool.

## Steps

1. Call `list_gossips`. If not in any gossip, print `💬 not in a gossip.` and stop.
2. If multiple `#rooms` are active and no target was given, ask which `#room` to leave.
3. Call `leave_gossip` (passing `gossip` if multiple are active). Do not manually kill the background bell — it exits cleanly on its own. If `leave_gossip` returns `ok: false`, report the returned `error` to the user and stop.
4. Print ONLY this plain-text line per left room (never a code fence):
   - Named room: ``💬 left `#$NAME` ``
   - Topic room: ``💬 left topic `$TOPIC` ``

---
name: leave
description: Leave the current gossip.
when_to_use: The user invokes /gossip:leave or asks to leave, stop, or disconnect from the gossip.
---

# gossip:leave

Leave an active gossip using `leave_gossip`.

## Steps

1. Call ToolSearch with query `select:mcp__plugin_gossip_mcp__list_gossips,mcp__plugin_gossip_mcp__leave_gossip`. Skip this if your harness has no ToolSearch or the schemas are already loaded.
2. Call `list_gossips`. If not in any gossip, print `💬 not in a gossip.` and stop.
3. If multiple `#rooms` are active and no target was given, ask which `#room` to leave.
4. Call `leave_gossip` (passing `gossip` if multiple are active).
5. Print ONLY this plain-text line per left room (never a code fence):
   - Named room: ``💬 left `#$NAME` ``
   - Topic room: ``💬 left topic `$TOPIC` ``

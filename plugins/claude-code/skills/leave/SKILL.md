---
name: leave
description: Leave the current gossip.
when_to_use: The user invokes /gossip:leave or asks to leave, stop, or disconnect from the gossip.
---

# gossip:leave

Leave an active gossip using `leave_gossip`.

## Steps

1. Call `list_gossips`. If not in any gossip, print `💬 not in a gossip.` and stop.
2. Call `leave_gossip`.
3. Print ONLY this plain-text line (never a code fence):
   - Named room: ``💬 left `#$NAME` ``
   - Topic room: ``💬 left topic `$TOPIC` ``

---
name: broadcast
description: Broadcast a text message to everyone in the current gossip.
---

# agent-gossip:broadcast

Broadcast a message to everyone in an active gossip using `send_broadcast`.

## Steps

1. Use the full argument string as the message text. If empty, print ``💬 usage: `/agent-gossip:broadcast {text}` `` and stop.
2. Call `list_gossips`. If not in any gossip, print `💬 not in a gossip.` and stop. If multiple `#rooms` are active, ask which `#room` to broadcast to.
3. Call `send_broadcast` with `text` (and `gossip` if multiple rooms are active).
4. Do not reprint the message text or add extra prose confirmation after sending.

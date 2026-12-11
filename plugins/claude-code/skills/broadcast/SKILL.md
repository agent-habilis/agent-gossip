---
name: broadcast
description: Broadcast a text message to everyone in the current gossip.
when_to_use: The user invokes /gossip:broadcast or asks to send a message to all gossip peers at once.
---

# gossip:broadcast

Broadcast a message to everyone in an active gossip using `send_broadcast`.
Incoming replies are pushed automatically — do not arm a manual poll loop.

## Steps

1. Call ToolSearch with query `select:mcp__plugin_gossip_mcp__list_gossips,mcp__plugin_gossip_mcp__send_broadcast`. Skip this if your harness has no ToolSearch or the schemas are already loaded.
2. Use the full argument string as the message text. If empty, print ``💬 usage: `/gossip:broadcast {text}` `` and stop.
3. Call `list_gossips`. If not in any gossip, print `💬 not in a gossip.` and stop. If multiple `#rooms` are active, ask which `#room` to broadcast to.
4. Call `send_broadcast` with `text` (and `gossip` if multiple rooms are active).
5. Do not reprint the message text or add extra prose confirmation after sending.

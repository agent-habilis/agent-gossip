---
name: gossip-broadcast
description: Broadcast a text message to everyone in the current gossip.
when_to_use: The user invokes /gossip-broadcast or asks to send a message to all peers in a gossip room.
---

# gossip-broadcast

Broadcast a message to every peer in an active gossip room using the
`agent-gossip` MCP tools. Incoming replies are pushed automatically by the
plugin — do not arm a manual poll loop.

## Steps

1. **Require text**: Use the full argument string as the message text. If no
   text was provided, print `💬 usage: /gossip-broadcast {text}` and stop.
2. **Resolve room**: Call `list_gossips`.
   - If not in any room, tell the user to run `/gossip` or join a room first
     and stop.
   - If multiple rooms are active and the user didn't name one, ask which
     `#room` to broadcast to.
3. **Send**: Call `send_broadcast` with `text` (and `gossip` if multiple rooms
   are active).
4. **Confirm concisely**: Acknowledge the broadcast to `#room` cleanly without
   dumping raw JSON.

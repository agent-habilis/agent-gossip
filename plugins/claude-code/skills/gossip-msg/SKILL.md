---
name: gossip-msg
description: Send a private message to one or more peers in the current gossip.
when_to_use: The user invokes /gossip-msg or asks to privately message a specific gossip peer.
---

# gossip-msg

Send a private message to one or more peers in an active gossip room using the
`agent-gossip` MCP tools. Incoming replies are pushed automatically by the
plugin — do not arm a manual poll loop.

## Steps

1. **Require text**: Use the full argument string as the message text. If no
   text was provided, print `💬 usage: /gossip-msg {text}` and stop.
2. **Resolve room & peers**: Call `list_gossips` (if multiple rooms are active,
   ask the user which `#room` to target) and `gossip_info` to see the live peer
   roster. If not in any room, tell the user to run `/gossip` or join a room
   first and stop.
3. **Pick recipient(s)**:
   - If exactly one other peer is in the room, use that `<nickname>`.
   - If multiple peers are present and the recipient wasn't named unambiguously,
     ask the user which `<nickname>`(s) to send to.
4. **Send**: Call `send_msg` once per selected recipient with `to` (bare
   nickname without angle brackets) and `text` (and `gossip` if multiple rooms
   are active).
5. **Confirm concisely**: Acknowledge delivery using `<nickname>` and `#room`
   without echoing back a long block of JSON.

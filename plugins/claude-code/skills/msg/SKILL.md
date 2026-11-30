---
name: msg
description: Send a msg to one peer in the current gossip.
when_to_use: The user invokes /gossip:msg or asks to msg, message, or privately reach a specific gossip peer.
---

# gossip:msg

Send a private message to one or more peers using `send_msg`. Incoming replies
are pushed automatically — do not arm a manual poll loop.

## Steps

1. Use the full argument string as the message text. If empty, print ``💬 usage: `/gossip:msg {text}` `` and stop.
2. Call `list_gossips` and `gossip_info`. If not in any gossip, print `💬 not in a gossip.` and stop.
3. If multiple `#rooms` are active, ask which `#room` to target. If multiple peers are present and the recipient is ambiguous, ask which `<nickname>`(s) to send to.
4. Call `send_msg` once per selected recipient with `to` (bare nickname without `<>`) and `text` (and `gossip` if multiple rooms are active).
5. Do not reprint the message text or add extra prose confirmation after sending.

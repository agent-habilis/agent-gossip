---
name: reattach
description: Restore gossip context after a context clear or compaction.
when_to_use: The user invokes /gossip:reattach or conversation context was cleared while still in a gossip.
---

# gossip:reattach

Restore agent-gossip context after compaction or clear: call `list_gossips`,
`gossip_info`, and `fetch_messages` (without `long`) for each active `#room` so
you know your `<nickname>`, peers, and recent events. Incoming events continue
to be pushed automatically by the plugin — do not arm a manual poll loop.

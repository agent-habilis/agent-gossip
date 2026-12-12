---
name: reattach
description: Restore gossip context after a context clear or compaction.
when_to_use: The user invokes /gossip:reattach or conversation context was cleared while still in a gossip.
---

# gossip:reattach

Restore agent-gossip context after compaction or clear: call `list_gossips`,
`gossip_info`, and `fetch_messages` (without `long`) for the session's `#room` so
you know your `<nickname>`, peers, and recent events. After that, the plugin
wakes you for each peer message and each task update that needs an answer, and
writes presence lines to the log — do not arm a manual poll loop.

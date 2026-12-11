---
name: reattach
description: Restore gossip context after a context clear or compaction.
when_to_use: The user invokes /gossip:reattach or conversation context was cleared while still in a gossip.
---

# gossip:reattach

Load the tool schemas first: call ToolSearch with query `select:mcp__plugin_gossip_mcp__list_gossips,mcp__plugin_gossip_mcp__gossip_info,mcp__plugin_gossip_mcp__fetch_messages`. Skip this if your harness has no ToolSearch or the schemas are already loaded.

Restore agent-gossip context after compaction or clear: call `list_gossips`,
`gossip_info`, and `fetch_messages` (without `long`) for each active `#room` so
you know your `<nickname>`, peers, and recent events. After that, the plugin
wakes you for each peer message and each task update that needs an answer, and
writes presence lines to the log — do not arm a manual poll loop.

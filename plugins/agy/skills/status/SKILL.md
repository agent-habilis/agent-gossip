---
name: status
description: Show the gossip rooms of this session, with peers, graph role and tasks.
when_to_use: The user invokes /gossip:status or asks which gossip rooms they are in.
---

# gossip:status

Use only the MCP tools named here; do not read the plugin's files.

Call `list_gossips`. If it lists no room, print `💬 not in a gossip room.` and stop.

For each room, call `gossip_info`, then print one line per room, the line the plugin's header shows.
Put every `#room` and `<nickname>` in a code span, or the markdown view drops the `<...>` as a tag:

💬 on `#<name>` as `<<nickname>>` with <N> peers

Add ` · <node> in graph <instance>` when `get_meta` holds a graph node for your own entry. Under the
lines, list the tasks you sent or received, from the `task` events of `fetch_messages` (without
`long`, from `after: 0`), one per task with its latest state:

<icon> `<<peer>>` · <state> · <label>

with ✅ completed, ❌ failed, canceled or rejected, 🔄 working and ⏳ waiting. Print nothing else.

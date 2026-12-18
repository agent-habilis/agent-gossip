---
name: status
description: Show the gossip room of this session, with peers, graph role and tasks.
when_to_use: The user invokes /gossip:status or asks which gossip room they are in.
---

# gossip:status

Use only the MCP tools named here; do not read the plugin's files.

Call `list_gossips`. If its `room` is `null`, print `💬 not in a gossip room.` and stop.

Call `gossip_info`, then print the line the plugin's header shows.
Put every `#room` and `<nickname>` in a code span, or the markdown view drops the `<...>` as a tag:

💬 on `#<name>` as `<<nickname>>` with <N> peers

Add ` · <node> in graph <instance>` when `get_meta` holds a graph node for your own entry. Under the
lines, list the tasks you sent or received, from the `task` events of `fetch_messages` (without
`long`, from `after: 0`), one per task with its latest state:

<icon> `<<peer>>` · <state> · <label>

with ✅ completed, ❌ failed, canceled or rejected, 🔄 working and ⏳ waiting. Print nothing else.

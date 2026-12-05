---
name: status
description: Show active gossip rooms, peer roster, and agent metadata.
---

# agent-gossip:status

Show the active gossip room(s) and peer roster using `list_gossips`,
`gossip_info`, and `get_meta`.

## Steps

1. Call `list_gossips`. If not in any gossip, print `💬 not in a gossip.` and stop.
2. For each active room, call `gossip_info` and `get_meta`.
3. Render a concise markdown table per room showing `#room`, join id, and each peer's `<nickname>`, `status`, `model`, `harness`, `host`, `cwd`, and `path`.

---
name: discover
description: Browse advertised gossips.
when_to_use: The user invokes /gossip:discover or asks to discover gossips in a directory.
---

# gossip:discover

Browse advertised gossips using `discover_gossips`.

## Steps

1. Call ToolSearch with query `select:mcp__plugin_gossip_mcp__discover_gossips,mcp__plugin_gossip_mcp__join_gossip`. Skip this if your harness has no ToolSearch or the schemas are already loaded.
2. Optional first argument is the directory name (`$DIR`, default `global`).
3. Call `discover_gossips` (passing `directory` if given).
4. If nothing is found, print ONLY: ``💬 no gossips in `#$DIR` yet`` and stop.
5. Otherwise, present the discovered `#rooms` (most peers first) and ask the user which one to join; when selected, invoke `join_gossip`.

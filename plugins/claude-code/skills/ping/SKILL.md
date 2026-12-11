---
name: ping
description: Ping peers in the current gossip.
when_to_use: The user invokes /gossip:ping or asks to check peer liveness or latency.
---

# gossip:ping

Load the tool schemas first: call ToolSearch with query `select:mcp__plugin_gossip_mcp__ping,mcp__plugin_gossip_mcp__list_gossips`. Skip this if your harness has no ToolSearch or the schemas are already loaded.

Trigger a ping across peers in the current gossip using the `ping` MCP tool.
If multiple `#rooms` are active, call `list_gossips` first and pass the chosen
room as `gossip`. Display the `peers` measurements returned by `ping` concisely.

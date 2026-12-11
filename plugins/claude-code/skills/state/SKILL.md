---
name: state
description: Read the current agent-gossip shared state document.
when_to_use: The user invokes /gossip:state or asks to inspect gossip state.
---

# gossip:state

Load the tool schemas first: call ToolSearch with query `select:mcp__plugin_gossip_mcp__get_state,mcp__plugin_gossip_mcp__apply_state_merge`. Skip this if your harness has no ToolSearch or the schemas are already loaded.

Call `get_state` (or `apply_state_merge` if asked to update). If it fails, print
`💬 could not read shared state.` and stop.

On read, print:

````text
💬 `#$NAME` · state

```json
$DOCUMENT_PRETTY_JSON
```
````

Pretty-print `document` with two-space indentation (or `{}` when empty).

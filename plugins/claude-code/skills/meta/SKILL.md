---
name: meta
description: Read the current agent-gossip metadata document.
when_to_use: The user invokes /gossip:meta or asks to inspect gossip peer metadata.
---

# gossip:meta

Load the tool schemas first: call ToolSearch with query `select:mcp__plugin_gossip_mcp__get_meta,mcp__plugin_gossip_mcp__apply_meta_merge`. Skip this if your harness has no ToolSearch or the schemas are already loaded.

Call `get_meta` (or `apply_meta_merge` if asked to update). If it fails, print
`💬 could not read the meta channel.` and stop.

On read, print:

````text
💬 `#$NAME` · meta

```json
$DOCUMENT_PRETTY_JSON
```
````

Pretty-print `document` with two-space indentation (or `{}` when empty). When
`absent` is non-empty, add one line below:

```text
💬 not currently active: `<nick-a>`, `<nick-b>`
```

---
name: state
description: Read or update the current agent-gossip shared state document.
---

# agent-gossip:state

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

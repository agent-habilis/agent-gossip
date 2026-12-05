---
name: meta
description: Read or update the current agent-gossip metadata document.
---

# agent-gossip:meta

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

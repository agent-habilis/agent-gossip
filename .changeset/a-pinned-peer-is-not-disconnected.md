---
default: patch
---

# A peer that is reached through others does not read as disconnected

`topology --draw` showed `has no known path` for a pinned peer while its multihop dial ran. It
shows `multihop`.

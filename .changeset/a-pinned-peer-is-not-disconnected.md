---
default: patch
---

# A peer that is reached through others does not read as disconnected

`peers --draw` showed `has no connection` for a pinned peer while its multihop dial ran. It
shows `multihop`.

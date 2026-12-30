---
default: patch
---

# `topic_gossip` takes a `state_file`

The refusal of a replaced session says to join again with the state file that it names, but `topic_gossip` had no argument for it, so the call made a new member at the default path. It now takes `state_file`, as `join_gossip` does.

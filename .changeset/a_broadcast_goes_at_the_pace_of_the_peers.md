---
default: patch
---

# A large broadcast goes out as fast as the peers take it

The sender waits while a direct gossip neighbor has data waiting, with no time limit, so a large
message no longer fills the queue of a slow peer. A peer that takes less than 256 KiB in 10 s is not
waited for: the answer names it in `not_reached`, or a `broadcast_not_reached` event does when the
caller had its answer already. A slow peer behind another peer is not covered. A short broadcast may
pass a large one that waits, so it can arrive first.

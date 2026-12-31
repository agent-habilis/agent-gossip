---
default: patch
---

# A very large message no longer blocks the node

A broadcast that needs more than 64 frames now goes out in batches, so the node answers pings, messages and tasks while it sends. A send that stops for 5 minutes now ends with an error. The answer means that every frame was handed to the gossip, not that a peer got it. Waiting broadcasts hold at most 256 MiB, and one that would pass that is refused while another waits.

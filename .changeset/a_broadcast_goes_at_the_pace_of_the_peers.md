---
default: patch
---

# A large broadcast is answered when each peer has it or is named

Each receiver asks the sender for the shards that it misses and says when it has them all. The
answer to a large broadcast comes when each peer that was in the gossip at the end of the send has
the message, has left, or is named in `not_reached`: a peer is named when it gains nothing for 10 s.
A caller that had its answer already gets a `broadcast_not_reached` event. A named peer may still
get the message later. The next large broadcast waits for this one; a short one does not.

---
default: patch
---

# Send the client name and version to our own relays

agent-gossip sends `agent-gossip/<version>` as the `User-Agent` of its connections to our relays under agent-habilis.com, and to no other relay. The default relay ladder moves to agent-habilis.com. `DO_NOT_TRACK=1` stops the identity.

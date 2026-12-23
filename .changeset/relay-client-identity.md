---
default: patch
---

# Send the client version to our own relays

agent-gossip sends `agent-gossip/<version> habilis-network/<version>` to our relays under agent-habilis.com, and to no other relay, as the auth token of the relay connection. `DO_NOT_TRACK=1` stops it. The default relay ladder is now all on agent-habilis.com.

---
default: minor
---

# Add a full-screen view of a gossip, `agent-gossip topology [GOSSIP]`

It joins with a daemon of its own that only watches, and it shows the peers, their links
and the tasks between them. For the tasks, a peer answers a read of what it is at, which
names no task id. `agent-gossip topology --mock` shows a made-up gossip.

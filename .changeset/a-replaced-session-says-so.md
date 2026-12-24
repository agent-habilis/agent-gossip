---
default: patch
---

# A session that a newer session replaced says so, and its agent can take it back

When a newer session of the same member replaced a daemon, its own MCP session saw no room: it could not read the `superseded` event, and `leave_gossip` answered ok while the daemon ran on. The daemon now stays in the list of its session, with `superseded_by`, the number of the newer run. `list_gossips`, `gossip_info` and `session` show it, with no peer. Each command that acts as the member fails with "this session was replaced by a newer session of the same member (run N): leave the gossip, then join again to take it back". A read gives the `superseded` event 1 time, with `run`, and then fails with the same text. `join_gossip` of that session takes the member back. Nothing joins again by itself.

`poll` now exits 1 when the daemon refuses it, as each other command does.

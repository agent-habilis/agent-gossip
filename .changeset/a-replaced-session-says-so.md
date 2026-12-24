---
default: patch
---

# A session that a newer session replaced says so, and its agent can take it back

When a newer session of the same member replaced a daemon, its own MCP session saw no room: it could not read the `superseded` event, and `leave_gossip` answered ok while the daemon ran on. The daemon now stays in the list of its session, with `superseded_by`, the number of the newer run. `list_gossips`, `gossip_info` and `session` show it, with no peer. Each command that acts as the member fails with "this session was replaced by a newer session of the same member (run N): to take the member back, ask your user first. If your user agrees, leave the gossip, then join again with the same nickname `NAME`", and names the state file when the daemon was started with one. A read gives the `superseded` event 1 time, with `run`, and then fails with the same text, also a `poll --long` that has nothing left to bring, or a read that already waits. `bell-check` asks for no bell of a replaced daemon. `join_gossip` of that session takes the member back, under the same nickname and state file only. When that take-back fails after the replaced daemon stopped, for example because the room needs its password, the error names the 2 values. Nothing joins again by itself. A replaced daemon of `create --advertise` also lists its gossip no more. A daemon that ends, or that was replaced, now also says goodbye to the directory. Known limit: after that the gossip has no listing, because the newer session came by `join`, and `join` lists nothing. A reader of the directory that has the listing already keeps it for 2 minutes at the most.

`poll` now exits 1 when the daemon refuses it, as each other command does.

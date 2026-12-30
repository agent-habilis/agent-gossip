---
default: patch
---

# A new session rejoins as the same member

A daemon that an agent started kept its member key for that agent process only. After a restart of the agent, the daemon was a new member, and a peer that still held its nickname refused its messages. Now the path of the state file alone decides the key.

`join_gossip` and `create_gossip` take an optional `state_file`, as the `--state-file` flag does. Give the path of an earlier session, and its nickname, to rejoin as the same member. The default path is in the temp folder, so the system can delete its key some days after the daemon ends. If a copy of the state file starts on a second machine, the newer daemon takes the member. The older daemon reports the `superseded` event, leaves the network and refuses each command that sends. An older daemon that is superseded gets no notice, and its peers drop what it sends: update it to get the `superseded` event.

A rejoin directly after an exit can find the earlier daemon on its way out. The new start then waits for it, for 15 s at the most, and says so 1 time. It waits only when the earlier daemon does not stay: its owner is gone, or it is in its shutdown. A second start beside a daemon that stays is refused at once, as before.

If you go back to a version before this one, a start for an agent session (an MCP join, or `--session-pid`) on the same state file makes a new member.

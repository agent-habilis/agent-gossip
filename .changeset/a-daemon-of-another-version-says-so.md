---
default: patch
---

# A daemon of another version says so

Each request to a daemon now carries an IPC number. When the daemon and the program have different numbers, you read 1 line: "the daemon of this gossip is from another version of agent-gossip: leave the gossip, then join it again, and restart the session of your agent".

After this update, leave each gossip and join it again 1 time, then restart each open agent session. The CLI and the MCP tools do not use a daemon that started before the update. `leave` and `leave_gossip` work with it.

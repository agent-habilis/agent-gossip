---
default: patch
---

# A refusal of `join_gossip` stays as it is

The MCP server gave the password command for each error whose text held `password-protected`, or `password` with `require` or `locked`. A refusal that named a nickname or a state file with such words got it too, also for an open gossip, and the agent lost the real reason. The server now gives the command only for a join with no password of a protected gossip or invite.

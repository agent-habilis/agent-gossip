---
default: minor
---

# Add a full-screen view of a gossip, `agent-gossip dashboard [GOSSIP]`

It joins with a daemon of its own that only watches, and it shows the peers, their links
and the tasks between them. For the tasks, a peer answers a read of what it is at, which
names no task id. The answer holds the description of each task, so every member of a gossip
can read what all its tasks are about: with no password and no invite, anyone who has the id.
`agent-gossip dashboard --mock` shows a made-up gossip.
The reply of the `gossip_topology` MCP tool holds the command of the view in `live_command`.
In rex, the card of an agent on the same host has an icon that opens its pane, as `o` does.
An agent that is asked for the topology opens the view in a new terminal tab.
In a gossip with a password, that agent types the password in the tab when it has it.

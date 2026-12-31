---
default: patch
---

# A sender hears "read" only when its message was read

A peer could hear that its message was read before any agent got it, after the
daemon of the reader started again. Now each batch of a pull and of `poll --watch`
names the run of the daemon, and the `ack` names it too. An `ack` for another run
changes nothing.

An `ack` with no run still counts, up to the last event that a pull or a watch
handed out. So a plugin that names no run can confirm too much after a restart:
run `agent-gossip plug` again. Then load the new plugin in each open session:
`/reload-plugins` in Claude Code, `/reload` in pi.

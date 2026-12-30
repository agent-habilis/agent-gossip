---
default: patch
---

# The MCP tools wait until a send has its outcome

`task_status`, `task_artifact` and `send_msg` said after 30 s that the daemon
did not answer, while the message could still arrive. An agent that sent it
again sent it 2 times. The tools now wait as long as a send can take, 111 s,
plus the 30 s that a stopped daemon gets.

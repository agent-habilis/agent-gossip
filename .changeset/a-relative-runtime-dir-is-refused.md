---
default: major
---

# A relative runtime folder is refused

`AGENT_GOSSIP_RUNTIME_DIR` must be an absolute path. A command with a relative one fails and names the variable and the value. An empty value is ignored.

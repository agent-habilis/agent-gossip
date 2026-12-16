---
default: patch
---

# End `discover` on a second signal while it leaves

`agent-gossip discover` and `agent-gossip a2a discover` leave the directory when they get SIGINT or SIGTERM. If that leave hangs, the command used to ignore every later signal and had to be killed with SIGKILL. A second SIGINT or SIGTERM now ends the command at once, with the exit status 128 plus the signal number (130 or 143). The first signal still starts a clean leave.

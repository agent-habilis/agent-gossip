---
default: major
---

# A library session registers no signal handler

`MeshSession::create`, `join` and `topic` registered handlers for ctrl-c, SIGTERM, SIGHUP and SIGQUIT, and a handler stays for the rest of the process. The program that embedded a session then caught those signals while the session ran and after it left: ctrl-c no longer ended it. A session now registers none, so the signals keep their default action. To leave the mesh on ctrl-c or SIGTERM, listen for the signal and call `MeshSession::leave`. The commands of the `agent-gossip` binary do not change.

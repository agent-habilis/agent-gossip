---
default: patch
---

# A daemon that does not answer is named

A daemon can run and not answer, for example when its process is stopped. A command to that gossip ends with a line that says so and gives the process id, and the command is not sent. `doctor` lists such a daemon as one that does not answer, and it exits with an error. A command that was sent and gets no reply ends at its time limit.

A daemon that ends, or that leaves the gossip for a newer session, answers no command for a short time. A command and `doctor` then say which of the 2 it is, and `doctor` gives a warning and not an error.

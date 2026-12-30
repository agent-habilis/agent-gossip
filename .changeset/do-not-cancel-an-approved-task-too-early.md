---
default: patch
---

# Do not cancel an approved task while its answer can still come

After an approval, a silent worker or a worker that left made the initiator record `canceled`, and a `completed` that came later was refused. The initiator now waits while the approval call waits for its answer, and a worker that left no longer cancels an approved task at once.

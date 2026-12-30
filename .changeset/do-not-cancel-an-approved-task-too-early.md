---
default: patch
---

# Do not cancel an approved task while its answer can still come

After an approval, a silent worker or a worker that left made the initiator record `canceled`, and a `completed` that came later was refused. The initiator now waits while the approval call waits for its answer, and a worker that left no longer cancels an approved task at once. A silent worker can hold the task, while the worker is connected, up to the deadline of the call, 45 s by default and 3600 s at most. After a `Left`, the cancel by silence comes later, with the reason `timeout`. A `failed` that comes later ends the task as failed. An approval call that ends with no answer now says to send the approval again.

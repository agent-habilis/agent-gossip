---
default: patch
---

# Do not cancel a task whose end is still on its way

A worker that sent `completed`, `failed` or `rejected` could cancel the same task before the initiator had it, and the two sides then disagreed on how the task ended. This could come from its own `cancel`, from a peer that was silent for 120 s, or from a peer that left.

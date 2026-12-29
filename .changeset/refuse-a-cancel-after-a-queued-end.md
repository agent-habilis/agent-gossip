---
default: patch
---

# Refuse a cancel of a task whose end is still on its way

A worker that sent `completed`, `failed` or `rejected` could cancel the same task before the initiator had it, and the two sides then disagreed on how the task ended.

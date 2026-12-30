---
default: patch
---

# A lost result is not approved, and a late one is not dropped

When a result of a worker was lost on its way, the sender could approve the task
on a result that nobody read. Each result now names the one before it, and the
end of a task names the last one, so the sender sees which result is missing.
The approval is refused until it is there. A `task_gap` event says which result
has not arrived and what the worker must send again.

A result that arrives behind a newer message of the worker was dropped. The
sender now gets it 1 time, marked as an older one with `older_result`. It
changes no state of the task. A result of a canceled task is still dropped. The
nodes of both sides need this version: a result that names nothing claims no
loss.

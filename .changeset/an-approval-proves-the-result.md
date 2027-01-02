---
default: patch
---

# An approval is taken when the result arrived

A worker could refuse the approval of a result that did arrive, because its own
send had ended with no confirmation. Now an approval that names that result
completes the task.

A peer on 0.23.1 or before does not name the result. Its approval is refused while
the send is not confirmed, and the worker must send the result again.

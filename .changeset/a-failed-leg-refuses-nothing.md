---
default: patch
---

# A message that failed to send no longer blocks the next one

A slow message of a task can hold a newer one of the same task behind it, also
one whose send already failed. The node still counted the failed message. After
a failed end, it refused the second copy and a cancel, and said that the task
was already completed or that its end was on its way. After a failed result, it
refused the next check-in of the worker. The node now leaves a failed message
out of these decisions.

---
default: patch
---

# A rejection is refused when an earlier message can still undo it

A worker that asked a question, took it back with a check-in and rejected the
task at once could hear that the rejection arrived while the task stayed open
on both sides. This happened when the check-in was lost on its way.
`task_status` now refuses the rejection until the earlier message is confirmed
or failed, and says so. The worker can send it again then, or end the task with
`failed` or `canceled` at once.

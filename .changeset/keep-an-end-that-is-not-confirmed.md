---
default: patch
---

# Keep the end of a task when its send is not confirmed

When the send of `completed`, `failed` or `rejected` was not confirmed, the worker dropped the end and could later cancel the task. The worker now records that end, and the caller still hears `not confirmed`. For `completed` and `failed` the answer says the state that the task is recorded as, and a second send of the same end is refused, because the task already ended. For `rejected` the answer says that the rejection is not confirmed and that the task can still be open. A leg that was not delivered changes nothing.

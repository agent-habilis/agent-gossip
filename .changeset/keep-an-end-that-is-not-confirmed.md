---
default: patch
---

# Keep the end of a task when its send is not confirmed

When the send of `completed`, `failed` or `rejected` was not confirmed, the worker dropped the end and could later cancel the task. The worker now records that end, and the caller still hears `not confirmed`. A leg that was not delivered changes nothing.

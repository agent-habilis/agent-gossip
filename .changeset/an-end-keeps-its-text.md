---
default: patch
---

# The end of a task keeps its text

A failure that was lost on its way and sent again had no text, so the sender did
not learn the reason. The end that is sent again now has its text, also when the
worker has already removed the task from its table. `GetTask` on an ended task
also showed the text of an older check-in as the last words of the worker. It
now shows the text of the end, or none.

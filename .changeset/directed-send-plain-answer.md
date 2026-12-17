---
default: patch
---

# A directed send returns the text that was sent

The answer to `msg`, `send_msg`, `task_status` and `task_artifact` held the sealed body, which the sender cannot open. It now holds the plain text, as the answer to a broadcast does.

---
default: patch
---

# A send through MCP waits for its answer

The MCP tools `send_msg`, `task_status` and `task_artifact` give the answer of the daemon on the send: delivered, or not delivered with the cause. The call waits for as long as the daemon can take to decide a send, which is more than 2 minutes in the worst case.

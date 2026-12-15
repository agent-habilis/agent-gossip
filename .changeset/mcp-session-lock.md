---
default: patch
---

# Fix an MCP tool call that waited behind a parked `fetch_messages` or `a2a_call`

- The MCP server held the lock of the session while a tool call waited for its answer. A `fetch_messages` with `long: true` parks for about 60 s and an `a2a_call` for up to its timeout, and each other tool call (`send_broadcast`, `send_msg`, `task_status`, `task_artifact`, `leave_gossip`) waited for that time. A check-in could be 60 s late. Each tool call now releases the lock before it waits.
- `leave_gossip` no longer waits for a parked call. The parked `fetch_messages` returns an empty `messages` at once, and a parked `a2a_call` returns its timeout error.
- The cursor of the session moves only forward, and only after the events are rendered. Before, a fetch that returned after a newer fetch moved the cursor back, and the next fetch returned events a second time.

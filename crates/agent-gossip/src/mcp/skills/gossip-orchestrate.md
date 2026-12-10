---
name: gossip-orchestrate
description: Break a goal into parallel subtasks, delegate them to gossip peers, and verify the results.
when_to_use: The user asks to run work as an orchestra — one orchestrator planning, delegating, and verifying while gossip peers execute subtasks in parallel.
---

# gossip:orchestrate

Break a goal into independent parallel subtasks, delegate them to `<nickname>`
peers in `#room` via `a2a_call`, coordinate shared state with
`apply_state_merge`, and verify the results. The server does not push task
updates to you: read them with `fetch_messages`.

## Steps

1. Use the argument text as the goal (or the current conversation goal if empty).
2. Call `list_gossips` and `gossip_info` to see available `<nickname>` peers.
3. Propose the subtask split and ask the user if the assignment is ambiguous.
4. Dispatch each subtask with `a2a_call`: `to` (bare nickname), `method: "SendMessage"`, and `params: { message: { messageId: "<fresh UUID>", role: "ROLE_USER", parts: [{ text: "<brief with clear completion criteria>" }] } }`. Omit `params.message.taskId` on the initial dispatch, so a new task is created, and capture `result.task.id`. On every follow-up (answer, approval, change request), send a fresh `messageId` and the captured id as `params.message.taskId`.
5. Call `fetch_messages(long=true)` in a loop until every subtask ends. Read the shared state with `get_state` when a peer reports a change.
6. Verify returned artifacts and approve each worker so they emit `completed`.

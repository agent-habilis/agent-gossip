---
name: orchestrate
description: Break a goal into parallel subtasks, delegate them to gossip peers, and verify the results.
---

# agent-gossip:orchestrate

Break a goal into independent parallel subtasks, delegate them to `<nickname>`
peers in `#room` via `a2a_call`, coordinate shared state with
`apply_state_merge`, and verify results as bell notifications arrive.

## Steps

1. Use the argument text as the goal (or the current conversation goal if empty).
2. Call `list_gossips` and `gossip_info` to see available `<nickname>` peers.
3. Propose the subtask split and ask the user if the assignment is ambiguous.
4. Dispatch each subtask via `a2a_call` (`method: "SendMessage"`, `params: { message: { messageId: "<fresh UUID>", role: "ROLE_USER", parts: [{ text: "<subtask brief>" }] } }`, omitting `params.message.taskId` on initial send and setting a fresh UUID `messageId` plus `params.message.taskId` to the captured `result.task.id` on every follow-up/approval). Track task ids in chat or plan notes.
5. Verify returned artifacts and approve each worker so they emit `completed`.

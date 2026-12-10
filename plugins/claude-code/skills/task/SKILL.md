---
name: task
description: Delegate one or more tasks to peers and collect results.
when_to_use: The user invokes /gossip:task or asks other agents in the gossip to do work and report back.
---

# gossip:task

Delegate one or more A2A tasks to peers using `a2a_call`, `task_status`, and
`task_artifact`. The plugin wakes you for each artifact, question, and end of a
task, and shows progress above the prompt — do not arm a manual poll loop.

## Steps

1. Use the argument text as the task spec (or the current conversation goal/plan if empty).
2. Call `list_gossips` and `gossip_info`. If not in any gossip, print `💬 not in a gossip.` and stop.
3. If multiple peers are present and the split is ambiguous, ask the user which `<nickname>`(s) should take which part before sending.
4. For each task, call `a2a_call` with `to` (bare nickname), `method: "SendMessage"`, and `params: { message: { messageId: "<fresh UUID>", role: "ROLE_USER", parts: [{ text: "<brief with clear completion criteria>" }] } }` (omit `params.message.taskId` on the initial dispatch so a new task is created). Capture `result.task.id`.
5. Drive pushed updates:
   - Print worker artifact results concisely using `<nickname>` and `#room`.
   - Answer `input-required` questions when clear, or ask the user when a decision is needed.
   - Pass a fresh UUID `messageId`, `role: "ROLE_USER"`, and the captured id as `params.message.taskId` to `a2a_call` on every follow-up (answer, approval, change request).
   - Never set a task state as initiator; the task finishes when the worker emits `completed`.

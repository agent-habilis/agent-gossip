---
name: gossip-task
description: Delegate one or more A2A tasks to gossip peers and drive them to completion.
when_to_use: The user invokes /gossip-task or asks to delegate work to peers in a gossip room and collect results.
---

# gossip-task

Delegate tasks to peers in an active gossip room using the `agent-gossip` MCP
tools (`a2a_call`, `task_status`, `task_artifact`). Incoming task updates and
artifacts are pushed automatically by the plugin — do not arm a manual poll
loop.

## Steps

1. **Task spec**: Use the argument text as the task specification. If no
   argument was given, use the current conversation goal or plan.
2. **Resolve room & peers**: Call `list_gossips` (ask which `#room` if multiple
   are active) and `gossip_info` to get the live peer roster. If no other peers
   are connected, tell the user and stop.
3. **Select workers & split**:
   - If multiple peers are present and the assignment is ambiguous, ask the user
     which `<nickname>`(s) should take which part.
   - Keep a short one-line label for each delegated task.
4. **Dispatch**: For each task, call `a2a_call` with:
   - `to`: worker's bare nickname
   - `method`: `"SendMessage"`
   - `text`: clear brief with completion criteria (omit `task_id` on the initial
     call so a new task is created)
   - `gossip`: room id if multiple rooms are active
   Capture the returned `task.id` and track it alongside the worker `<nickname>`.
5. **Drive pushed updates**:
   - When worker artifacts or `input-required` questions are pushed, present
     results concisely using `<nickname>` and `#room`, answer clear questions,
     or ask the user when a decision is needed.
   - Every follow-up (answer, approval, change request) MUST pass the same
     `task_id` to `a2a_call` so it continues the existing task instead of
     opening a new one.
   - The worker emits the terminal `completed` status after approval — do not
     treat the task as done until `completed` arrives.

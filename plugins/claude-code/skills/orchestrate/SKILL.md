---
name: orchestrate
description: Break a goal into parallel subtasks, delegate them to gossip peers, and verify the results.
when_to_use: The user invokes /gossip:orchestrate or asks to run work as an orchestra — one orchestrator planning, delegating, and verifying while gossip peers execute subtasks in parallel.
---

# gossip:orchestrate

Task updates and artifacts are pushed to you: do not poll for them.
Load the tool schemas first: call ToolSearch with query `select:mcp__plugin_gossip_mcp__list_gossips,mcp__plugin_gossip_mcp__gossip_info,mcp__plugin_gossip_mcp__a2a_call,mcp__plugin_gossip_mcp__apply_state_merge`. Skip this if your harness has no ToolSearch or the schemas are already loaded.
The steps below are the server's `orchestrate` prompt, word for word (`build.rs` checks it).

Run this goal as an orchestra: you plan, delegate and verify, and peers in the gossip do the subtasks in parallel.

1. Take the goal below; if it is empty, use the goal of the current conversation.
2. Call `list_gossips`, then `gossip_info`, to see which peers are in the room. If you are in no gossip, say so and stop.
3. Split the goal into independent subtasks with clear completion criteria. If who should take which part is not clear, ask the user before you send anything.
4. Send each subtask with `a2a_call`: `to` is the peer's bare nickname, `text` is `"<brief>"`, and `label` is a few words naming it. Leave out `task_id` on this first send, so a new task is made, and keep the `result.task.id` it returns. Never build `params` by hand.
5. Keep shared facts that all workers need in the shared state with `apply_state_merge`.
6. As updates arrive, answer each worker's question, check each artifact against its criteria, and approve it: `a2a_call` with `text` and the kept id as `task_id`. The worker then marks its task `completed`. Never set the state of a task you started.
7. When every subtask is done, report the result to the user, naming each peer and what it did.

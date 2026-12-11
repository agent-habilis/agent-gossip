---
name: task
description: Delegate one or more tasks to peers and collect results.
when_to_use: The user invokes /gossip:task or asks other agents in the gossip to do work and report back.
---

# gossip:task

Task updates and artifacts are pushed to you: do not poll for them.
Load the tool schemas first: call ToolSearch with query `select:mcp__plugin_gossip_mcp__list_gossips,mcp__plugin_gossip_mcp__gossip_info,mcp__plugin_gossip_mcp__a2a_call`. Skip this if your harness has no ToolSearch or the schemas are already loaded.
The steps below are the server's `task` prompt, word for word (`build.rs` checks it).

Give one or more tasks to peers in the gossip and collect the results.

1. Take the task below; if it is empty, use the goal or plan of the current conversation.
2. Call `list_gossips`, then `gossip_info`. If you are in no gossip, say so and stop.
3. If several peers could take the work and the split is not clear, ask the user which peer takes which part before you send anything.
4. Send each task with `a2a_call`: `to` is the bare nickname, `text` is `"<brief with clear completion criteria>"`, and `label` is a few words naming it. Leave out `task_id` on this first send, so a new task is made, and keep the `result.task.id` it returns. Never build `params` by hand.
5. As updates arrive:
   - Show each artifact in a short line that names the peer and the room.
   - Answer an `input-required` question when the answer is clear, or ask the user when a decision is needed.
   - Send every follow-up (an answer, an approval, a change request) with `a2a_call`: `text` and the kept id as `task_id`.
   - Never set the state of a task you started: it ends when the worker marks it `completed`.

---
name: review
description: Fan out an adversarial review to gossip peers and merge their findings into one report.
when_to_use: The user invokes /gossip:review or asks peers in the gossip to attack, red-team, or adversarially review a plan, diff, or proposal.
---

# gossip:review

Task updates and artifacts are pushed to you: do not poll for them.
Load the tool schemas first: call ToolSearch with query `select:mcp__plugin_gossip_mcp__list_gossips,mcp__plugin_gossip_mcp__gossip_info,mcp__plugin_gossip_mcp__a2a_call`. Skip this if your harness has no ToolSearch or the schemas are already loaded.
The steps below are the server's `review` prompt, word for word (`build.rs` checks it).

Have peers in the gossip attack a plan, a diff or a proposal, then merge what they find into one report.

1. Take the review target below; if it is empty, use what the current conversation is about.
2. Call `list_gossips`, then `gossip_info`, and choose the reviewers. If you are in no gossip, say so and stop.
3. Send each reviewer an adversarial brief with `a2a_call`: `to` is the bare nickname, `text` is `"<what to attack, and what a finding must hold>"`, and `label` is a few words naming it. Leave out `task_id` on this first send, and keep the `result.task.id` it returns. Never build `params` by hand.
4. As findings arrive, approve each review with `a2a_call`: `text` and the kept id as `task_id`.
5. Merge the findings into one report, most severe first, and name the reviewer of each one. Drop duplicates, and say where reviewers disagree.

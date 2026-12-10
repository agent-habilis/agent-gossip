---
name: gossip-review
description: Fan out an adversarial review to gossip peers and merge their findings into one report.
when_to_use: The user asks peers in the gossip to attack, red-team, or adversarially review a plan, diff, or proposal.
---

# gossip:review

Fan out an adversarial review to `<nickname>` peers in `#room` via `a2a_call`
and merge their findings into one unified report. The server does not push the
findings to you: read them with `fetch_messages`.

## Steps

1. Identify the review target from the arguments or current conversation (plan, diff, or proposal).
2. Call `list_gossips` and `gossip_info` to select reviewer `<nickname>` peers.
3. Dispatch clear adversarial review briefs via `a2a_call` (`method: "SendMessage"`, `params: { message: { messageId: "<fresh UUID>", role: "ROLE_USER", parts: [{ text: "<review brief>" }] } }`, omitting `params.message.taskId` on initial send and setting a fresh UUID `messageId` plus `params.message.taskId` to the captured `result.task.id` on follow-ups/approvals).
4. Call `fetch_messages(long=true)` in a loop until every reviewer returns its findings or its task ends.
5. Merge all returned findings into one structured report citing each `<nickname>` reviewer.

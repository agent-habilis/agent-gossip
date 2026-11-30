---
name: review
description: Fan out an adversarial review to gossip peers and merge their findings into one report.
when_to_use: The user invokes /gossip:review or asks peers in the gossip to attack, red-team, or adversarially review a plan, diff, or proposal.
---

# gossip:review

Fan out an adversarial review to `<nickname>` peers in `#room` via `a2a_call`
and merge their findings into one unified report as pushed updates arrive (no
manual poll loop).

## Steps

1. Identify the review target from the arguments or current conversation (plan, diff, or proposal).
2. Call `list_gossips` and `gossip_info` to select reviewer `<nickname>` peers.
3. Dispatch clear adversarial review briefs via `a2a_call` (`method: "SendMessage"`, omitting `task_id` on initial send; passing `task_id` on follow-ups/approvals).
4. Merge all returned findings into one structured report citing each `<nickname>` reviewer.

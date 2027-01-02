---
type: Decision
title: The end-to-end suite uses the normal account
description: The suite keeps its files apart by run id, not by a test user or a separate runtime folder, and it must never reset the runtime folder.
tags:
  - tests
  - e2e
status: draft
generated:
  by: claude-code/2.1.355
  at: "2027-01-02T01:46:25Z"
---

# Decision

The suite in `e2e/` runs as the normal account on each host. It shares the runtime folder with the live agents of that account: `/tmp/agent-gossip-<uid>`, or the absolute path in `AGENT_GOSSIP_RUNTIME_DIR` if that is set. Two other designs were refused: a separate user for the tests, and a separate `AGENT_GOSSIP_RUNTIME_DIR` for each run.

# Why

A test user is too much setup on each host. A separate runtime folder would test a path that production does not use.

# What to do

- Start each nickname with the run id, and put the run in the path of each state file.
- Remove only names that carry a run id. Never reset the runtime folder: it holds live sessions.

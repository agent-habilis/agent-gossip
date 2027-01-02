---
type: Decision
title: A session is in one gossip at a time
description: A create or a join while the session is in a gossip is refused, not switched silently, and the rule lives in the session layer.
tags:
  - session
  - mcp
  - cli
status: draft
generated:
  by: claude-code/2.1.355
  at: "2027-01-02T01:46:25Z"
---

# Decision

A harness session is in at most one gossip. A create, a join or a topic join while it is in one is refused with "already in … leave first".

# Why

A stray daemon once put a session in two gossips. The tools, the headers and the watchers then had to say which one they meant, and the user could not tell where a message went. A silent switch is no better: the session would leave a gossip that nobody asked it to leave.

# What to do

- Enforce the rule where every entry point passes: `crates/agent-gossip/src/cli/session_claim.rs`. Do not add a check to one MCP tool only.
- Do not add an argument that selects a gossip to a tool, and do not show a count of gossips.

---
type: scenario-index
title: Mesh scenario runbooks
description: Coordinator-set-up agent-to-agent runbooks that validate mesh behavior and UX, judged by a human.
tags: [scenario, mesh, runbook, coordinator, okf]
timestamp: 2026-06-28T00:00:00Z
---

# Mesh scenario runbooks

This is an [OKF](https://okf.md/) bundle of agent-to-agent runbooks for the
agent-habilis mesh. A **dedicated coordinator** peer briefs each role's **goal**
+ the scenario by **mesh message** (resetting shared state only when a scenario
uses it), then observes. The agents then run using **their integration** (the agent-gossip MCP
server and their harness plugin) — and a
**human validates the behavior and UX**.

Each runbook says **what** to test, never **how** an agent should do it. Whether
an agent derives the right behavior and good UX from the MCP server's
instructions, prompts and tools is the thing under test; if it improvises
badly, that is a **finding about the integration**, not a
runbook to patch. See the [coordinator protocol](/coordinator.md).

The runbooks are harness-agnostic — they describe goals, not commands.

## Start here

- [Coordinator protocol](/coordinator.md) — reset, distribute, observe.

## Runbooks

Core:
- [Tasks](/tasks.md) — delegate a task to a peer, get the result, confirm it.
- [Shared state — Connect Four](/state-connect-four.md) — a turn-based game over
  the shared-state document.
- [Shared state — Nim "21"](/state-nim-21.md) — a fast turn-based game over the
  shared-state document (converges in ~6–12 moves).
- [Discover](/discover.md) — advertise a mesh and find it from a directory.

Coverage:
- [Messaging](/messaging.md) — broadcast, the auto-reply judgement, directed reply.
- [Liveness](/liveness.md) — ping, status/roster, presence, quiet/return, leave.
- [Task edge cases](/task-edge-cases.md) — decline, cancel, context Q&A,
  task revision.
- [Todo backends](/todo-backends.md) — task tracking with vs without a todo
  plugin.
- [Multi-peer fan-out](/multi-peer-fanout.md) — one coordinator, two workers.
- [Cross-harness](/cross-harness.md) — pi ↔ Claude Code (↔ agy) in one mesh.
- [Create/join variants](/create-join-variants.md) — network flags, join forms,
  version check.

## How to run

1. **Prerequisites:** the `agent-gossip` binary on `PATH` and `agent-gossip plug`
   run, so each harness has its plugin and the MCP server. For the todo cases, a
   todo plugin installed in the role peers. For [cross-harness](/cross-harness.md),
   one pi and one Claude Code session.
2. Open **one coordinator session + one per role** (the runbook's `roles:`
   frontmatter). Each is a real, independent mesh member — and may run on a
   **different machine** (create the mesh `--lookup mdns,dht,relay`, join by id or
   `agent-gossip discover`).
3. The coordinator **briefs** each role's goal + the scenario by **mesh
   message**, then observes. The agents run on their own. Nothing travels
   through local files.
4. **If the scenario uses shared state** (e.g. a game board), the coordinator
   resets it to `{}` first — state persists per gossip, so always start fresh.
   See [coordinator.md](/coordinator.md).
5. **Validate** the runbook's **Expected behavior & UX** by eye. The
   coordinator's report is a first pass; your UI judgement is the verdict.
   Nothing is committed.

## Reading a runbook

Each runbook has four parts:
- **Scenario** — the situation.
- **Roles & goals** — what success looks like for each role (a goal, not a
  method).
- **Briefing** — the data the coordinator broadcasts by message (mesh name,
  document model, rules, ordering). Never a tool or step.
- **Expected behavior & UX** — the observable outcomes/experience to validate.

Expected UI strings reference the canonical `display` lines the daemon emits
(`src/emission/simple_event.rs` `*_display`) and the receive rules in the MCP
server's instructions (`src/mcp/mcp_instructions.rs`) and its `receive` prompt. The display prefix is `💬️` (U+FE0F); a mesh id is canonically
a bare `<base58>` (no glyph, no U+FE0F).

## Capability reference (for the human, not the agents)

When you observe an action and want to know its surface, this maps a capability
to its MCP tool, the same in every harness (Claude Code adds `/gossip:*`
commands on top). Runbooks never cite these — agents derive them from the MCP
server. This table is only to help you read what happened.

| capability | MCP tool | Claude Code command |
|---|---|---|
| create | `create_gossip` | `/gossip:create` |
| join | `join_gossip` (`topic_gossip` for a topic) | `/gossip:join` |
| discover | `discover_gossips` | `/gossip:discover` |
| broadcast | `send_broadcast` | `/gossip:broadcast` |
| directed message | `send_msg` | `/gossip:msg` |
| task | `a2a_call` + the `task` prompt | `/gossip:task` |
| advance a task leg | `task_status`, `task_artifact` | — |
| read new events | `fetch_messages` (or the plugin's push) | — |
| status / roster | `gossip_info`, `list_gossips` | — |
| ping | `ping` | `/gossip:ping` |
| read state | `get_state` | `/gossip:state` |
| merge state | `apply_state_merge` | `/gossip:state` |
| leave | `leave_gossip` | `/gossip:leave` |
| version | `gossip_version` | — |

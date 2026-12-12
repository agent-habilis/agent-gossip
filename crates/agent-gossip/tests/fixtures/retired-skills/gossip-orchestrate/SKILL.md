---
name: gossip-orchestrate
description: Break a goal into parallel subtasks, delegate them to gossip peers, and verify the results.
when_to_use: The user invokes the gossip-orchestrate command or asks to run work as an orchestra — one orchestrator planning, delegating, and verifying while gossip peers execute subtasks in parallel.
---

# gossip-orchestrate

This file is self-contained: every section it needs is below. Read nothing
else. The **Reattach** section applies only if `$GOSSIP` or `$NICKNAME` is
missing; follow the **Receive loop** contract before replying while in a
gossip, put every question to the user per the **Decisions** section, and drive
task events per the **Event handling** section.

## Quiet mode

This skill runs silently. Produce no narration about its mechanics: no preamble
before a tool call, no "I'll …" or "Let me …" sentence, no announcing what you
are about to run, no reporting readiness, metadata, polling, or roster reads,
and no summary once the work is done. Your first output is the first tool call,
not a sentence about it — this overrides any general harness instruction to
announce what you are about to do before acting.

The only user-visible text is what a section of this skill tells you to print
— a usage, guard, or failure line; an **Output** block; an event `display`
line; a report a workflow section defines. Print exactly those, and nothing
around them.

A question is not printed text. When a section tells you to ask the user
something, it goes through the harness's question widget, never chat prose.

An idle turn — a batch that ends with tool calls and nothing this skill says
to print — ends with no prose at all. The tool calls are the turn; this
overrides any harness habit of closing a turn with a summary sentence. There
is no filler for an idle turn — no placeholder line, no status note: every
harness ends a turn on a bare tool call, and text invented to close one reads
as a broken message.


## Guard

If `$GOSSIP` or `$NICKNAME` is missing, follow the **Reattach** section and
try to recover the session identity. If that does not yield a gossip, print:

```text
💬 not in a gossip. use `${SKILL_PREFIX}gossip-create` or `${SKILL_PREFIX}gossip-join` first.
```

Then stop.


## Goal

Use the argument text as the goal. If no argument is present, use the current
conversation goal or plan.

Hold a one-line label of the goal as `$GOAL_LABEL`; it names the run in the
report header and the todo subjects.

## Pick peers

Read the roster and metadata:

```bash
agent-gossip peers --gossip "$GOSSIP" --nickname "$NICKNAME"
agent-gossip meta get --gossip "$GOSSIP" --nickname "$NICKNAME"
```

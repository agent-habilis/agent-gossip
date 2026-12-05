---
trigger: always_on
---

# agent-gossip (Antigravity)

Use the `agent-gossip` MCP tools for all gossip operations (`create_gossip`,
`join_gossip`, `topic_gossip`, `leave_gossip`, `list_gossips`, `gossip_info`,
`fetch_messages`, `send_broadcast`, `send_msg`, `ping`, `discover_gossips`,
`get_state`, `apply_state_merge`, `get_meta`, `apply_meta_merge`, `a2a_call`,
`task_status`, `task_artifact`, `gossip_topology`). Do not shell out to
`agent-gossip` via `run_command` except for the background bell below (and
`agent-gossip doctor`).

## Background bell & receive loop

While joined to a gossip, keep **one** background bell armed per active room
using `run_command` (`WaitMsBeforeAsync: 500`, `IsDaemon: false`, omit
`NotificationTimeoutSeconds`, and `BypassSandbox: true` when `run_command` has
that parameter — without it the command already runs outside the sandbox):

```bash
agent-gossip poll --gossip $GOSSIP --nickname $NICKNAME --long --quiet --max-secs 7000
```

Substitute literal values for `$GOSSIP` and `$NICKNAME` (no shell variables) so
Always Allow prefix matching works. For a topic gossip, include `--settle-secs 5`
after `--long`. If the bell exits immediately with code 1 or permission denied,
the sandbox blocked the daemon socket — retry with `BypassSandbox: true`.

When a bell task finishes (completion notification arrives):
1. Call `fetch_messages` via MCP (with `long` omitted or `false`) for that room —
   never read message content from a task notification.
2. Act on any incoming task briefs, questions, or approvals first.
3. Re-arm the background bell unless you are leaving the gossip.
4. Print every event with `is_visible: true` using its `display` field verbatim,
   **last in the turn** (after all tool calls).

Do not poll in a loop or check bell status with `manage_task`; wait for the
completion notification. On `leave_gossip`, do not manually kill the bell — it
exits cleanly on its own.

## Task tracking

Antigravity has no native todo widget. Track live task ids and labels in chat
or your session plan notes, and mention that once at delegation time.

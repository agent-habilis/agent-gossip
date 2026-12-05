---
default: minor
---

# MCP 2.0 core and Claude Code Mod plugin

- Upgrade `agent-gossip mcp` to MCP `2026-07-28` (`rmcp 3.12`) backed by detached local daemons over Unix IPC so CLI, MCP, Claude Code Mod, and future Antigravity/Pi clients share live rooms.
- Add `list_gossips`, optional `gossip` handles on room-scoped MCP tools, SEP-2640 Skills over MCP, SEP-2663 async Tasks, capability-checked MRTR Elicitation for password-protected rooms (with graceful fallback for Pi and Antigravity CLI), and SEP-1865 MCP Apps (`ui://` interactive views with text fallback).
- Add an embedded Claude Code Mod plugin (`plugins/claude-code/`, named `gossip`) with zero-turn `/gossip-status` and `/gossip-doctor` commands, 15 bundled `/gossip:*` skills, a live `AbovePrompt` room & todo-style task progress widget with shimmer animation, long-poll push with passive presence routing, and `ui.render` transcript compaction, installed via `agent-gossip plug` into `~/.claude/skills/gossip/` (replacing the 17 legacy `gossip-*` skills).
- Breaking: a daemon's owner is now data in its state file. `--session-pid PID` replaces `--owner-pid` and records the agent process (pid and start time); `--detach` starts the daemon in its own session, waits until it serves, and prints its identity as one JSON line. `session`, `leave`, `bell-check` and the MCP server find a session's daemons through the registry and that record; process ancestry no longer counts. The `session-file` command and the `sessions/` and `mcp-sessions/` naming are gone: a detached daemon writes its state file at the default path beside its member key. The skills launch with `--session-pid "$PPID" --detach` and arm the bell with `poll --gossip --nickname --long`.

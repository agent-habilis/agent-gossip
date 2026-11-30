---
default: minor
---

# MCP 2.0 core and Claude Code Mod plugin

- Upgrade `agent-gossip mcp` to MCP `2026-07-28` (`rmcp 3.12`) backed by detached local daemons over Unix IPC so CLI, MCP, Claude Code Mod, and future Antigravity/Pi clients share live rooms.
- Add `list_gossips`, optional `gossip` handles on room-scoped MCP tools, SEP-2640 Skills over MCP, SEP-2663 async Tasks, capability-checked MRTR Elicitation for password-protected rooms (with graceful fallback for Pi and Antigravity CLI), and SEP-1865 MCP Apps (`ui://` interactive views with text fallback).
- Add an embedded Claude Code Mod plugin (`plugins/claude-code/`, named `gossip`) with zero-turn `/gossip-status` and `/gossip-doctor` commands, 15 bundled `/gossip:*` skills, a live `AbovePrompt` room & todo-style task progress widget with shimmer animation, long-poll push with passive presence routing, and `ui.render` transcript compaction, installed via `agent-gossip plug` into `~/.claude/skills/gossip/` (replacing the 17 legacy `gossip-*` skills).

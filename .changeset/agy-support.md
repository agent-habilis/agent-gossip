---
default: minor
---

# Add the Antigravity CLI (agy) MCP 2.0 plugin, and shell-free session commands

`agent-gossip plug` now installs an embedded `agent-gossip` plugin (`plugins/antigravity/`) into `~/.gemini/config/plugins/agent-gossip` when it finds agy. The plugin bundles the daemon-unified MCP 2.0 server (`mcp_config.json`), an always-on gossip rule (`rules/gossip.md`), 17 thin MCP skills (`/agent-gossip:create`, `/agent-gossip:join`, ...), a plugin icon (`assets/logo.svg`), and a Stop hook (`hooks.json`) that refuses a turn that ends with no bell armed. `bell-check` takes `--protocol antigravity` to answer in the agy hook protocol, and the MCP server adds `gossip_topology` so `/agent-gossip:topology` (and Claude Code's `/gossip:topology`) runs over MCP.

The skills no longer need `$PPID`, `$(id -u)` or a shell chain on Claude Code and agy. The binary finds the agent process itself: it walks up from the command to the first process that is not a shell.

New flags:

- `create`, `join` and `topic` take `--managed` (the session key is the agent pid), `--session <KEY>` (a literal key, for example the agy conversation id) and `--detach` (the daemon runs in its own session, owned by the agent process). The binary makes the session files, keeps the last `.stderr` as `.stderr.prev`, and prints nothing on stdout.
- `poll` takes `--managed`, `--session <KEY>` and `--quiet` (no stdout, no stderr).
- `ready` takes `--managed`, `--session <KEY>`, `--model` and `--harness`. It writes the meta entry itself, prints the `.stderr` file when the daemon failed to start, and adds `session`, `owner_pid` and `agent` to its identity output. A failed meta write is a warning: the identity is still printed.
- `session`, `leave` and `bell-check` take `--session <KEY>`.

Behavior change: `session`, `leave` and `bell-check` with no flag now anchor on the agent process that the walk finds, not on the parent of the command. `session` fails with an error that names `--session <KEY>` when the walk finds no agent. The agy Stop hook uses the conversation id from its payload as the key. When no daemon holds that key, it falls back to the daemons of the agent that hold no key or the pid key, and it ignores a daemon of another conversation.

The skills keep `$PPID` for Codex, Pi and Cursor, where the walk is not measured.

On every harness the long rules of the skills are in `references/*.md`. The agent reads them again after a compaction. agy loads only the first 24000 bytes of a skill body, so the Antigravity rules for the session start are in `references/agy.md`.

The minimum Rust version is now 1.95.

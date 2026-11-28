---
default: minor
---

# Add the Antigravity CLI (agy) to plug, and shell-free session commands

`agent-gossip plug` now installs an `agent-gossip` plugin into `~/.gemini/config/plugins` when it finds agy. The plugin carries the skills and a Stop hook that refuses a turn that ends with no bell armed. `bell-check` takes `--protocol antigravity` to answer in the agy hook protocol.

The skills no longer need `$PPID`, `$(id -u)` or a shell chain on Claude Code and agy. The binary finds the agent process itself: it walks up from the command to the first process that is not a shell.

New flags:

- `create`, `join` and `topic` take `--managed` (the session key is the agent pid), `--session <KEY>` (a literal key, for example the agy conversation id) and `--detach` (the daemon runs in its own session, owned by the agent process). The binary makes the session files, keeps the last `.stderr` as `.stderr.prev`, and prints nothing on stdout.
- `poll` takes `--managed`, `--session <KEY>` and `--quiet` (no stdout, no stderr).
- `ready` takes `--managed`, `--session <KEY>`, `--model` and `--harness`. It writes the meta entry itself, prints the `.stderr` file when the daemon failed to start, and adds `session`, `owner_pid` and `agent` to its identity output. A failed meta write is a warning: the identity is still printed.
- `session`, `leave` and `bell-check` take `--session <KEY>`.

Behavior change: `session`, `leave` and `bell-check` with no flag now anchor on the agent process that the walk finds, not on the parent of the command. `session` fails with an error that names `--session <KEY>` when the walk finds no agent. The agy Stop hook uses the conversation id from its payload as the key. When no daemon holds that key, it falls back to the daemons of the agent that hold no key or the pid key, and it ignores a daemon of another conversation.

The skills keep `$PPID` for Codex, Pi and Cursor, where the walk is not measured.

On every harness the long rules of the skills are in `references/*.md`. The agent reads them again after a compaction. agy loads only the first 24000 bytes of a skill body, so the Antigravity rules for the session start are in `references/agy.md`.

A denied connect to the daemon socket now says why. In a sandbox (`EPERM`) the error tells the agent to set `BypassSandbox` true in agy. For wrong file modes (`EACCES`) it names the permissions. `doctor` shows such a socket as a warning, also when a closed gossip folder hides it from the list: `doctor` tries the socket that each state file names. `leave` keeps the state file of a daemon behind a denied socket, or of a daemon that does not answer, and does not signal it, because the daemon can be alive. For a daemon that does not answer, the reason names the pid and says to run `leave` again, or `kill -9 <pid>` and then `leave` again.

The minimum Rust version is now 1.95.

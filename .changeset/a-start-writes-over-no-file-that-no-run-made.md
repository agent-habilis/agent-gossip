---
default: major
---

# A start writes over no file that no run made

A start takes a state path only if each file that its run writes or removes there is absent, empty, or was written by an earlier run. If not, the start fails before its first write, names the file, and keeps it as it is. A state path with the name of a companion file is refused: a name that ends in `.key`, `.key.lock`, `.run`, `.run.lock`, `.run.tmp`, `.tasks` or `.tasks.json`.

A task list beside a state file that the caller names is replaced or removed only when it names `agent-gossip` as its writer. A list that an earlier release left there names none, so the start refuses it: remove the file or give another state path.

A leave and the cleanup after a dead daemon remove no file there that no run wrote. The MCP tools give the same error as the CLI.

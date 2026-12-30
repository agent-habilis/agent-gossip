---
default: patch
---

# 2 state files never share a task list

`alice.state.json` and `alice.json` in 1 folder gave 1 task list, `alice.tasks.json`: 2 running daemons wrote over the list of each other, and the cleanup after a dead 1 removed the list of the live 1. A state file `<nick>.state.json`, the default, still has its list in `<nick>.tasks.json`. Each other `--state-file` name now has it in `<file name>.tasks`, so `daemon.json` gives `daemon.json.tasks`. A status line that reads the path from `tasks_file` in the state file needs no change.

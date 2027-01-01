---
default: patch
---

# A task always has a description

The `label` of `task_overdue`, of `task_gap`, of the task list and of `GetTask` is always a
string: a brief with no label is named by its first line of text, else by its file, else
`data`. The line of `task_overdue` names that description, and no task id.

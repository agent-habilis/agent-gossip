---
default: patch
---

# An agent gets all of the rules of the MCP server

Claude Code cuts the instructions of an MCP server after 4,096 characters, so an agent never got
the rules for the channel of an answer and for tasks. The instructions are short now, and the
detail is in the description of the tool that it concerns.
They also say that work that an agent asks of a peer is a task, which shows in the task list, and
no chat message.

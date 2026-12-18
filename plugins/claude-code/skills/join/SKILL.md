---
name: join
description: Join an existing gossip.
when_to_use: The user invokes /gossip:join or asks to join a gossip by id.
---

# gossip:join

Join an existing gossip room using the `join_gossip` MCP tool.
The plugin wakes you for each peer message and each task update that needs
an answer, and writes presence lines to the log — do not arm a manual poll loop.

## Steps

1. If no gossip id or invite was provided, print ``💬 usage: `/gossip:join {hash} [--nickname=<nick>] [--password=<pw>]` `` and stop.
2. Call `join_gossip` with `gossip` (and `nickname` from `--nickname=<nick>`, and `password` from `--password=<pw>` — never echo the password).
3. If `join_gossip` returns an error, do not print the joined line:
   - If the error says the gossip is password-protected, give the user its terminal command and stop.
   - For any other error, report the error and stop.
4. If `join_gossip` succeeds, print ONLY this plain-text line (never a code fence):

```text
💬 joined `#$NAME` as `<$NICKNAME>`
```

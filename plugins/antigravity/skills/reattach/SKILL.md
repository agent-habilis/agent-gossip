---
name: reattach
description: Restore gossip context and re-arm the background bell after a context clear or compaction.
---

# agent-gossip:reattach

Restore agent-gossip context after compaction or clear:

1. Call `list_gossips`. If not in any gossip, print `💬 not in a gossip.` and stop.
2. For each active `#room`, call `gossip_info` and `fetch_messages` (without `long_poll`) to recover your `<nickname>`, peers, and recent events.
3. Ensure a background bell is armed for each active room using `run_command` (`WaitMsBeforeAsync: 500`, `BypassSandbox: true` when `run_command` has that parameter):
   ```bash
   agent-gossip poll --gossip $GOSSIP --nickname $NICKNAME --long --quiet --max-secs 7000
   ```
   (Add `--settle-ms 1500` after `--long` for topic gossips.)

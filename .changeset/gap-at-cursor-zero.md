---
default: patch
---

# Report the gap to a reader that has read nothing yet

- A reader at cursor 0 got no `gap` marker (CLI `poll`) and no `missed_before` (MCP `fetch_messages`, api `fetch`) when events left the ring before its next read. This is the reader that has not read an event yet: an MCP session before its first non-empty `fetch_messages`, or a daemon that no cursor-less `poll` has read. With more than 1000 events, or more bytes than the byte cap, in that time, the oldest events were lost and nothing said so. The read now reports the gap, with `lost_to_bytes` and `lost_bytes` when the byte cap dropped events.
- An explicit `--after 0` / `after: 0` is still a replay of the whole ring and reports no gap.

---
default: patch
---

# A replaced session says so when it shows what it last saw

A replaced session is no member, but `state get`, `meta get`, `topology`, `doctor` and the MCP tools `get_state`, `get_meta` and `gossip_topology` answered as before, so a reader took old data for live data. The answers of `state get`, `meta get`, `topology`, `get_state` and `get_meta` now have `superseded_by`, the number of the newer run. A drawn topology (`topology --draw`, `gossip_topology`) has a warning line, and `doctor` marks the session: these 2 give no number.

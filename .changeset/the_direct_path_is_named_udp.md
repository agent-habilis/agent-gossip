---
default: minor
---

# The direct path is named `udp`

A reader of the JSON of `peers`, `topology`, `gossip_info` and the MCP tools must change 4 things:

- The path label `ip` is now `udp`.
- The label `unknown` is gone. `path` is absent in a row of `peers`, and `null` in a link of
  `topology`, when no connection to the peer is open.
- A joined label such as `ip+relay` is gone. `path` names what frames take now. A link of `topology`
  lists each open kind in `paths`, with `rtt_ms` and `pubkey` beside it.
- A member that joined as an observer has `"role": "observer"` in the roster.

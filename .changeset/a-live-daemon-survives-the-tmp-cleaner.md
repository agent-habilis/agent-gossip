---
default: major
---

# A live daemon survives the cleaner of old temp files

The engine pin moves to habilis-network 0.9.1. A live daemon keeps its runtime files fresh, and it makes its lock files, its member key, its run counter and its tracing log again after a cleaner of old temp files deletes them. A second start of the same nickname is refused while the first daemon runs, and an MCP join reports the refusal as `invalid_request` with `data.reason` `daemon_runs` and `data.holder`. `session` reports a room whose registry file is gone. A state write with an integer beyond 2^53 - 1 is refused with the reason `unsafe_integer`.

Breaking: `MeshListing.peers` of the api module is a `JsUint` (the JS-safe integer of the engine), not a `usize`.

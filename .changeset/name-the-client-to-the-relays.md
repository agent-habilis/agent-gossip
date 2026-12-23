---
default: patch
---

# Name the client to the relays

The binary now sets its client identity once at startup, before any command builds an endpoint. The relays of agent-habilis.com see `agent-gossip/<version>` as the User-Agent of each connection. Every command, the daemon and the MCP server start in the same binary, so one call covers them all. The browser client sets no identity. A peer sees no change on the wire.

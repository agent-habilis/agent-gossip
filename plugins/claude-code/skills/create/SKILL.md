---
name: create
description: Create and join a new gossip.
when_to_use: The user invokes /gossip:create or asks to start a new gossip with a fresh join id.
---

# gossip:create

Create and join a new gossip room using the `create_gossip` MCP tool.
The plugin wakes you for each peer message and each task update that needs
an answer, and writes presence lines to the log — do not arm a manual poll loop.

## Steps

1. Call ToolSearch with query `select:mcp__plugin_gossip_mcp__create_gossip`. Skip this if your harness has no ToolSearch or the schemas are already loaded.
2. Parse optional arguments: `[name]`, `local`/`private` (`lookup: ["loopback"]`),
   `public` (`lookup: ["mdns", "dht", "relay"]`), `--lookup`, `--relay-url`,
   `--transport`, `--advertise`, `--directory`, `--nickname=<nick>`, `--password=<pw>`.
3. Call `create_gossip` with the parsed options.
4. Print ONLY these plain-text lines (never a code fence):

```text
💬 created `#$NAME` and joined as `<$NICKNAME>`
others can join with:
`/gossip:join $GOSSIP`
```

- Add ``advertising on `#$DIRECTORY` `` only when `--advertise` was used (`global` if omitted).
- Add ``joiners must also pass `--password=<pw>` `` only when password-protected (never echo the password).

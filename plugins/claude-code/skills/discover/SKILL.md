---
name: discover
description: Browse advertised gossips.
when_to_use: The user invokes /gossip:discover or asks to discover gossips in a directory.
---

# gossip:discover

Browse advertised gossips using `discover_gossips`.

## Steps

1. Optional first argument is the directory name (`$DIR`, default `global`).
2. Call `discover_gossips` (passing `directory` if given).
3. If nothing is found, print ONLY: ``💬 no gossips in `#$DIR` yet`` and stop.
4. Otherwise, present the discovered `#rooms` (most peers first) and ask the user which one to join; when selected, invoke `join_gossip`.

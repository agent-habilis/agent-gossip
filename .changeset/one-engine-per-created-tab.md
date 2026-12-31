---
default: patch
---

# Start one engine in the tab that creates a gossip

The browser tab that created a gossip started two engines of that gossip: one when it created the gossip and a second when its room opened. The room now keeps the engine that the create step started, so the tab runs one engine for its gossip. Opening another gossip leaves the kept engine.

---
default: patch
---

# Wait for the closes of a fetch before the CLI exits

`agent-gossip a2a fetch` now waits up to 5 s for the closes of the connections it gave up, so the provider sees each close at once and not after its idle timeout.

---
default: patch
---

# Wait for the closes of a fetch before the CLI exits

`agent-gossip a2a fetch` now waits up to 5 s for the closes of the connections it gave up, so the provider sees each close at once and not after its idle timeout. A start whose IPC socket path is over the limit of the platform now fails and names the path, its length and the limit. A write to the shared state can now be refused with two new reasons, `version_exhausted` and `unsafe_integer`, which a script reads in the `reason` field of the reply. A peer sees no change on the wire.

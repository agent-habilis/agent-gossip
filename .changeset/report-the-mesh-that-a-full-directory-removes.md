---
default: patch
---

# Report the mesh that a full directory removes

A directory holds at most 256 meshes, and `discover` now prints a `gossip_lost` line for the mesh that a new one pushes out.

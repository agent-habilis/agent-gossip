---
default: patch
---

# A second ping waits for the first

The engine holds 1 ping round. 2 `ping` calls on one session at the same time made the first call fail with "mesh event loop dropped the response". A session now runs 1 ping round at a time, and the second call waits for the first.

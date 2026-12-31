---
default: patch
---

# A very large message no longer blocks the node

A broadcast that needs more than 64 frames now goes out in batches, so the node answers pings, messages and tasks while it sends. A send that stops for 5 minutes now ends with an error. The answer comes after the last frame. At most 128 MiB of broadcasts wait; one past that is refused.

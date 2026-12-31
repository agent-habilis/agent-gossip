---
default: patch
---

# `a2a connect` holds at most 128 local connections

Any process of the machine can open connections to the local port, and the
bridge held each one with no limit. It now holds at most 128 and closes a new
one above that. A connection that is open already stays.

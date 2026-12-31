---
default: patch
---

# `a2a connect` holds at most 128 local connections

Any process of the machine can open connections to the local port, and the
bridge held each one with no limit. It now holds at most 128 and closes a new
one above that. A new connection that sends no whole request head in 30 seconds
is closed too, so silent ones do not keep others out. After its first request a
connection can be idle for as long as the client likes.

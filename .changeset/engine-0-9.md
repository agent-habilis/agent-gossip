---
default: patch
---

# Update the engine to habilis-network 0.9.5

It fixes the UDP receive loop on macOS. One change of 0.9 shows in the app: a write to `state` or `meta` that holds an integer above 2^53 - 1 is refused, with the reason `unsafe_integer`. Write such a number as a string.

If a daemon of an older version writes such a number to `state`, a daemon of this version does not show that write, and does not show any later `state` write of that daemon. Chat still works, and nothing reports the loss. A time in nanoseconds is such a number. Remove the number on the older daemon: its later writes then show at once.

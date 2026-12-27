---
default: patch
---

# A first read is told what the session lost

A read with no `--after` starts after the last event that the session read, and after position 0 while it read none. When events after that position are gone, the answer leads with the `gap` line, on the first read too. A peek shows the line and leaves it to the session.

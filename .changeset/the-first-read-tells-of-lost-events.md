---
default: patch
---

# The first read tells of lost events

A first read with no cursor did not say that the daemon had dropped older events.
Now it starts with a `gap` line, as each later read does.

---
default: patch
---

# Put the marker of lost events before the event that follows the gap

A consumer of an event feed that was full could get the event after a gap first, and the count of the lost events second.

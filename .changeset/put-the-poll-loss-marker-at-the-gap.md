---
default: patch
---

# Put the loss marker of the event poll at its gap

A reader that polls for events could get the loss marker away from the events that were lost. The marker now comes where the events were lost, before the events that follow them.

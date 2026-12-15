---
default: patch
---

# Do not send a cancel back to the peer that canceled the task

- When the peer ended a task with a cancel, and a leg of that peer arrived after the cancel (a beat or a check-in that a relay delivered late), this node sent a `canceled` status back to the peer, with an old `mesh:seq`. A worker did the same for a task that its sender canceled. A node now sends the end of a task again only when it ended the task itself: by its own terminal status, by the task timeout, or because the peer left.

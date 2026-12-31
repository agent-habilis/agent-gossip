---
default: patch
---

# The web room runs the same code as the CLI

A broadcast from a tab is split when it is large, and it gives an error with its reason when it was
not sent. The roster of a tab drops a peer that timed out. A tab does not show a message that was
sent before it joined, as the CLI does not. A tab holds up to 16 direct
connections, as the CLI does.

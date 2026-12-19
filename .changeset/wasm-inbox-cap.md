---
default: patch
---

# Cap the message buffer of the browser client at 8 MiB

The browser client kept every message it received for as long as the tab stayed open, so a tab that ran for days used more and more memory. The client and the room page now keep at most 8 MiB of messages and drop the oldest first. The newest message always stays, even if it alone is larger.

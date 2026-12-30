---
default: patch
---

# Cap the messages that the browser client keeps at 8 MiB

The browser client and its room page kept every message for as long as the tab stayed open, so a tab that ran for days used more and more memory. Both now keep a limited log and drop the oldest first. The client keeps at most 8 MiB, counted as the bytes of sender and text plus a fixed size for each message. The page keeps at most 8 Mi characters of sender and text. In both, the newest message stays even if it alone is larger.

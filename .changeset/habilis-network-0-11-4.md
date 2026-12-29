---
default: patch
---

# Connections to a relay and joins are more reliable

The app now uses habilis-network 0.11.4 (it used 0.11.0).

- A slow answer of a relay to a regular ping no longer closes a good connection.
- A joiner links at once when the first relay of the list is full, stopped or out of its reach. Before, it could start a second group, and the 2 groups joined after a minute or more.
- When the member that holds the meeting point leaves, the other members take turns to replace it, so 2 of them seldom claim it together. The new holder can come up to 8 s later when the first members in turn cannot claim.
- A peer that is reached through another member hears a leave at once. Before, it could wait 9 to 13 s.
- A message for a relay connection that just closed for idleness is sent, not dropped.

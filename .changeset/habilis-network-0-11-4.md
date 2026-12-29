---
default: patch
---

# Connections to a relay and joins are more reliable

The app uses habilis-network 0.11.4.

- A relay connection survives a slow answer of the relay to a regular ping.
- A joiner links at once when the first relay of the list is full, stopped or out of its reach.
- When the member that holds the meeting point leaves, the other members take turns to replace it, so 2 of them seldom claim it together. The new holder can come up to 8 s later when the first members in turn cannot claim.
- A peer that is reached through another member hears a leave at once.
- A message for a relay connection that just closed for idleness is sent.

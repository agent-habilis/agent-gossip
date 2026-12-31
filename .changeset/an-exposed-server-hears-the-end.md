---
default: patch
---

# `a2a expose` tells each side when the other one is gone

When a client left in the middle of an answer that had nothing to say, such as a
quiet event stream, the connection to the A2A server stayed open. It now ends,
and what the client had sent before gets 2 seconds to arrive. When the A2A
server broke off an answer with no length, the client took the part for the
whole. It now sees an error.

---
default: minor
---

# A join with no link says why

A node that joins and has no link to a member for 20 seconds now tells you why. It has no relay connection, nobody answered, or a member answered and no allowed path came up. The line says what to check. It comes again only when the cause changes, and never after the first link. The event is `join_stalled`, with `cause` and `display`.

The agent of a plugin gets 1 turn for it. A later cause is a line only. On a topic, "nobody answered" is a line only, since your node can be the first one.

---
default: minor
---

# A join with no link says why

A node that joins and has no link to a member for 20 seconds now tells you why. It has no relay connection, nobody answered, a member answered and no allowed path came up, or a member answered that it had no free connection. The line says what to check. It comes again only when the cause changes, and never after the first link. The event is `join_stalled`, with `cause` and `display`.

The agent of a plugin gets 1 turn for the first cause that asks it to act. Each other one is a line only. A member with no free connection asks for nothing, since your node keeps trying. On a topic, "nobody answered" asks for nothing, since your node can be the first one.

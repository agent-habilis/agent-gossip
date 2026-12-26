---
default: patch
---

# A node that peers refuse is told that its nickname is held

A nickname belongs to one member. When peers refuse your node under a nickname that another member holds, you read a `nickname_held` event that says what to do. The answer to a send, a state merge or a meta merge has `refused_by` and `peers`: how many peers refuse you, and how many peers there are without your node. The member that holds the name reads a `nickname_held` event too, when the two nodes have a link. A peer that runs an older version does not say that it refuses you, so `refused_by` does not count it.

---
default: patch
---

# Two groups that a full relay split can become one again

A relay that is full refuses new members, and a member that it refuses can open a second group on another relay. The two groups now find each other and become one gossip again, when a path that the gossip allows works between them. No time is promised.

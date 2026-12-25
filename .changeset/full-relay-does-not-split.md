---
default: patch
---

# A full relay does not leave a gossip split in two

A relay that is full refuses new members, and a member that it refuses can open a second group on another relay. The two groups now become one gossip again, with no time promised.

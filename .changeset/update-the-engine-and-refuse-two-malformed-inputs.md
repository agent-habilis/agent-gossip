---
default: patch
---

# Refuse 2 malformed inputs and close a connection with refused cells

The update of the engine refuses a blob ticket that writes its relay URL in another spelling. It also refuses a multihop cell that has bytes after it. A connection on which a multihop receiver refused each cell for 5 s is now closed, and the neighbor dials again.

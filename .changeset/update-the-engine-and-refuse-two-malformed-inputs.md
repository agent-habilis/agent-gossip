---
default: patch
---

# Refuse a relay URL in another spelling and a cell with extra bytes

The update of the engine refuses a blob ticket that writes its relay URL in another spelling. It also refuses a multihop cell that has bytes after it.

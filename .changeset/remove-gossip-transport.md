---
default: major
---

# Remove the gossip transport

`--transport` and the `transport` argument of `create_gossip` no longer accept `gossip`. Multihop reaches a peer with no direct path at a lower cost to the mesh, because only the members on the route carry the payload, not every member. A gossip id that names the gossip transport is refused.

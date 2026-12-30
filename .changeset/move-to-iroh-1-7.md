---
default: major
---

# Move to iroh 1.7

The app now runs on iroh 1.7, through `habilis-network` 0.12.0.

A member of 0.22 and a member of this version do not find each other by mDNS alone. A room with mDNS as its only lookup needs one version on all members. A room with a relay or the DHT still links them.

A start whose IPC socket path is over the limit of the platform now fails and names the path, its length and the limit.

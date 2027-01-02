---
default: major
---

# Ids and tickets are URL-safe Base64, and file names hold no raw id or nickname

A gossip id, an invite, a blob ticket and an a2a ticket are written in the URL-safe Base64 alphabet
with no padding. An id of an earlier release is not read: make a new one. The wire version is 19.0,
so a member of another version says "unsupported protocol version".

The folder of a gossip under the runtime base is a hash of its whole id, and the files of a member
hold its nickname only when that is safe on every file system. Stop a running daemon before the
upgrade: the new build does not find its files. The `path` of a peer reads `udp`, not `ip`.

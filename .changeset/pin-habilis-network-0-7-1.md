---
default: patch
---

# Refuse an unsafe runtime base in the IPC client and the daemon registry

The engine now refuses a runtime base that is a link, a file, a folder of another user, or a folder that group
or others can write, before a client connects or the registry lists daemons.

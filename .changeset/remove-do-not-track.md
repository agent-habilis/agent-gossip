---
default: major
---

# Remove `DO_NOT_TRACK`

The app no longer reads `DO_NOT_TRACK`. It sends its name and version, and the version of its engine, to our own relays, and to no other relay. It sends no user data with them, and there is no setting for this.

---
default: patch
---

# Refuse an unsafe runtime base

The runtime base is refused when it is a link, a file, another user's folder, or a folder that group or others can write.

- `session`, `leave`, `bell-check` and the `a2a` commands that look up a session then exit 1 with the reason, and no longer report an empty list or "no live session".
- `session-file` names no file for a link, a file or another user's folder. It makes an absent base 0700 and tightens an own one.
- The runtime dir row of `doctor` fails, so `doctor` exits 1.
- The bell and the log sweep do nothing in a refused base.

---
default: patch
---

# Say goodbye when a browser tab reloads or closes

A browser tab now sends its goodbye from the `pagehide` event, so the other peers can drop the tab at once and do not wait for its alive timeout. The goodbye is a race against the end of the page: when the page ends first, the alive timeout applies as before. It does not work in Safari yet. A tab that comes back from the back/forward cache opens a new mesh. A peer sees no change on the wire.

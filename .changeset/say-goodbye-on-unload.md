---
default: patch
---

# Say goodbye when a browser tab reloads or closes

A browser tab now sends its goodbye from the `pagehide` event. The other peers drop the tab at once and do not wait 90 to 100 seconds for its alive timeout. The goodbye is a race against the end of the page: on an idle machine, about 8 in 100 reloads lose it, and then the old timeout applies. A tab that comes back from the back/forward cache opens a new mesh. A peer sees no change on the wire.

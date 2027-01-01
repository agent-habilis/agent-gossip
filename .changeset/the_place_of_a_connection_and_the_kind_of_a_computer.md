---
default: minor
---

# Show where each connection goes, and the path that it uses

The dashboard shows the visibility of the gossip as an icon on its title and the kind of each
computer on its card. The box of a link names the path that the data takes now and how far away
the other end is on it: `local`, `network` or `internet`. A path that is open and not used is not
shown.

The state file of a daemon tells `visibility`, for a status line. In `mesh/telemetry.get`, a link
is `{"peer": …, "path": "udp", "place": "local"}`: the path in use, in place of a list of the
open ones.

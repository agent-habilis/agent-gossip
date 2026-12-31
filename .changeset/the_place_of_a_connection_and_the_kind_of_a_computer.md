---
default: minor
---

# Name the visibility of a gossip and the kind of the computer in the state file

The state file of a daemon tells `visibility` (`local`, `network` or `internet`) and `computer`
(`laptop`, `desktop`, `mini`, `tower` or `server`, absent when not known), for a status line.

The topology screen shows them as icons on its title and its cards, and the box of a link names the
place of its path. In `mesh/telemetry.get`, each entry of the `paths` of a link is now an object,
`{"path": "udp", "place": "local"}`, in place of a word.

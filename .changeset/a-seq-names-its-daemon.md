---
default: patch
---

# A `seq` from before a restart of the daemon takes nothing from the new one

Each daemon numbered its events from 1. A late `ack`, or an `--after`, of the daemon before then named events of the new one: the `ack` marked them read, so they never arrived, and the `--after` hid them. Each daemon now starts its numbers at a point that it draws at random, so a `seq` names the daemon that gave it. A `seq` that the daemon did not give, below its first one or above its newest one, has read nothing: `--after` replays from the first event, and `ack` does nothing. A `seq` is a large number now, below 2^53.

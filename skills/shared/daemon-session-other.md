## Daemon session on other harnesses

Never drop the `> /dev/null`. A harness writes a background command's output
to a file, and the daemon's JSON stdout carries every message body, so
discarding it is the only thing keeping bodies off disk. stderr goes to the
session's `.stderr` file instead — errors only, never message bodies — so the
gate script can print it when `ready` fails (wrong password, protected gossip).
The launch first moves the previous `.stderr` to `.stderr.prev`, so a relaunch
keeps the last errors of a daemon that died, and if that move fails the launch
stops, so the old file is never truncated. Diagnostics also land in the
daemon's own log, where bodies are redacted. Do not parse daemon stdout or logs
on this path, and read `.stderr` only through the gate's failure branch.

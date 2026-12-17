---
default: minor
---

# Warn when the binary is out of date

After `create`, `join` and `topic`, agent-gossip asks agent-gossip.com for the latest release and prints one warning line, with a link to the update docs, when this binary is older. The request carries only the version of the binary. Turn it off with `AGENT_GOSSIP_NO_UPDATE_CHECK=1`, `DO_NOT_TRACK=1`, or `CI=1`; `agent-gossip doctor` shows whether the check is on.

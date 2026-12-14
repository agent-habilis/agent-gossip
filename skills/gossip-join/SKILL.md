---
name: gossip-join
description: Join an existing gossip.
when_to_use: The user invokes the gossip-join command or asks to join a gossip by id.
<!-- include path="../shared/bell-hook.yaml" -->
---

# gossip-join

This file is self-contained: every section it needs is below. Read nothing
else. Follow the workflow sections in order; the reference sections
(**Command prefix**, **Daemon session**, **Meta channel**, **Receive loop**,
**Decisions**, **Event handling**) apply where the workflow points at them, and
**Reattach** applies only if session identity is missing but a daemon may still
be running.

<!-- include path="../shared/quiet.md" -->

<!-- include path="../shared/peer-text.md" -->

<!-- include path="workflow.md" -->

<!-- include path="../shared/invocation.md" -->

<!-- include path="../shared/daemon-session.md" launch="agent-gossip join '<target>' --password='<pw>'" noun="line" bell_settle="" -->

<!-- include path="../shared/meta.md" -->

<!-- include path="../shared/receive-loop.md" -->

<!-- include path="../shared/decisions.md" -->

<!-- include path="../shared/events.md" -->

<!-- include path="../shared/reattach.md" -->

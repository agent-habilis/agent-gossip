---
type: Trap
title: A test run in a background subshell ignores SIGINT
description: A script that starts tests with `( … ) &` makes its children inherit an ignored SIGINT, so a test that stops a node with SIGINT can hang.
tags:
  - tests
  - signals
  - shell
status: draft
generated:
  by: claude-code/2.1.355
  at: "2027-01-02T01:46:25Z"
---

# Trap

A shell that is not interactive starts a background job with SIGINT ignored, and each child process inherits that. sh, bash and zsh all do it.

`crates/agent-gossip/tests/gossip_network.rs` stops nodes with `sigint()` and then waits for the exit. Started from `( … ) &` in a script, it hung and looked like a fault in the product.

# What to do

Do not start the tests with `&` in a script. Use the background mode of your harness, or a second terminal, also when you want a load beside another test.

To check a shell, run this in a script. It prints `1`, which means ignored:

```sh
( python3 -c 'import signal; print(signal.getsignal(signal.SIGINT))' ) &
wait
```

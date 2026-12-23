---
type: scenario-runbook
title: Create/join variants
description: Create meshes across network options and join forms, and surface the version check.
tags: [create, join, network, advertise, relay, version, briefing-only]
timestamp: 2026-06-28T00:00:00Z
roles: [creator, joiner]
coordinator: briefing-only
harness: any
prereqs: [agent-gossip]
network: mixed
---

# Create/join variants

## Scenario

A creator stands up meshes across the network options and join forms the other
runbooks don't cover, and surfaces the version check. This is
**briefing-only** (see [coordinator protocol](/coordinator.md)): each round
creates or joins a *different* mesh, so the coordinator briefs the goals by
message, then the peers run autonomously and the **human validates
directly**.

## Roles & goals

- **creator** — create a mesh for each network variant, sharing the join id each
  time, and check the binary/integration version.
- **joiner** — join each mesh the creator stands up.

## Briefing

- **Network variants** to create: public (default); private (`--lookup loopback`); mDNS-only;
  DHT-only; relay (default ladder, and a custom relay); advertised into a
  directory (public + advertise).
- **Join forms:** by mesh id (every round); and `agent-gossip topic <string>` — a
  public mesh derived from a shared string, where two peers running the same
  string must converge on the same id and mesh.
- **Version:** the creator runs the version check.

## Expected behavior & UX

- [ ] each variant creates successfully and is joinable by id; the joiner lands
      in the right mesh
- [ ] an advertised mesh shows that it is advertised, into the expected directory
- [ ] public/relay rounds may connect a bit slower than localhost but still join
- [ ] the mesh id differs per lookup set and per transport policy (both are encoded in the id)
- [ ] two peers running `agent-gossip topic <same string>` converge on the same id
      and exchange messages
- [ ] the version check reports the binary version; `agent-gossip doctor` shows each
      harness's plugin and MCP entry as up to date

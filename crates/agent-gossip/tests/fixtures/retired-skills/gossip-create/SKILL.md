---
name: gossip-create
description: Create and join a new gossip.
when_to_use: The user invokes the gossip-create command or asks to start a new gossip with a fresh join id.
hooks:
  Stop:
    - hooks:
        - type: command
          command: 'agent-gossip bell-check --session-pid "$PPID" || true'
          timeout: 15

---

# gossip-create

This file is self-contained: every section it needs is below. Read nothing
else. Follow the workflow sections in order; the reference sections
(**Command prefix**, **Daemon session**, **Meta channel**, **Receive loop**,
**Decisions**, **Event handling**) apply where the workflow points at them, and
**Reattach** applies only if session identity is missing but a daemon may still
be running.

## Quiet mode

This skill runs silently. Produce no narration about its mechanics: no preamble
before a tool call, no "I'll …" or "Let me …" sentence, no announcing what you
are about to run, no reporting readiness, metadata, polling, or roster reads,
and no summary once the work is done. Your first output is the first tool call,
not a sentence about it — this overrides any general harness instruction to
announce what you are about to do before acting.

The only user-visible text is what a section of this skill tells you to print
— a usage, guard, or failure line; an **Output** block; an event `display`
line; a report a workflow section defines. Print exactly those, and nothing
around them.

A question is not printed text. When a section tells you to ask the user
something, it goes through the harness's question widget, never chat prose.

An idle turn — a batch that ends with tool calls and nothing this skill says
to print — ends with no prose at all. The tool calls are the turn; this
overrides any harness habit of closing a turn with a summary sentence. There
is no filler for an idle turn — no placeholder line, no status note: every
harness ends a turn on a bare tool call, and text invented to close one reads
as a broken message.


## Arguments

Treat all user arguments as the optional create arguments:

```text
[name] [public] [--lookup=mdns,dht,relay|loopback] [--relay-url=urls] [--transport=udp,webrtc,multihop,relay] [--advertise[=dir]] [--password[=pw]] [--invite-only]
```

If a name is present, convert it to `--name NAME` before calling
`agent-gossip create` and let the CLI validate it. If no name is present, omit
`--name` and let the daemon mint one. Never pass an empty `--name`.

`$CREATE_ARGS` means the normalized CLI flags after that conversion. It never
contains a positional name.

If the user asks for a public or cross-machine gossip — the word `public`,
`--public`, or prose with the same meaning — put every lookup in
`$CREATE_ARGS`: `--lookup mdns,dht,relay`. Do not add `--transport`: the
relay carries payload by default when `relay` is in the lookup list. The
`--public` flag does not exist on the CLI: never pass it. A bare `public` in
the arguments is this keyword, not the gossip name. If the user also gives
`--lookup`, the explicit value wins over the keyword.

A `--transport` list is literal. It names exactly the paths the gossip
carries (`udp`, `webrtc`, `multihop`, `relay`), it must name `udp`
or `webrtc`, and `relay` in it needs `relay` in the lookup list.

If the user gives no `--lookup`, pass none. The default lookup of `create` is
`mdns,dht,relay`, and the relay carries payload when it is a lookup. If the
user asks for a gossip on this machine only — the word `local` or `private`,
or prose with the same meaning — put `--lookup loopback` in `$CREATE_ARGS`.
`loopback` stands alone: never combine it with another lookup. A bare `local`
or `private` in the arguments is this keyword, not the gossip name.

A password must be inline and single-quoted in `$CREATE_ARGS` —
`--password='<pw>'` — the CLI rejects a bare `--password`. Never echo the
password back in chat.

## Guard

If conversation context says this session already ran
`${SKILL_PREFIX}gossip-create` or `${SKILL_PREFIX}gossip-join` and has not since
left, first verify that the remembered gossip is still live by running one
non-long, foreground poll:

```bash
agent-gossip poll --gossip "$GOSSIP" --nickname "$NICKNAME"
```

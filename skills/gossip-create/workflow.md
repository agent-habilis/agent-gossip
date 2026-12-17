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

If the check succeeds, handle any returned events per the **Event handling**
section, print:

```text
💬 already in a gossip. use `${SKILL_PREFIX}gossip-leave` first if you want to create a new one.
```

Then stop.

If the check says no active gossip server is running for `$NICKNAME`, clear
`$GOSSIP`, `$NAME`, `$NICKNAME`, and any poll handle, then continue with
creation. Do not print the guard for a dead remembered gossip.

If context was cleared and gossip identity is missing, use the **Reattach**
section only when the requested action needs an existing gossip. Creating a
new gossip does not require reattach unless the guard is ambiguous.

## Create

Start the session per the **Daemon session** section below — one message,
three parallel tool calls. Hold `$GOSSIP`, `$NAME`, and `$NICKNAME` from the
gate script's output. If any value is missing, print `💬 failed to create
gossip` and stop.

## Output

Print exactly these lines as plain chat text — never the fence:

```text
💬 created `#$NAME` and joined as `<$NICKNAME>`
others can join with:
`${SKILL_PREFIX}gossip-join $GOSSIP`
advertising on `#$DIRECTORY`
joiners must also pass `--password=<pw>`
```

The first three lines are unconditional — always print the `others can join
with:` line and the command line below it, on every create, whatever flags were
passed. Nothing else hands the user the join id at creation time, and a create
reported without it is a failed create. The command line holds the command and
nothing else, so that one triple-click copies it.

The last two lines are conditional:

- `advertising on …` only when `--advertise` was used; for bare `--advertise`,
  `$DIRECTORY` is `global`. Omit it entirely otherwise.
- `joiners must also pass …` only when `--password` was used. Never print the
  password itself — it is shared out of band.

If the ready output carries `drift`, print it verbatim after the confirmation
block.

If it carries `update`, also print its `display` verbatim, on its own line after
the `drift` line (or after the confirmation block when there is no `drift`).

## After readiness

Identity and meta are already reported by the gate script; the bell is already
armed. Handle every later daemon event per the **Receive loop** and **Event
handling** sections.

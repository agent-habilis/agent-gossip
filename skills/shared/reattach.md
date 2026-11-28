## Reattach

Use this when `$GOSSIP`, `$NAME`, or `$NICKNAME` are missing and the current
skill needs an existing gossip — or whenever the workflow directs you here
unconditionally; that direction outranks this gate.

On Claude Code run:

```bash claude
agent-gossip session
```

On any other harness, except Antigravity, run:

```bash
agent-gossip session --session-pid "$PPID"
```

`$PPID` inside the shell tool is the agent process whose daemons are parented
under. On Antigravity run this instead. `$CONVERSATION` is the conversation id
in your `<user_information>`: write that id itself in place of `$CONVERSATION`. If the session
started with `--managed`, it has no conversation key: run `agent-gossip session`
with no flag.

```bash agy
agent-gossip session --session $CONVERSATION
```

Result handling:

- Exactly one session: adopt its `gossip`, `name`, and `nickname` as `$GOSSIP`,
  `$NAME`, and `$NICKNAME`, and its `pubkey` as `$PUBKEY` (the author key, the
  slot of your meta entry); when it carries `topic`, hold that too — the bell
  guard's re-arm needs it.
- No sessions: report that this session is not in a gossip. If
  `/tmp/agent-gossip-$(id -u)/sessions/${PPID}.stderr` is not empty, a daemon
  of this session stopped with an error: show that file to the user as the
  reason.
- Several sessions: put the choice to the user per the **Decisions** section,
  one option per session, labelled `#name <nickname>`.

Ignore `other_sessions`; those daemons belong to other agent sessions.

After adopting a session, run the **Bell guard** below before the workflow's
first re-arm; its re-arm path uses the **Receive loop**'s command, so any
skill including this section must include that one too.

<!-- include path="bell-guard.md" -->


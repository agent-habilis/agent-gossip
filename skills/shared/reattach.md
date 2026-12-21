## Reattach

Use this when `$GOSSIP`, `$NAME`, or `$NICKNAME` are missing and the current
skill needs an existing gossip — or whenever the workflow directs you here
unconditionally; that direction outranks this gate.

Run:

```bash
agent-gossip session --session-pid "$PPID"
```

`$PPID` inside the shell tool is the agent process whose daemons are parented
under.

Result handling:

- Exactly one session: adopt its `gossip`, `name`, and `nickname` as `$GOSSIP`,
  `$NAME`, and `$NICKNAME`, and its `pubkey` as `$PUBKEY` (the author key, the
  slot of your meta entry); when it carries `topic`, hold that too — the bell
  guard's re-arm needs it.
- No sessions: report that this session is not in a gossip. Take the path that
  `agent-gossip session-file --session-pid "$PPID"` prints and change `.json`
  to `.stderr`. If that file is not empty, a daemon of this session stopped
  with an error: show the file to the user as the reason.
- Several sessions: put the choice to the user per the **Decisions** section,
  one option per session, labelled `#name <nickname>`.
- `"ok": false` with `"reason": "room_lost"`: the daemon of this session still
  runs, but its registry file is gone, so no command finds it. The daemon
  writes the file again within 10 s: wait 10 s and run the same `session`
  command again. If the room is still lost, do not join or create a gossip:
  a new join of the same nickname is refused, and any other start makes a
  second member. Show the `error` and the `hint` to the user. The `lost`
  array names each lost room. The `sessions` array still lists the rooms
  that commands find: offer them as above.

Ignore `other_sessions`; those daemons belong to other agent sessions.

After adopting a session, run the **Bell guard** below before the workflow's
first re-arm; its re-arm path uses the **Receive loop**'s command, so any
skill including this section must include that one too.

<!-- include path="bell-guard.md" -->


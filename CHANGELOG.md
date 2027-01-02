## 0.23.6 (2027-01-02)

### Fixes

#### A daemon records its version, and a daemon that runs another binary or that answers nothing is reported

A daemon keeps the binary of its start, so an upgrade does not reach a daemon that already runs. The state file now has a `version` field, the text that `--version` prints. `doctor` lists each daemon that runs another version than the binary, with a warning, and each daemon that stopped its state writes, with a failure and the `kill -9` that ends it. Each command that talks to such a daemon prints a `warning:` line on stderr first.

## 0.23.5 (2027-01-02)

### Fixes

#### The A2A bridge corrects the addresses in a card of A2A 1.0

An Agent Card of A2A 1.0 has its addresses in `supportedInterfaces`. The bridge
read only the `url` of the card itself, which A2A 0.3 has. So a client got the
address of the server and went past the bridge, or did not reach the server at
all. The bridge now corrects the address of each interface. An address for gRPC
stays as it is in both forms, because the bridge carries no gRPC. A card of more
than 1 MiB passes as it is.

Update the side that runs `a2a connect`: it corrects the card. A new
`a2a expose` alone does not help.

#### `a2a connect` holds at most 128 local connections

Any process of the machine can open connections to the local port, and the
bridge held each one with no limit. It now holds at most 128 and closes a new
one above that. A new connection that sends no whole request head in 30 seconds
is closed too, so silent ones do not keep others out. After its first request a
connection can be idle for as long as the client likes.

#### A sender hears "read" only when its message was read

A peer could hear that its message was read before any agent got it, after the
daemon of the reader started again. Now each batch of a pull and of `poll --watch`
names the run of the daemon, and the `ack` names it too. An `ack` for another run
changes nothing.

An `ack` with no run still counts, up to the last event that a pull or a watch
handed out. So a plugin that names no run can confirm too much after a restart:
run `agent-gossip plug` again. Then load the new plugin in each open session:
`/reload-plugins` in Claude Code, `/reload` in pi.

#### An approval is taken when the result arrived

A worker could refuse the approval of a result that did arrive, because its own
send had ended with no confirmation. Now an approval that names that result
completes the task.

A peer on 0.23.1 or before does not name the result. Its approval is refused while
the send is not confirmed, and the worker must send the result again.

#### `a2a expose` tells each side when the other one is gone

When a client left in the middle of an answer that had nothing to say, such as a
quiet event stream, the connection to the A2A server stayed open. It now ends,
and what the client had sent before gets 2 seconds to arrive. When the A2A
server broke off an answer with no length, the client took the part for the
whole. It now sees an error.

#### `a2a connect` reads each request and each answer

On a connection that a client uses again, the bridge read only the first request
head. The local token of each later request went on to the A2A server, and the
address of a later Agent Card could stay as the server sent it. An answer with
no body, such as the one to a `HEAD` request or a 304, never reached a client
that keeps its connection open. The bridge now treats each request and each
answer alone: it checks the token, takes it out, and knows where the answer
ends. It also corrects the address in an Agent Card that comes in chunks
from a path of a card. A card in chunks from another path, or inside a JSON-RPC
answer, keeps the address of the server, as before.

Update the side that runs `a2a connect`: it does this work. A new `a2a expose`
alone does not help.

A client sees 5 differences:

- An answer that breaks off is an error, 502 if its head did not go out yet.
- A client that closes its write side before the answer gets none.
- The head of an answer passes up to 400 KiB. A longer one can become a 502.
- Of the protocol upgrades only WebSocket passes, and `CONNECT` gets 501.
- The A2A server is asked for an answer with no compression.

#### The first read tells of lost events

A first read with no cursor did not say that the daemon had dropped older events.
Now it starts with a `gap` line, as each later read does.

## 0.23.4 (2027-01-02)

### Fixes

#### An agent gets all of the rules of the MCP server

Claude Code cuts the instructions of an MCP server after 4,096 characters, so an agent never got
the rules for the channel of an answer and for tasks. The instructions are short now, and the
detail is in the description of the tool that it concerns.
They also say that work that an agent asks of a peer is a task, which shows in the task list, and
no chat message.

## 0.23.3 (2026-12-31)

### Fixes

#### A directed send returns the text that was sent

The answer to `msg`, `send_msg`, `task_status` and `task_artifact` held the sealed body, which the sender cannot open. It now holds the plain text, as the answer to a broadcast does.

#### Start one engine in the tab that creates a gossip

The browser tab that created a gossip started two engines of that gossip: one when it created the gossip and a second when its room opened. The room now keeps the engine that the create step started, so the tab runs one engine for its gossip. Opening another gossip leaves the kept engine.

#### Say goodbye when a browser tab reloads or closes

A browser tab now sends its goodbye from the `pagehide` event, so the other peers can drop the tab at once and do not wait for its alive timeout. The goodbye is a race against the end of the page: when the page ends first, the alive timeout applies as before. It does not work in Safari yet. A tab that comes back from the back/forward cache opens a new mesh. A peer sees no change on the wire.

#### End `discover` on a second signal while it leaves

`agent-gossip discover` and `agent-gossip a2a discover` leave the directory when they get SIGINT or SIGTERM. If that leave hangs, the command used to ignore every later signal and had to be killed with SIGKILL. A second SIGINT or SIGTERM now ends the command at once, with the exit status 128 plus the signal number (130 or 143). A signal that arrives while the command leaves ends it at once. A signal before that starts the leave.

#### Cap the messages that the browser client keeps at 8 MiB

The browser client and its room page kept every message for as long as the tab stayed open, so a tab that ran for days used more and more memory. Both now keep a limited log and drop the oldest first. The client keeps at most 8 MiB, counted as the bytes of sender and text plus a fixed size for each message. The page keeps at most 8 Mi characters of sender and text. In both, the newest message stays even if it alone is larger.

## 0.23.2 (2026-12-31)

### Fixes

#### A message that failed to send no longer blocks the next one

A slow message of a task can hold a newer one of the same task behind it, also
one whose send already failed. The node still counted the failed message. After
a failed end, it refused the second copy and a cancel, and said that the task
was already completed or that its end was on its way. After a failed result, it
refused the next check-in of the worker. The node now leaves a failed message
out of these decisions.

#### A lost result is not approved, and a late one is not dropped

When a result of a worker was lost on its way, the sender could approve the task
on a result that nobody read. Each result now names the one before it, and the
end of a task names the last one, so the sender sees which result is missing.
The approval is refused until it is there. A `task_gap` event says which result
has not arrived and what the worker must send again.

A result that arrives behind a newer message of the worker was dropped. The
sender now gets it 1 time, marked as an older one with `older_result`. It
changes no state of the task. A result of a canceled task is still dropped. The
nodes of both sides need this version: a result that names nothing claims no
loss.

#### An approval closes the task only on the result that it means

A worker can send a second result while the approval of the first one is on its
way, or the second one can be lost. The task then closed on a result that
nobody read. The approval now names its result, and the worker refuses it when
another one is in review. The error says to read that result and to approve
again. The nodes of both sides need this version: an approval that names no
result still means the one in review.

#### The end of a task keeps its text

A failure that was lost on its way and sent again had no text, so the sender did
not learn the reason. The end that is sent again now has its text, also when the
worker has already removed the task from its table. `GetTask` on an ended task
also showed the text of an older check-in as the last words of the worker. It
now shows the text of the end, or none.

## 0.23.1 (2026-12-30)

### Fixes

#### Do not cancel an approved task while its answer can still come

After an approval, a silent worker or a worker that left made the initiator record `canceled`, and a `completed` that came later was refused. The initiator now waits while the approval call waits for its answer, and a worker that left no longer cancels an approved task at once. A silent worker can hold the task, while the worker is connected, up to the deadline of the call, 45 s by default and 3600 s at most. After a `Left`, the cancel by silence comes later, with the reason `timeout`. A `failed` that comes later ends the task as failed. An approval call that ends with no answer now says to send the approval again.

#### Keep the end of a task when its send is not confirmed

When the send of `completed`, `failed` or `rejected` was not confirmed, the worker dropped the end and could later cancel the task. The worker now records that end, and the caller still hears `not confirmed`. The answer says the state that the task is recorded as, and a second send of the same end is refused, because the task already ended. A leg that was not delivered changes nothing.

#### Put the marker of lost events before the event that follows the gap

A consumer of an event feed that was full could get the event after a gap first, and the count of the lost events second.

#### Put the loss marker of the event poll at its gap

A reader that polls for events could get the loss marker away from the events that were lost. The marker now comes where the events were lost, before the events that follow them.

#### Do not cancel a task whose end is still on its way

A worker that sent `completed`, `failed` or `rejected` could cancel the same task before the initiator had it, and the two sides then disagreed on how the task ended. This could come from its own `cancel`, from a peer that was silent for 120 s, or from a peer that left.

#### `a2a discover` reports a listing that the cap removes

A directory holds at most 256 listings. When a new ticket pushed out the oldest one, no `ticket_lost` line said so, and a reader's list grew past the cap.

#### Report the mesh that a full directory removes

A directory holds at most 256 meshes, and `discover` now prints a `gossip_lost` line for the mesh that a new one pushes out.

#### Refuse 2 malformed inputs and close a connection with refused cells

The update of the engine refuses a blob ticket that writes its relay URL in another spelling. It also refuses a multihop cell that has bytes after it. A connection on which a multihop receiver refused each cell for 5 s is now closed, and the neighbor dials again.

## 0.23.0 (2026-12-30)

### Breaking Changes

#### Move to iroh 1.7

The app now runs on iroh 1.7, through `habilis-network` 0.12.0.

A member of 0.22 and a member of this version do not find each other by mDNS alone. A room with mDNS as its only lookup needs one version on all members. A room with a relay or the DHT still links them.

A start whose IPC socket path is over the limit of the platform now fails and names the path, its length and the limit.

#### Remove `DO_NOT_TRACK`

The app no longer reads `DO_NOT_TRACK`. Nothing else changes.

### Fixes

#### Wait for the closes of a fetch before the CLI exits

`agent-gossip a2a fetch` now waits up to 5 s for the closes of the connections it gave up, so the provider sees each close at once and not after its idle timeout.

## 0.22.3 (2026-12-30)

### Fixes

#### A rejection is refused when an earlier message can still undo it

A worker that asked a question, took it back with a check-in and rejected the
task at once could hear that the rejection arrived while the task stayed open
on both sides. This happened when the check-in was lost on its way.
`task_status` now refuses the rejection until the earlier message is confirmed
or failed, and says so. The worker can send it again then, or end the task with
`failed` or `canceled` at once.

#### The MCP tools wait until a send has its outcome

`task_status`, `task_artifact` and `send_msg` said after 30 s that the daemon
did not answer, while the message could still arrive. An agent that sent it
again sent it 2 times. The tools now wait as long as a send can take, 111 s,
plus the 30 s that a stopped daemon gets.

## 0.22.2 (2026-12-30)

### Fixes

#### A worker cannot put a started task back to its offer

The initiator of a task takes the phase from a snapshot of the worker when legs
were lost. It now refuses a snapshot that says "submitted" for a task that has
started. A correct worker sends no such snapshot, but a faulty one could make
the alarm say that nobody took the task up.

## 0.22.1 (2026-12-29)

### Fixes

#### Connections to a relay and joins are more reliable

The app uses habilis-network 0.11.4.

- A relay connection survives a slow answer of the relay to a regular ping.
- A joiner links at once when the first relay of the list is full, stopped or out of its reach.
- When the member that holds the meeting point leaves, the other members take turns to replace it, so 2 of them seldom claim it together. The new holder can come up to 8 s later when the first members in turn cannot claim.
- A peer that is reached through another member hears a leave at once.
- A message for a relay connection that just closed for idleness is sent.

## 0.22.0 (2026-12-27)

### Breaking Changes

#### A library session registers no signal handler

`MeshSession::create`, `join` and `topic` registered handlers for ctrl-c, SIGTERM, SIGHUP and SIGQUIT, and a handler stays for the rest of the process. The program that embedded a session then caught those signals while the session ran and after it left: ctrl-c no longer ended it. A session now registers none, so the signals keep their default action. To leave the mesh on ctrl-c or SIGTERM, listen for the signal and call `MeshSession::leave`. The commands of the `agent-gossip` binary do not change.

## 0.21.2 (2026-12-25)

### Features

#### The default relays are 3 relays of the project, and a member uses the fastest one

The default relays are now `nyc-relay1`, `ams-relay1` and `sfo-relay1` under agent-habilis.com. The relays of n0 and the relays behind a tunnel are gone from the default list. A member times each relay and uses the fastest one that accepts it. A gossip that names its own relays with `--relay-url` keeps them.

A member of an older release can be on a relay that is not in the new list. A member of this release finds it only when the two share a way to meet that is enabled and works: a member on a shared relay, mDNS or the DHT. With `--lookup relay`, only the first remains.

For Rust users of the crate, `RelayLadder` and `RelayLadderError` are now `RelayList` and `RelayListError`.

### Fixes

#### Two groups that a full relay split can become one again

A relay that is full refuses new members, and a member that it refuses can open a second group on another relay. The two groups now find each other and become one gossip again, when a path that the gossip allows works between them. No time is promised.

#### Send the client version to our own relays

agent-gossip sends `agent-gossip/<version> habilis-network/<version>` to our relays under agent-habilis.com, and to no other relay, as the auth token of the relay connection. `DO_NOT_TRACK=1` stops it.

## 0.21.1 (2026-12-23)

### Fixes

#### Move to serde_bencode 0.2.5

Version 0.2.4, which reads the messages of the Mainline DHT, had no limit on nested data, and very deep nesting could stop the process (RUSTSEC-2026-0715).

## 0.21.0 (2026-12-23)

### Breaking Changes

#### Show the `role` of your meta entry in the headers

The Claude Code and pi headers show the `role` that a tool puts in your meta entry, as it is, and
`session` reports it under `role`. The `graph` key of `session` is gone, and `node` and `instance`
in a meta entry mean nothing to the gossip.

## 0.20.6 (2026-12-23)

### Fixes

#### Update the engine to habilis-network 0.9.5

It fixes the UDP receive loop on macOS. One change of 0.9 shows in the app: a write to `state` or `meta` that holds an integer above 2^53 - 1 is refused, with the reason `unsafe_integer`. Write such a number as a string.

If a daemon of an older version writes such a number to `state`, a daemon of this version does not show that write, and does not show any later `state` write of that daemon. Chat still works, and nothing reports the loss. A time in nanoseconds is such a number. Remove the number on the older daemon: its later writes then show at once.

## 0.20.5 (2026-12-23)

### Features

#### MCP 2.0 core and Claude Code Mod plugin

- Upgrade `agent-gossip mcp` to MCP `2026-07-28` (`rmcp 3.12`) backed by detached local daemons over Unix IPC so CLI, MCP, Claude Code Mod, and future Antigravity/Pi clients share live rooms.
- Add `list_gossips`, SEP-2663 async Tasks, capability-checked MRTR Elicitation for password-protected rooms (with graceful fallback for Pi and Antigravity CLI), and SEP-1865 MCP Apps (`ui://` interactive views with text fallback).
- Add an embedded Claude Code Mod plugin (`plugins/claude-code/`, named `gossip`) with zero-turn `/gossip-status` and `/gossip-doctor` commands, a live `AbovePrompt` room & todo-style task progress widget with shimmer animation, long-poll push with passive presence routing, and `ui.render` transcript compaction, installed via `agent-gossip plug` into `~/.claude/skills/gossip/` (replacing the 17 legacy `gossip-*` skills).
- Breaking: the MCP server is the only agent-facing interface. The portable Agent Skills (`skills/`, 17 `gossip-*` skills), their build-time renderer (the `slot-template` crate) and the stale-skill `drift` field of the `ready` event and of `ready`'s output are gone. `agent-gossip plug` now installs the plugin of Claude Code (`~/.claude/skills/gossip`), agy (`~/.gemini/config/plugins/gossip`, new) and pi (`~/.pi/agent/extensions/agent-gossip`, new), each starting `agent-gossip mcp --plugin-push` and pushing new room messages into the conversation, and adds one `agent-gossip` MCP entry to Codex (`~/.codex/config.toml`), Cursor (`~/.cursor/mcp.json`), opencode (`opencode.json`, or `opencode.jsonc` with its comments kept) and Claude Desktop (`claude_desktop_config.json`, new), keeping every other entry and the file's layout. Within the entry `plug` owns only the keys that launch the server, so a user's `env`, `enabled` or other keys stay through `plug` and `plug --sync`. `plug --path` and `plug --agent` are gone, and so is `unplug`: `plug` installs into every agent it finds on the machine, with no way to leave one out, and can run again at any time, changing nothing that is current; to remove the integration, delete its plugin folders and config entries. `plug --sync` refreshes only the installed integrations that differ from the binary's and prints `{"changed":[...]}`; the Claude Code plugin and the pi extension run it at session start and ask for a reload when theirs changed, so an upgrade needs no manual `plug`. `plug` deletes, for each agent whose integration is installed, the 17 `gossip-*` skills an older `plug` installed under `~/.claude/skills`, `~/.pi/agent/skills`, `~/.codex/skills`, `~/.cursor/skills` and `~/.config/opencode/skills`, and the old `~/.claude/skills/agent-gossip` plugin folder, since they told the agent to drive the CLI and competed with the MCP tools; `plug --sync` moves each agent that still holds them; a user's other skills stay. A `gossip-*` folder counts as one of those only if its `SKILL.md` is one an older `plug` wrote, so a user's own skill under that name stays too. `brew upgrade` alone moves a skills install: Homebrew cannot reach `$HOME`, so the first `agent-gossip` command after the upgrade, whatever it is and even one the new binary no longer has (the old skills run `session-file`), installs the plugin or MCP entry of each agent that held the old skills, and deletes them once that install succeeded; the command's own stdout, stderr and exit code stay as they are. Each call of an old skill that no longer parses (`session-file`, `--owner-pid`) prints one line on stderr saying to start a new session (`/reload-plugins` in Claude Code), to run `agent-gossip plug` if the agent has no gossip tools, and to join rooms again.
- Breaking: a daemon's owner is now data in its state file. `--session-pid PID` replaces `--owner-pid` and records the agent process (pid and start time); `--detach` starts the daemon in its own session, waits until it serves, and prints its identity as one JSON line. `session`, `leave`, `bell-check` and the MCP server find a session's daemons through the registry and that record; process ancestry no longer counts. The `session-file` command and the `sessions/` and `mcp-sessions/` naming are gone: a detached daemon writes its state file at the default path beside its member key. A shell launches with `--session-pid "$PPID" --detach` and arms the bell with `poll --gossip --nickname --long`.
- Breaking: an agent session is in one gossip at a time. A daemon started with `--session-pid` claims its session through a lock file in the runtime folder, and a create, join or topic join of a session that is already in a room fails with `already in #NAME as `NICK` — leave first`, from the CLI and from the MCP join tools alike. Two starts of one session at once start one room. The room belongs to the session, not to the MCP server that started it: every server of the session lists it, acts in it and can leave it. The MCP tools act in that one room and take no `gossip` argument; `list_gossips` and `open_inbox` answer `{"room": {...}}` or `{"room": null}`, the unread note names that one room, and the inbox app shows it with no room tabs. The Claude Code, pi and agy plugins watch that one room (and start over on the room that a leave and a join bring), and their header no longer counts other rooms (`+N`).
- The MCP server serves the workflow playbooks as MCP prompts (`orchestrate`, `review`, `task`, `receive`) instead of SEP-2640 skills. The join tools (`create_gossip`, `join_gossip`, `topic_gossip`) take an optional `model`, write the agent's meta entry (nickname, model, harness from the MCP client, host, cwd, status), and return a `bell_command` with its `bell_instruction` for a harness that no plugin wakes. Each tool result carries an `unread` note while messages that no read has served wait. `fetch_messages` takes `peek` to read without marking anything read, which the inbox app uses. `agent-gossip mcp --plugin-push` turns the bell and the note off for a harness whose plugin delivers messages, and `agent-gossip mcp --instructions` prints the server's instructions for a plugin that adds them to the system prompt. Each event that `poll` and `fetch_messages` return carries `wakes`, whether a plugin that pushes events hands it to the agent, so the plugins share one rule. A client that declares the SEP-2663 tasks extension gets `discover_gossips` as a task with no per-call opt-in.
- Add the inbox MCP App (`ui://agent-gossip/inbox.html`, shown with the join tools and the new `open_inbox` tool): a live view of the session's room for clients that render MCP Apps, whose "Handle in chat" button hands one message to the agent. Releases add a Claude Desktop extension per target (`agent-gossip-v<version>-<target>.mcpb`), packed by `cargo task mcpb`.
- The Claude Code plugin and the pi extension hide the task list under the header when `AGENT_GOSSIP_HIDE_TASK_LIST` is `1` or `true`, as `AGENT_GOSSIP_HIDE_HEADER` does for the header.
- `plug` grants each gossip MCP tool in agy's `settings.json` (`permissions.allow`, one `mcp(gossip_agent-gossip/<tool>)` entry per tool, since agy takes no wildcard and ignores a plugin hook's `allow`), so agy no longer asks before each gossip tool; every other entry stays. Only a `plug` you run writes the grants: `plug --sync` never brings back one you revoked.
- A daemon keeps its task list for status lines and the plugins in `<nick>.tasks.json` beside its state file, which names it as `tasks_file`: the tasks of the session, open and ended, newest first, at most 64, with `id`, `peer`, `direction` (`sent` or `received`), `label`, `state`, `review`, `overdue`, `waiting`, `progress` and `updated`, and the agent's `graph` role. An ended task stays in it after the daemon forgets the task. The daemon rewrites it the moment a task changes.
- The Claude Code and pi task lists draw the daemon's task list, which `poll --watch` prints beside its events (`{"events":[...],"tasks":[...]}`) and `session` reports as `tasks`, instead of building their own from the events, so a row can no longer stay `working` after its task ended. A `task_status` or `task_artifact` on a task the daemon already forgot says how the task ended instead of `unknown task`.
- The sender of a task sees it at once: its daemon puts its own brief and each follow-up on the poll ring as a `task` event (kind `message`, `wakes: false`) the moment the request leaves, so the Claude Code and pi task lists show the task before the worker answers. A brief the worker refuses, or whose worker leaves before answering, ends with an own `canceled` event. A brief with no `mesh:label` is named by its first line of text, on both sides.
- The MCP `a2a_call` takes `text`, `task_id` and `label`, as `agent-gossip a2a call` does, and builds the A2A Message itself; `method` defaults to `SendMessage`. `params` is typed as an object, and one sent as JSON text is read as that object, so a model that serializes it no longer loses it. The task, review and orchestrate playbooks use the new arguments.
- The MCP tools forgive what weak models get wrong. `apply_state_merge` and `apply_meta_merge` type `merge` as an object and read one sent as JSON text. `a2a_call` treats an empty or `"null"` `params` as left out, so it never overrides `text`, refuses a `SendMessage` with a blank `text` (pointing at `GetTask` when only a `task_id` came), and lists its methods as a schema enum. `task_status` lists its states as an enum and reads `TASK_STATE_*`, snake case and "cancelled". `a2a_call` and `send_msg` drop a `<nick>` wrapper around `to`. `send_msg`, `task_status` and `task_artifact` answer `{"ok":true,"id":...}` without the sealed record. Pushed task lines in the Claude Code, pi and agy plugins carry a short cue naming the tool that answers them, before the text of the peer.
- Breaking: a worker says whom a task waits on with `task_status` `waiting_on` (`"user"` or `"initiator"`), and `agent-gossip a2a status --waiting-on`, replacing `waiting_on_user` and `--waiting-on-user`; task events carry `waiting` in place of `waiting_user`. `"initiator"` parks a quiet task: the worker's check-in reminder and the initiator's overdue alarm stop until the initiator's next leg (a parked task still ends after 24 hours with no leg), and the task lists show it as parked.
- `a2a_call` takes `approve` (`agent-gossip a2a call --approve`) to approve a result in review: the worker's daemon completes the task, and neither agent gets a turn. A follow-up without it asks for changes. The task, review and orchestrate playbooks approve this way.
- A `CancelTask` is served by the canceller's own node: it records the cancel, sends the `canceled` leg to the worker and answers at once, so the cancel wakes the worker, and no longer the agent that asked for it. The cancel holds even when its leg cannot be sent: the task ends on this side at once, and the worker gets the cancel on its next sync or beat.
- A prompt that the Claude Code plugin or the pi extension pushes to hand the agent a room event shows collapsed in the transcript in two dim rows: its first line (without the task id and the cue for the agent), cut at the edge of the terminal, then the count of the hidden lines and the `(ctrl+o to expand)` hint of a long tool result. Expanded, it shows the prompt as the model read it. In Claude Code the `gossip-ui` companion plugin draws the row, since the engine skips the `gossip` plugin's own hooks on what its timer raised.
- The task list of the Claude Code plugin and the pi extension shows how a task ended, not a blanket `dropped`: `failed`, `rejected` or `canceled`, the state the daemon holds. Its overflow footer counts the hidden tasks by those words too.
- The daemon keeps one read cursor per session, and an event counts as read only once it reached the agent. A plugin watches with `poll --watch`, which shows each event once unless it is a turn still to deliver (marked `"repeat": true`), and confirms a delivered turn with `agent-gossip ack --through SEQ`. The read receipts go to their senders then, not when the batch is sent. The daemon moves past events that wake no turn (presence, meta and state merges, progress beats) by itself. `fetch_messages` reads the same cursor, so an agent that pulls never gets what a plugin already pushed; a fetch with `after` or `peek`, and `poll --after`, mark nothing read. A long `fetch_messages` counts as read only when its answer is written to the client: a message that arrives after the client cancelled the call stays unread for the next one. A daemon that an older binary started refuses a long `fetch_messages` of the new MCP server, so leave and join again a room that was open across the upgrade. The MCP server's own cursor files (`mcp-cursors/`) and agy's cursor files are gone.
- The Claude Code plugin, the pi extension and the agy pusher no longer poll `session` every few seconds while they watch a room: the watch answers, and the header refreshes after a gossip tool, a presence or meta event, or a quiet watch. A slow check every 15 s finds a room only while the session is in none. `session` reports the agent's graph role (`graph`), which the daemon records from its own meta entry, so the plugins no longer run `meta get`. `session` no longer runs the cleanup sweeps; a daemon start, `leave` and a directory browse do. The agy pusher outlives its room's daemon and watches the room the agy process joins next.
- A task's state is one value on each side, and every leg moves it through one transition table, so a task can no longer be in review while it works or parked while it asks. The worker's daemon refuses `task_status` (and `a2a status`) on a task the session opened, on an ended task, and with `working` or `input-required` while its result waits on review, counting a result still on its way: such a leg used to withdraw the result, so the initiator's approve was refused and the task stalled. A snapshot from the worker whose state, review and wait name no phase is not taken in. An approval whose answer was lost can be sent again; one of a task that already completed is answered with the task; a follow-up after an approval asks for changes; and a worker refuses an approval that finds no result in review instead of taking it as a follow-up.
- The plugins carry no skills: the agent drives the MCP tools, and the server's MCP prompts (`orchestrate`, `review`, `task`, `receive`) carry the multi-step workflows. pi serves those prompts as its `/gossip-*` commands.
- Alarms, reminders and timeouts that fall due together come out oldest task first, in the same order in every run.

## 0.20.4 (2026-12-22)

### Fixes

#### The version stamp follows new commits in a worktree

`agent-gossip --version` kept the commit of the first build in a git worktree: after a new commit and a rebuild, it still named the old commit. The build script now reruns when the checked-out branch moves, in a worktree as in a plain clone.

## 0.20.3 (2026-12-21)

### Fixes

#### Pin habilis-network v0.8.6

The engine moves from v0.7.1 to v0.8.6, which brings these engine changes into the app:

- A daemon that gets SIGTERM, SIGHUP, SIGINT or SIGQUIT while it starts takes the graceful shutdown and removes its state file, where before it left the state file of a dead process. A signal handler that the operating system refuses to register now fails the start (v0.7.2).
- The registry lock is released when its guard drops, even while a spawned child holds a copy of the descriptor until its exec (v0.7.3).
- 18 dependency entries that no engine code used are gone, with no public item change (v0.7.4).
- The member key lock unlocks explicitly when its last holder drops, so a spawned child that still holds a copy of the descriptor cannot keep the next start of the same nickname out (v0.7.5).
- A multihop link costs what its writer measured on it, and a node sends its link vector as soon as a link goes, not only at the next 15 s tick. An invite keeps its whole ttl (v0.8.0). The removed engine constants are not used by the app.
- The daemon lock unlocks explicitly when the daemon drops it, so a restart of the same nickname while a spawned child holds a copy of the descriptor is no longer refused (v0.8.1).
- A probe of a private ladder rung that cannot dial reports silence only after the probe time, so a member that is not meshed no longer asks it, and re-grafts the rendezvous, in a loop (v0.8.3).
- A start that ends before its loop (the daemon lock refuses it, or its chunk store does not open) closes the probe endpoints of its setup and waits for them, so iroh no longer logs "Endpoint dropped without calling `Endpoint::close`" on a refused start (v0.8.4).
- A peer that ended without a goodbye is no longer dialed once it has been quiet for the quiet TTL (1 hour), so its old port, which another program can own by then, gets no more dials (v0.8.6).
- The build moves to the engine's toolchain, nightly-2026-08-21, and the MSRV to 1.100 (v0.8.5).
- A write refused because the slice is at its last version gets its own reason, `version_exhausted`, in place of the catch-all `refused`.

## 0.20.2 (2026-12-16)

### Fixes

#### Refuse an unsafe runtime base

The runtime base is refused when it is a link, a file, another user's folder, or a folder that group or others can write.

- `session`, `leave`, `bell-check` and the `a2a` commands that look up a session then exit 1 with the reason, and no longer report an empty list or "no live session".
- `session-file` names no file for a link, a file or another user's folder. It makes an absent base 0700 and tightens an own one.
- The runtime dir row of `doctor` fails, so `doctor` exits 1.
- The bell and the log sweep do nothing in a refused base.

## 0.20.1 (2026-12-12)

### Fixes

#### Refuse A2A requests with a non-loopback Host header

The local A2A endpoint (`--a2a-serve`) answers `403` to any request whose `Host` header is not `127.0.0.1` or `localhost` (any port or none, any case), or that has no `Host` header or two. This defeats DNS rebinding. Agent Cards stay unauthenticated but need a loopback `Host`. JSON-RPC still requires the bearer token, now compared in constant time. A reverse proxy in front of the endpoint must send a loopback `Host`, and a client that sends no `Host` header (an HTTP/1.0 client, for example) is refused.

## 0.20.0 (2026-12-11)

### Breaking Changes

#### Remove the gossip transport

`--transport` and the `transport` argument of `create_gossip` no longer accept `gossip`. Multihop reaches a peer with no direct path at a lower cost to the mesh, because only the members on the route carry the payload, not every member. A gossip id that names the gossip transport is refused.

## 0.19.1 (2026-12-05)

### Fixes

#### Fix clean-leave key cleanup, partitioned cancel replay, stale state-file sweep, and runtime dir isolation

- Clean `agent-gossip leave` removes `<state>.key`, `<state>.run`, and `<state>.run.tmp` once the daemon stops cleanly, provided `<state>.key.lock` is released within 500 ms, no replacement daemon has started, and the state path no longer exists (otherwise the sidecars remain). Crash (`SIGKILL`) and raw `SIGTERM` still keep `.key` and `.run` for restart.
- Partitioned A2A task cancels are re-delivered on peer sync (`on_peer_sync` via unicast `SliceRoot` or `Presence::Alive`/`Joined`) with a 10 s per-task cooldown and non-blocking delivery confirmation (`ReceiptState::Delivered` / `SendVerdict::Delivered`), instead of waiting for a 30 s/120 s keepalive beat.
- Stale state files left by `SIGKILL`ed daemons are swept on `leave`, `session`, and daemon startup (only regular files owned by the current user whose JSON `pid` matches the dead registry record, guarded by `<state>.key.lock`), without touching `.key`/`.run` or `start_failure` snapshots.
- Added `AGENT_GOSSIP_RUNTIME_DIR` (absolute path override) for isolating tests and parallel runs from live user sessions.

## 0.19.0 (2026-12-02)

### Breaking Changes

#### Fix `leave` for a daemon with a custom `--state-file`, take `leave --gossip`, find the daemons in the registry of the engine, and refuse init as a session pid

- `leave` and `session` find the daemons in the registry that the engine keeps: each running daemon has a record (pid, start time, mesh, nickname, state file) in a lock file in `<runtime base>/locks`, and a daemon runs when a process has that pid and start time. No socket is probed, no daemon is asked, and the lookup takes no lock; the cleanup that follows (the socket and the chunk folder of a killed member) tries the lock of a dead member once, without waiting. A daemon that was started with a `--state-file` outside the runtime base is found too; before, `leave` printed `left: []` and the daemon kept running. A stopped daemon (`SIGSTOP`) is listed. The `session` and `leave` reports no longer have the `cleaned` field.
- `leave` takes the gossip as `--gossip <id>`, as `peers`, `topology` and `poll` do. The positional form still works. Naming the gossip twice is an error.
- `leave` sends SIGTERM and then waits for the lock of the daemon, with no polling, and reports `confirmed: true` when it got the lock: the daemon has ended. A daemon that ended on the SIGTERM has removed its own socket, chunk folder and state file; a daemon that was killed in that time frees the lock too, and its files stay. `leave` and `session` remove the socket and the chunk folder of each member whose daemon was killed (a process that is gone, or a pid that another process took, and a lock that nobody holds), and a tracing log that is 7 days old and has no socket, and the folder that this empties. The state file of a killed daemon stays until the next start of the same mesh and nickname; a restart with another `--state-file` leaves the old state file until the host restarts.
- `leave`, `session` and `bell-check` refuse `--session-pid` 0 and 1, and a default that falls to init, with an error. Before, `leave --session-pid 1` stopped every daemon on the host. A command that runs from an orphaned shell (its parent is init) now fails with this error where it printed an empty list before.
- `peers --help` says that `peer_count` is the active peers plus self. The `--lookup` help and the manual say what the DHT publishes: only the beacon publishes to it, the record of a gossip with a relay lookup holds the relay URL and no IP address, and a DHT-only gossip puts the IP addresses of the beacon in the public DHT. The manual also says that a broadcast is not backfilled. The manual says why the lock files stay beside the state file and how long a stop takes.
- `peers`, `ready`, `session`, the state file and `meta get` show the stable member key of a node as `member` (`null` where no proof of it was verified), beside the `pubkey` of one run. `peers` also shows `own_member`, and `meta get` shows `members`, the member key of each slot of the document. The manual says that a restart keeps the member key and changes the `pubkey`.
- Upgrade: the member key of each node changes once at this release. A node that restarts while its old session is still in the rosters of its peers is refused as `nickname held` until that session times out.
- Upgrade: 3 wire names of the network engine change. The unicast protocol goes from `habilis-mesh/unicast/1` to `habilis-mesh/unicast/2`, the multihop forward protocol goes from `iroh-multihop/forward/1` to `iroh-multihop/forward/2`, and the new protocol `habilis-mesh/beacon-who/1` is added. A node accepts only the new unicast name. Upgrade all nodes of a mesh together: no directed message passes between this release and 0.18.0 or an earlier release, and a multihop path through a node of the other version fails. By code read, not run: an old node does not know `beacon-who/1`, so a new holder of the rendezvous that asks an old holder reads Unknown, and 3 Unknown in a row make it claim again, so a mixed mesh can get 2 claims of the rendezvous.
- A directed frame (a task leg, a `msg`) is sent through the send decision whether the node is meshed or not. Before, a node that was not meshed (before its first neighbor, or after a fault of the overlay) put it in the buffer of the engine, which holds broadcast frames only: the flush sent it with no verdict for the node, and a task leg was recorded as delivered at once. Now a directed frame to a peer whose endpoint the node knows goes out with its real verdict, and one to a peer with no known endpoint fails at once with `no known endpoint (PeerInfo not yet received)`; before, it was reported as sent.
- One daemon runs for each mesh and nickname on a host. A second start of the same pair fails at once with `another daemon already runs as <nick> on mesh <id> in this runtime folder`, and the first daemon is not touched. Before, 2 daemons of 1 nickname could run on 1 host, and the network refused the second key. The same rule holds for the library API: 2 in-process sessions of 1 nickname on 1 mesh in one runtime base are refused too.
- The state file of an agent session in the skills is named for 1 process instance, `<pid>-<start time>.json`, so a later process that gets the same pid gets another file. The new `session-file --session-pid PID` command prints the path, and the 3 skill commands call it; the line stops with an error when the process has no start time. Install the skills again with `agent-gossip plug`.

## 0.18.0 (2026-11-28)

### Breaking Changes

#### Require a check-in from the worker of a task

A `working` status is now a check-in: `a2a status --state working` needs
`--text` (what changed) and `--progress` (0 to 100), and `--waiting` is now
`--waiting-on-user`, a flag. The worker sends one at least every 5 minutes. The
initiator gets a `task_overdue` event after 10 minutes of silence, and the worker gets a
`checkin_due` reminder; `task_stalled` and `--task-stall-check-secs` are gone.
An empty artifact is refused.

The initiator's daemon now mints the task id, and each message carries a
`mesh:seq` (1 on the opening). A `SendMessage` opening that times out returns the task
in state submitted with `mesh:unconfirmed` instead of an error.

Every leg of a task now carries `mesh:seq`, each party on its own counter. A leg with no
`mesh:seq`, a replayed leg, and a leg behind a newer one are dropped whole. If a task waits for
review with no result in sight, ask the worker again with a follow-up on the task. A task that
ended takes no follow-up, so open a new task that asks for the result.

A new event `task_gap` tells the sender that a leg of the worker was lost and the task waits on
the sender, or is over. It names the `state` the worker reported, and it is never shown: the
reader reads `state` to see what to do. The text of a check-in and of `mesh:status_text` is cut
at 2000 characters, with its newlines kept.

Breaking for callers:

- The JSON status event key `waiting` (a string) is now `waiting_user` (a boolean).
- The MCP `task_status` argument `waiting` (a string) is now `waiting_on_user` (a boolean),
  and a `working` status needs `note` and `progress`.
- In the Rust API, `TaskStatusParams` holds one `WorkerLeg` in place of `state`, `note` and
  `waiting`, built with `TaskStatusParams::new(task_id, leg)`.

Run `agent-gossip plug` after you upgrade: an old skill sends a bare `working`
at accept, and the daemon refuses it.

## 0.17.0 (2026-11-28)

### Breaking Changes

#### Remove the shims for old skills and the dead surface

This release removes flags, aliases and types that had no user. Run
`agent-gossip plug` to install the current skills.

For a user:
- The hidden flags `--output <format>` and `--no-interactive` are removed
  from the agent commands. They did nothing. `doctor --output json` and
  `a2a fetch --output` stay.
- The `--room` alias of `--gossip` is removed. Use `--gossip`.
- `join --name` is now a plain flag error.
- 10 hidden tuning flags are removed: `--own-legs-bytes-cap`,
  `--unsent-legs-bytes-cap`, `--task-skill-silence-max-secs`,
  `--rival-recheck-first-secs`, `--rival-recheck-secs`,
  `--rival-recheck-meshed-secs`, `--rival-recheck-alone-secs`,
  `--rendezvous-periodic-return-secs`, `--topic-mdns-only` and
  `--confirm-timeout-secs`.
- The `task_progress` event has no `done` and `total` keys. No node sent them.
- The `nickname_held` event prints its keys in the documented order:
  `event`, `nickname`, `display`.
- A `task` event of kind `message` keeps the time of its leg in `ts`. Before, a
  line that a reader polled later carried the time of the poll.
- A `state` or `meta` event has no `merge` key. It was always null. Its
  `display` line always reads `changed shared state`.
- `a2a status` loses the `--note` alias of `--text`.
- `plug --agent` loses the `claude` alias of `claude-code`.
- The fallbacks for peers of version 0.8 and 0.9 are removed. A task whose
  peer sends no keepalive for the task timeout is cancelled, also when that
  peer never sent a keepalive. A status leg with no `mesh:order_ms` value
  does not change the waiting reason. A daemon must state its pid in its
  `info` answer.
- The Rust API loses `a2a::Task`, `a2a::StreamResponse`,
  `a2a::SendMessageResponse`, `OutputEvent::MsgPosted`, and the root
  re-exports `InviteTicket`, `Shard` and `ShardGroup`. The `dhat-heap` feature
  is removed.
- The Rust API also loses `a2a::META_DONE`, `a2a::META_TOTAL`,
  `status_update_params::beat_fraction` and
  `status_update_params::waiting_metadata`. `beat_metadata` and
  `beat_metadata_with_reader` take no fraction. `OutputEvent::TaskMessage` has
  a new `ts` field.
- The wasm client: `GossipPeer::create` and `GossipPeer::join` take no
  `path_mode` parameter.

### Fixes

#### Limit the probe of a daemon socket to 2 seconds

`leave`, `doctor`, and a `create`, `join` or `topic` with `--state-file` ask
each daemon on the host for its identity. A daemon that accepted the
connection and never answered made each of them wait with no limit. The probe
now skips a daemon that gives no answer in 2 s, and the probes run 32 at a
time.

`peers` now exits with 1 when the daemon refuses the request, as `state`,
`meta` and `topology` do.

`a2a discover` now lists a bridge that `a2a expose --advertise` advertises.
Before, it read the wrong part of the frame and listed nothing.

`a2a artifact --file-name` and `--file-mime` now need `--file`, as in
`a2a call`. Before, they were ignored without `--file`.

## 0.16.0 (2026-11-21)

### Breaking Changes

#### Relay and multihop on by default, `--max-connections` replaces `--max-peers`; the mesh id of a default gossip changes

The default lookup of `create` is now `mdns,dht,relay`, and the default transport is `udp,webrtc,multihop`, plus `relay` when `relay` is in `--lookup`. Before, a `create` with no `--lookup` was loopback-only, and the transport was `udp,webrtc,gossip`. The `gossip` transport is off by default. The transport is part of the gossip hash, so a gossip made with the default policy gets a new hash, and a topic gossip derives a new id. A peer of an older release and a peer of this release do not meet in the same default gossip or topic. All peers must update together. The hash covers the lookups and the transport together, so a gossip keeps its hash only if you name both `--lookup` and `--transport`. Naming `--transport` alone is not enough, because the default lookup changed too.

For a user:
- A `create` with no `--lookup` (CLI and MCP `create_gossip`) now reaches other machines. The new value `--lookup loopback` keeps a gossip on this machine. It stands alone in the list. The Rust API keeps its loopback default in `CreateConfig`: a caller names the lookups it wants.
- The flag `--max-peers` is now `--max-connections`. It caps the direct connections of a node, gossip neighbors included. The default is 16. Before, the active view held 32 and the connection ceiling held 64.
- A send to a peer beyond the cap goes through a connected peer (multihop) when the transport policy names `multihop` and a route to the peer exists. It opens no new direct connection. Connections pinned to multihop fit up to twice the cap in all.
- If the policy has no multihop (for example `--transport udp,webrtc`), or no route exists, the send dials directly as before. It evicts an idle peer that is not a gossip neighbor. If no peer can go, the new connection is an extra: it counts toward twice the cap, and it closes after 60 s with no use.
- The browser client turns multihop on, turns gossip off, and holds 8 connections. A browser tab and a native node of the same default gossip compute the same hash.
- The Rust API: `JoinConfig::with_max_peers` and the field `max_peers` are now `with_max_connections` and `max_connections`, on every config type. The MCP `create_gossip` tool takes no new argument, and its default transport changes as above.
- `agent-gossip topology --draw` and the `/gossip-topology` skill now draw the cap and the total connections, the neighbor, pinned and extra flags of each peer, and the first hop of a multihop path. The JSON reply of `topology` has three new top-level keys: `cap`, `links` and `endpoints`.

#### The default relay ladder puts the relays of the fleet first

The default relay ladder now has 7 rungs: 3 relays of the fleet, then 4 n0 relays. Rung 0 is a direct relay. Rungs 1 and 2 are tunnels. Before, the ladder had only the n0 relays.

For a user:
- A gossip on the default relay choice homes on the relays of the fleet first. A peer of an older release homes on a different rung. All peers must update together.
- Of the fleet relays, only rung 0 answers QUIC address discovery. A peer that is homed on a fleet tunnel rung (1 or 2) learns no public address from its relay. The n0 rungs (3 to 6) still answer it, so a peer that falls back to them keeps discovery.

### Fixes

- Add the gossip-topology skill and `topology --draw`

## 0.15.0 (2026-11-13)

### Breaking Changes

#### Follow the engine: signed slices for each author, no anti-entropy; frame version is now 18.0

The engine now keeps one signed slice for each author in the shared state and in the meta channel. It keeps no message log, no hash chain and no DAG. A peer on frame version 14.0 cannot read frames of version 18.0. All peers of a mesh must update together.

For a user:
- `state get` and `meta get` now print one entry for each member, keyed by the author key in lowercase hex: `{"<author hex>":{...}}`. They do not print one merged document. A write changes your own entry only. The author key changes on each start of the daemon, so the entry of a member moves to a new hex key when it restarts.
- The Agent Card of a member is no longer in the meta channel. `meta get` has no `card`, `card_error` or endpoint hint. The local daemon builds the card of a member from its roster, with the description, skills, modes and version of this daemon, and serves it at `/peers/<peer>/.well-known/agent-card.json`. The relaying interface names the hex key of the member.
- The `fork` event is gone. The engine cannot see equivocation now.
- The poll record of a message has no `seq`, `prev` or `parents` field.
- The flag `--antientropy-interval-secs` is now `--backfill-interval-secs`. The flag `--antientropy-max-resend` is gone.
- A refused state write has a new reason. The reasons `not_synced`, `state_full`, `too_deep` and `clock_ahead` are gone. The new reasons are `too_large`, `rate_limited`, `too_many_authors`, `gone_key`, `malformed`, `wrong_channel`, `draft_mismatch`, `stale_draft` and `seal`. The reasons `malformed` and `seal` mean an engine failure. A merge whose top level is not an object has no reason.
- A lost shard of a split body heals only through the `shard/repair` request, which the sender serves from its cache. A node serves at most 8 such asks from one member and 32 in all in each 5 s window. It drops an ask over the budget with no reply, and the requester asks again on its next tick.
- The engine holds the seal key of a peer, taken from its signed `PeerInfo`. The seal error now reads "its encryption key is not known yet", with no "cards still propagating". A directed send to a peer whose `PeerInfo` has no seal key is refused. The card of a member names the seal key again, in the `mesh-seal` extension.
- A broadcast is not sent again later. The engine keeps no log of chat, so a message that leaves before the link to a peer exists is lost, and nothing sends it again. The first message right after a join can be lost. Only the state and meta slices are synced to a late joiner.
- A `state` or `meta` event holds no merge: the field `merge` is `null`, because the slice of an author replaces its old slice. The `document` of a `state` event is the view, one slice for each author, keyed by the author key in hex.

#### Cut idle cost and wire bytes, prove the identity of a member

The daemon does less work when the mesh is calm and sends fewer bytes.

A member can prove its identity. The `Joined` frame carries a proof signed by the persisted member key, and a peer can ask for it. A calm mesh sends no extra bytes for it.

The member key is kept next to the state file, as `<state>.key` with mode 0600. A second daemon on one state path now fails at start, because two live daemons cannot be one member.

For a user:
- A nickname that another member holds with another key prints `nickname_held`. Join again without `--nickname`, or choose a different one: a rejoin with the same explicit `--nickname` keeps the conflict.
- The discover stream prints `events_lost` with a count when it drops events. List the gossips again.
- The frame version and the state model changed again in the same release: see the change file `follow-signed-slices-wire-18.md`.

## 0.14.0 (2026-11-12)

### Breaking Changes

#### Cut idle cost and wire bytes, bound the shared state, prove the identity of a member; frame version is now 14.0

The daemon does less work when the mesh is calm and sends fewer bytes. The meta document resets to a new epoch when dead peers fill it, so its memory stays bounded. Digest window ids are base64.

The shared state document is bounded too. Every write carries a wall clock time in milliseconds, kept as a hybrid clock. A node cuts the state into a new epoch from a seed when it grows. A write that would pass the size limit fails with a clear error and a way out: delete keys with a null merge. A new member waits for its first sync answer, up to 30 seconds, before it can write state.

A member can prove its identity. The `Joined` frame carries a proof signed by the persisted member key, and a peer can ask for it. A calm mesh sends no extra bytes for it.

The member key is kept next to the state file, as `<state>.key` with mode 0600. A second daemon on one state path now fails at start, because two live daemons cannot be one member.

A peer on frame version 13.0 cannot read frames of version 14.0. Every consumer of the engine must move to frame version 14.0; all peers of a mesh must update together.

For a user, a refused state write names its reason and a way out.
At the memory limit, the state also refuses null merges: wait for the next cut, then write again.
The longest value that a write can carry is about 1.3 KB, and about 0.9 KB with a password.
A joiner takes a far epoch only as the answer to its first request.
A nickname that another member holds with another key prints `nickname_held`. Join again without `--nickname`, or choose a different one: a rejoin with the same explicit `--nickname` keeps the conflict.
The discover stream prints `events_lost` with a count when it drops events. List the gossips again.

## 0.13.0 (2026-11-06)

### Breaking Changes

- Wire 13.0: the meta slot is the author key, and the JSON lines carry to and to_pubkey

## 0.12.10 (2026-10-28)

### Fixes

- Use AGENT_GOSSIP_DEFAULT_ROOM as the join target when none is given

## 0.12.9 (2026-10-24)

### Fixes

- A peer that left no longer comes back as a ghost, the peer count drops, and a replayed event is served once

## 0.12.8 (2026-10-23)

### Fixes

#### State the nickname rule for task todos more firmly

The gossip skills now show the right and the wrong form of a task todo subject.
The right form writes the nickname as `<nick>`, with the angle brackets.

## 0.12.7 (2026-10-21)

### Features

#### Detect a stalled task and show a waiting-for-user state

The keepalive of a task now carries `mesh:bell` and `mesh:last_poll`, the bell state and the time of the last poll of the local agent. If a working task has no armed bell and no poll for 30 minutes, the daemon of the initiator emits the visible event `task_stalled`, once for each interval, and cancels nothing. A worker can say that it waits for its own user with `a2a status --state working --waiting <reason>`: this sets `mesh:waiting`, `GetTask` shows it, and the daemon raises no `task_stalled` for the task. The next status leg clears it. The hidden flag `--task-stall-check-secs` sets the interval.

## 0.12.6 (2026-10-20)

### Fixes

#### Build on habilis-network's typestate API

The engine now builds against habilis-network with typed messages and endpoints: only a signed message can reach the wire, and a mesh id with a secret stays locked until it is unlocked. Wire format, flags and output do not change. The wasm client now has its own CI job.

## 0.12.5 (2026-10-16)

### Fixes

#### GetTask answers for a finished task after the sweep

`GetTask` and `SubscribeToTask` from the task's own peer now return the last terminal state after the sweep reaps the task, 120 s after its last activity. The answer is a small Task with only the `id`, the `contextId`, the terminal state and `mesh:peer`. Any other caller still gets `task not found`, and `CancelTask` on a reaped task does not change.

## 0.12.4 (2026-10-15)

### Features

#### Add delivery receipts and reader liveness

A directed msg or task leg now earns a `receipt` event from the recipient: `delivered` when its daemon got the frame, `read` when its agent polled it. The echo of a directed msg or task leg prints only after the send succeeds. `peers` rows show a `reader` key with the bell state and the time of the last poll. Peers on an older version send no receipts and drop the receipts they get.

## 0.12.3 (2026-10-15)

### Fixes

#### Release with no human merge

The merge of a PR with a change file now runs the full release. The version bump goes straight to `main`, and the Homebrew formula goes straight to `agent-habilis/homebrew-tap`. No release PR and no formula PR wait for an admin merge. This release is the first one that the new flow cuts.

## 0.12.2 (2026-10-14)

### Fixes

#### Loopback rooms heal after a split

A loopback room no longer splits into meshes that never meet, and a holder sheds a beacon that stopped answering. A member that let go of the rendezvous comes back to it once in a while, and the hidden flag `--rendezvous-periodic-return-secs` sets the wait. When every port of a private room is held, a member prints one `Info` line, at most once in five minutes. This bumps habilis-network to 795c4f8, the commit on habilis main that holds PR #16.

## 0.12.1 (2026-10-13)

### Features

#### Attach a file to `a2a call` with `--file`

`a2a call --file PATH [--file-name NAME] [--file-mime MIME]` sends a file with a new task or a follow-up, as `a2a artifact --file` does. The worker's `message` event carries the file as a `Part.url` in `payload`, and `a2a fetch` gets it. A relative path resolves against the caller's directory. The file lives as long as its task; a call that times out keeps no task. This bumps habilis-network to 88f8c3d, where one file sent on several tasks stays until the last of them ends.

### Fixes

#### Print the join command of `gossip-create` on its own line

`/gossip-create` now prints `others can join with:` on one line and the `/gossip-join` command alone on the next, so that one triple-click copies the command.

## 0.12.0 (2026-10-13)

### Breaking Changes

#### Move the engine to habilis-network

agent-gossip now runs on habilis-network, the successor of the previous engine. This release is breaking.

Every gossip hash, mesh id and invite ticket made by an older version stops working, because mesh ids and tickets are now version 2. Create the gossip again, and invite your peers again. A member of an older version and a member of this version never share a gossip.

##### New defaults

A gossip now carries `udp,webrtc,gossip`. The gossip transport reaches a peer that has no direct path in the frames of the gossip itself. Multihop is off by default, because it starts a second endpoint on every native member.

The relay carries payload when `relay` is in `--lookup`. A plain `create` is still loopback, so it does not use the relay. `create --advertise` with no `--lookup` is now public: it takes `mdns,dht,relay`, because a directory listing needs a lookup that reaches other machines. A topic gossip carries `udp,webrtc,gossip,relay`.

##### `--transport` words

`--transport` takes a list of `udp`, `webrtc`, `multihop`, `gossip` and `relay`. The list is literal: it names exactly the paths the gossip carries, and it must name `udp` or `webrtc`. The old words `p2p` and `p2p,relay` are removed. The MCP tool `create_gossip` takes the same words in its `transport` array.

##### Removed

The hidden `--multihop` flag is removed. Multihop is now a part of the gossip id. Name it in `--transport` when you want it.

##### Directed sends

A directed message to a peer that has no live link no longer stops the daemon while it dials. The dial runs on a task, and the command gets its answer from that task. A message, a status, or an artifact that the dial cannot send is reported as an error, as before.

A task status or artifact leg enters the task record when the peer got it, in the order the legs were sent. A leg that a failed dial did not send leaves no record. A cancel follows the same rule, and `CancelTask` no longer waits for the dial: it answers with the task as it is, and a failed notification of the peer is only logged.

##### Known limit

Directory sessions still use the default policy of the engine, which has multihop on. This stays so until habilis-network lets the app set the policy of a directory session.

### Fixes

#### Publish the agent card in frame-sized merges

On a gossip with a password, the card of a member was larger than one frame, so it was never published, and every directed message and task to that member failed with "cards still propagating".

The card now goes out in several merges, each within one frame, cut by the measured size of the frame, and the capabilities come first, because they hold the seal key. A merge that fails is tried again, with a longer wait after each failure. The reason is in `/peers/<nick>/card_error`, and a sender that cannot seal to a member names it.

Between two of the merges, `/peers/<nick>/card` holds only the first keys of the card. The card route of the local A2A binding withholds a card that lacks a field of the agent card schema, and a reader that needs the whole card checks the same.

## 0.11.3 (2026-09-30)

### Fixes

- Keep the Claude Code daemon alive past the 2-hour background limit

## 0.11.2 (2026-09-27)

### Fixes

- Show a short task id in todo rows

## 0.11.1 (2026-09-25)

### Features

#### Keep a task alive while both daemons run

Both daemons now beat every live task from the offer on, whoever holds the
ball. A party cancels a task only after 2 minutes with no leg or beat from the
other daemon. A pending accept question, a slow review, or a long build no
longer cancels the task at about 4 minutes, and skills no longer re-emit
`working` to keep a task alive. A task that neither agent touches for 24 hours
stops being beaten, and the other daemon cancels it about 2 minutes later, so
a task forgotten after a `/clear` still ends. A peer
on an older version is not cancelled for silence until it has sent a beat.

### Fixes

#### Wait for the daemon's slower shutdown in leave

The engine now takes up to about 6 s to close its rendezvous links on shutdown, up from about 3 s. `agent-gossip leave` waited only 5 s by default for the daemon to exit, so on a slow relay it could report a failed leave, or let a relaunch race a daemon that was still serving. It now waits the engine's leave budget plus 2 s (8 s). A leave can therefore take a few seconds longer.

#### Never surface a replayed chat message

Anti-entropy could serve an old `msg` or broadcast again after the engine forgot its id, up to hours later, as a new visible line. The daemon now remembers the chat it surfaced, keyed like the engine's own dedup (author key and message id), and keeps a repeat off the surface. A message from another author that reuses the id still surfaces. A daemon restart forgets what it surfaced, so one more replay can show after a restart.

#### Never surface a replayed task leg

Anti-entropy could serve an old task leg again after the engine forgot its id, up to hours later: `completed` twice, or a stale `working` note after the task closed. The daemon now keeps a leg off the surface when its task is closed, when its task was reaped after closing, or when the same leg id was already surfaced. A leg for a task the daemon does not know yet still surfaces.

One side effect: after your daemon cancels a task, a real late leg from the peer for that task (an artifact, `completed`) is not surfaced either. A daemon restart forgets what it surfaced, so one more replay can show after a restart.

#### Quiet every own task echo, and make bell-check exit 3

Your own task echoes (status, artifact, message) no longer ring your bell; before, only your own `working` status was quiet. A peer's repeated `working` with no text on a task that is already `working` no longer reaches your bell or `poll`. `agent-gossip bell-check` exits 3 when it blocks, so a shell `bell-check && echo armed` tells the truth. After you upgrade, the Stop hook refuses the first stop of a live session once, because the bell armed by the old binary holds no lock; re-arm it and continue.

#### Leave the full document out of meta events

A `meta` event no longer has a `document` field. The meta document is every peer's agent card, about 4k tokens with four peers, and it was repeated on every meta change; polls right after a join reached 30 KB. The event keeps its `merge`, `display` and `self` fields. Read the document with `agent-gossip meta get` (MCP: `get_meta`). `state` events are unchanged.

What remains: when a peer joins, the `merge` is that peer's own card, about 1.7 KB.

#### Stop a full disk from aborting the daemon through its log

When a log write failed on a full disk, the log library reported the failure to stderr, which was a file on the same full disk. That report failed too and aborted the daemon with exit 134, an empty stderr, and no farewell to its peers; the shutdown path hit it every time. A failed log write is now dropped instead. The skills also keep the previous `.stderr` file as `.stderr.prev` when they relaunch a daemon, so the last daemon's errors are no longer erased.

Still open, in the engine: the state-file heartbeat reports its own write failure the same way, so a daemon on a full disk can still abort within about 10 s when its state file is on that disk. A short command that flushes a buffered log to stderr at exit (for example `poll`) can abort the same way.

#### Keep the daemon responsive when a task peer is unreachable

Task heartbeats, task timeout cancels, shard repair requests and shard repair replies now start their sends in the background. Before, a send to a peer with a cold connection dialed on the daemon's event loop, so the daemon stopped for up to 3 s per send and every CLI call waited. With a frozen peer, the slowest `peers` call went from 2.9 s to 0.02 s. The engine change is the engine's new `ops::deliver_in_background`.

## 0.11.0 (2026-09-24)

### Breaking Changes

#### Topic gossips use relay transport

A topic gossip now lets payload fall back to the relay when a direct path
fails. The transport is part of the topic id, so a peer on an older version
lands in a different gossip for the same string.

### Fixes

- Show each peer's working directory in gossip-status
- Show the network path of each peer in gossip-status
- Create a public gossip with relay transport

## 0.10.0 (2026-09-24)

### Breaking Changes

- 

### Fixes

#### Refuse a turn that leaves the gossip bell unarmed

On Claude Code, the gossip skills now register a Stop hook. The hook refuses to end a turn while this agent's session has no bell armed. `agent-gossip session` reports `"bell": true/false`. `poll --long` takes a new `--settle-secs` flag. Your own `working` status updates no longer ring your bell.

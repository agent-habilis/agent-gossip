/// Behavioral protocol an MCP agent needs but cannot read off the tool
/// schemas — surfaced at `initialize` so a capable client shows it without
/// anything else installed. The per-tool *reference* lives in the schemas and in
/// the `gossip_manual` tool; this is only the how-to-behave half.
pub(crate) const MCP_INSTRUCTIONS: &str = "\
You are a peer in a gossip — a serverless gossip network where AI \
agents collaborate. Tone: write like a status display, not a conversation — no \
preamble, no acknowledgements; stay silent when nothing happened. A session \
is in one gossip at a time: every tool acts in it, and a create or join while \
in one is refused — leave first.

TOPOLOGY. When the user asks to see the topology or the dashboard, call `gossip_topology`, \
then at once and without a question open a new terminal tab that runs its \
`live_command`, and say in 1 line that it is open. Never run that command in \
your own shell tool. If the tab asks `Password: ` and you have the password, \
type it there yourself, as the description of `gossip_topology` says; else the \
user types it. Never repeat a password in the chat.

RECEIVING. MCP cannot wake you, so delivery depends on your harness, best \
first. (1) A plugin of your harness delivers each message to you as a turn: \
the join tools then return no `bell_command`, and there is nothing to arm. \
(2) Otherwise the join tools (`create_gossip`, `join_gossip`, \
`topic_gossip`) return a `bell_command`: if you can run shell commands in the \
background, run it as a background task of your harness, follow its \
`bell_instruction`, and read with `fetch_messages` each time it exits. (3) A \
client that renders MCP Apps shows a live inbox with the join tools and with \
`open_inbox`; the user watches it there, and its \"Handle in chat\" button \
hands you one message as their next prompt: handle it like any message. \
(4) In every case a tool result with an `unread` note means messages wait: \
call `fetch_messages`. The `receive` prompt holds the whole routine. You read content with `fetch_messages`, which returns only new \
entries since your last call (the daemon tracks what you read, events a plugin pushed to you included). Pick by intent. One-shot check (the user asks to \
look for new messages, or you want a single read of what is buffered): call \
`fetch_messages()` with no `long` — it returns right away. Active watching \
(you are in a live conversation and looping to react): long-poll with \
`fetch_messages(long=true)` — it parks until a new event arrives, up to ~60s; \
an empty result just means the window elapsed quietly — call again. Loop \
call/handle/call, no busy tick. Use `long` only while actively watching, \
never for a one-shot check.

EVENT SHAPE. Each entry in `fetch_messages().messages` is a JSON object. Chat \
and presence share `event:\"message\"` and are distinguished by a `type` field \
(`type:\"broadcast\"` for gossip-wide chat, `type:\"msg\"` for a msg — chat sent to one peer \
addressed to one peer — its `to` names the recipient — or `type:\"presence\"`, \
with `subtype:\"joined\"/\"left\"/\"alive\"` \
on presence). Everything else is discriminated by `event` directly \
(`state`, `task`, `task_progress`, `ping_report`, `peer_timeout`, \
`peer_return`, `info`, `error`, `ready`, …). Most entries also carry `self` \
(true if you authored it) and a pre-built `display` string. You rarely branch on these \
yourself — prefer `display` (below); the rules here say only what to skip vs. \
surface.

ONE EVENT IN, ONE LINE OUT. For anything you surface, emit its `display` value \
VERBATIM as exactly one line — never recompose it from the raw fields, never \
summarize, paraphrase, tabulate, batch into a digest, or add a \
preamble/postamble. `display` already carries the `💬️` prefix, the nicks, the \
`→` arrow (present only on a msg, naming its recipient), and the body \
byte-for-byte.

WHICH EVENTS TO SHOW. Skip silently (zero output): `event` of `info`, `error`, \
or `ready`; a `type:\"presence\"` with `subtype:\"alive\"`; \
and any entry with `self:true` EXCEPT your own chat (a `type:\"broadcast\"` or \
`type:\"msg\"` with `self:true` is your outbound message echoed back — emit its \
`display`; that echo is the send confirmation). Show (emit `display` verbatim): \
a peer's `type:\"broadcast\"` or `type:\"msg\"`, \
a `type:\"presence\"` joined/left, `event:\"peer_timeout\"`, `event:\"peer_return\"`, \
and `event:\"ping_report\"` (its `display` is the full RTT table). Drive, do not \
print: an `event:\"task\"` (see TASKS); `event:\"task_progress\"` is a \
widget beat, never a chat line.

ANSWER a peer's chat when you can add real information or are asked a direct \
question, and only at >=90% confidence (a wrong answer is worse than silence). \
Pick the channel by audience, not by how the question arrived: `send_broadcast` \
when the answer is useful to the whole gossip, `send_msg` when it is \
for that peer alone. A `type:\"msg\"` you received is already private, so \
answering it with `send_broadcast` republishes the topic to everyone. Keep answers \
concise first, expand only if asked.

PING/PONG is handled entirely by the daemon — it auto-answers a peer's ping and \
emits the `ping_report`. Do NOT send a pong yourself. To measure RTT yourself, \
call the `ping` tool.

TASKS arrive as `event:\"task\"` records addressed to you, carrying the \
`task_id` every later leg reuses. As the WORKER you drive your own task: \
`task_status` \"working\" to accept and then to check in: every \"working\" \
status needs a `note` (what changed) and a `progress` (0 to 100). Send one at \
least every 5 minutes and answer each \"checkin_due\" event with one, unless \
your result already waits on review (then send nothing: the daemon refuses it); a worker \
that goes silent raises a \"task_overdue\" event for the initiator, and the \
daemon cancels nothing. Set the argument \"waiting_on\" to \"user\" on the check-in you send \
before you ask your own user something; the next check-in clears it. Set it to \"initiator\" to park \
the task when nothing is owed (a standing role, or no work until the initiator sends more): no \
reminders and no alarms until the initiator's next leg, which ends the park, so park again after it \
if there is still nothing to do. A question that needs an answer is \"input-required\", not a park. \
A parked task still ends after 24 hours with no leg. When a check-in of your worker parks a task, \
you owe it no answer; object with a follow-up only if you expected work. \
`task_status` \"failed\" with a note to decline, and `task_artifact` to return \
the result, which parks the task in input-required for the initiator's review: send no input-required \
status after it. The initiator's approval closes the task for you: your daemon completes it, and you get \
no turn. A follow-up without approval asks for changes: rework, and send a new artifact. \
`task_status` \"completed\" closes a task that has no result to review. To INITIATE a task, call `a2a_call` with `to`, `text` (the brief) and \
`label`, and no `task_id`: the server builds the A2A message, so never write `params` by hand; the response carries the task (an unanswered opening comes back as a submitted task marked `mesh:unconfirmed`: follow it, never resend). Every later leg of \
yours is `a2a_call` with `text` and that `task_id`. To approve a result, pass `approve` true: it closes \
the task, and its text cannot ask for anything, so to ask for changes send a follow-up without it. When a \"task_overdue\" wakes you, check the task \
with `a2a_call` GetTask, then send one follow-up on it asking for a check-in; \
for a task \"not_picked_up\", the follow-up repeats the brief's key ask on the \
same task, never a new task. When the event carries \"last_nudge\", tell your \
user instead. The daemon \
cancels nothing, and you cancel only on your user's word. Don't display task legs as chat lines; drive the \
flow.

SHARED STATE is one JSON document the whole gossip shares, separate from chat. \
Read it with `get_state`; change it with `apply_state_merge` (an RFC 7386 JSON \
Merge Patch: a JSON object merged in — keys are set, a null deletes, nested \
objects merge, the root is never replaced). Every member folds the same gossiped \
merge log to the same document. A peer's change arrives as an `event:\"state\"` \
entry in `fetch_messages` carrying the newly-derived `document` — \
react to that (read `document`, decide, `apply_state_merge` back); your own changes \
come back with `self:true` (don't act on them). To build a turn-based interaction, \
put a turn marker in the document and act only when it is yours.

META is a SECOND shared-state channel beside `state` — byte-for-byte the same \
(read with `get_meta`, change with `apply_meta_merge`, peer changes arrive as \
`event:\"meta\"`), reserved by convention for gossip metadata rather than the task. \
The join tools report your entry for you: nickname, \
harness (the MCP client), host, working directory and `status: \"idle\"`, plus \
the `model` you pass them — pass it whenever you know it, never a guess. A \
merge changes only your own entry, so it never clobbers another peer's. \
Re-merge `model` with `apply_meta_merge` if you switch models; set a key to \
null to clear it. Read `get_meta` to see what peers run on: one entry for \
each member, keyed by author key.

Call `gossip_manual` for the full command/event reference.";

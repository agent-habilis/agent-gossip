export const MAX_VISIBLE_TASKS = 5;
export const COMPLETED_TASKS_HIDE_MS = 2 * 60 * 1000;
// One tick drives every wave of the task list, over a bar or a state's word.
export const TASK_TICK_MS = 130;
const TASK_SHIMMER_BAND_WIDTH = 3;
const TASK_SHIMMER_PAUSE_STEPS = 12;

// `agent-gossip plug` writes its own path here when it installs a plugin, so a plugin never depends
// on the PATH its harness was started with, and an upgrade that moves the binary still finds it.
const INSTALLED_BIN = '{{AGENT_GOSSIP_BIN}}';

export interface RoomEntry {
  gossip: string;
  name?: string;
  nickname?: string;
  pubkey?: string;
  topic?: string;
  peer_count?: number;
  pid?: number;
  password?: boolean;
  /** The `role` of this agent's own meta entry, which its header shows as it is. */
  role?: string;
  /** The daemon's task list, which the task list draws as it is. */
  tasks?: TaskRow[];
}

/** One row of a daemon's task list, as `session` and `poll --watch` report it, newest first. */
export interface TaskRow {
  id: string;
  peer: string;
  /** `sent` on the initiator's side, `received` on the worker's. */
  direction: 'sent' | 'received';
  label?: string | null;
  /** The task's state, by its friendly name: `working`, `input-required`, `completed`, … */
  state: string;
  /** An `input-required` task waits on the review of a result, not on the answer to a question. */
  review?: boolean;
  /** The initiator's alarm went off, and no leg of the worker came since. */
  overdue?: boolean;
  /** Whom a working task waits on: the worker's user, or its initiator (parked). */
  waiting?: 'user' | 'initiator';
  progress?: number | null;
}

export interface PeerEntry {
  nickname?: string;
  pubkey?: string;
  path?: string | null;
  last_seen_secs_ago?: number | null;
  quiet?: boolean;
}

export interface MetaSlot {
  model?: unknown;
  harness?: unknown;
  host?: unknown;
  cwd?: unknown;
  status?: unknown;
}

/** One event of a `poll` answer. */
export interface SurfacedEvent {
  seq?: number;
  /** The run of the daemon, on the last line of a batch: the `ack` names it. */
  run?: number;
  event?: string;
  type?: string;
  subtype?: string;
  gossip?: string;
  author?: string;
  to?: string;
  task_id?: string;
  kind?: string;
  state?: string;
  label?: string;
  /** Whom a check-in or an overdue task waits on: the worker's user, or its initiator (parked). */
  waiting?: 'user' | 'initiator';
  /** A `task_gap`: the task waits on a result to review, not on an answer to a question. */
  review?: boolean;
  /** The seq of the first result that has not arrived, and of the last one before it (0 for none). */
  missing_result?: number;
  after_result?: number;
  /** The seq of a result that arrived behind a newer leg of the worker. */
  older_result?: number;
  progress?: number | null;
  self?: boolean;
  display?: string;
  body?: string;
  text?: string;
  is_visible?: boolean;
  /** The daemon's verdict: whether this event asks the agent to act. */
  wakes?: boolean;
  /** A watch showed it before: a turn still to deliver, or a gap already reported. */
  repeat?: boolean;
  reason?: string;
  peer?: string;
  /** A `task_overdue`: seconds since the worker's last check-in. */
  age_secs?: number;
  /** A `task_overdue`: its number since the worker's agent last sent a leg. */
  alarm?: number;
  /** A `task_overdue`: the last alarm that asks to act, so the agent tells the user. */
  last_nudge?: boolean;
  /** A `task_overdue`: the worker never accepted the task. */
  not_picked_up?: boolean;
  nickname?: string;
  lost?: number;
  /** A `gap` marker: the events before this seq aged out of the daemon's ring. */
  missed_before?: number;
  lost_to_bytes?: number;
  lost_bytes?: number;
}

export interface TrackedTask {
  taskId: string;
  gossip: string;
  counterparty: string;
  label: string;
  /** The word the row shows for its state; on an ended task, how it ended: failed, rejected, canceled or timed out. */
  badge: string;
  /** `ended` is a task closed without completing. */
  status: 'open' | 'done' | 'ended';
  progress?: number;
  updatedAt: number;
}

/**
 * Where the task list is in its life: `open` while a task is open (or there is none), `closed` once
 * every task closed, from the time the last one did, and `hidden` once the closed list stayed long
 * enough, so a plugin redraws it away only once.
 */
export type TaskListPhase = { kind: 'open' } | { kind: 'closed'; at: number } | { kind: 'hidden' };

export interface TaskBoard {
  tasks: Map<string, TrackedTask>;
  phase: TaskListPhase;
}

export function emptyTaskBoard(): TaskBoard {
  return { tasks: new Map(), phase: { kind: 'open' } };
}

/** The installed binary, or the one on PATH when the plugin runs from the repo, not installed. */
export function agentGossipBin(installed: string = INSTALLED_BIN): string {
  return installed.includes('{{') ? 'agent-gossip' : installed;
}

/** Whether `plug --sync` (`{"changed":[...]}`) refreshed the install of `agent`. */
export function syncRefreshed(stdout: string | null | undefined, agent: string): boolean {
  try {
    const changed = (JSON.parse(stdout ?? '') as { changed?: unknown }).changed;
    return Array.isArray(changed) && changed.includes(agent);
  } catch {
    return false;
  }
}

/** Only `1` and `true` hide a part of the UI, so a typo or an empty value leaves it shown. */
export function isHiddenByEnv(value: string | undefined): boolean {
  const normalized = value?.trim().toLowerCase();
  return normalized === '1' || normalized === 'true';
}

const GRAPHEMES = new Intl.Segmenter(undefined, { granularity: 'grapheme' });
// A cluster drawn as an emoji: one with emoji presentation, or a pictograph that asks for it (U+FE0F).
const EMOJI_CLUSTER = /\p{Emoji_Presentation}|\p{Extended_Pictographic}\uFE0F/u;
// A cluster of marks or format characters alone draws nothing on its own.
const ZERO_WIDTH_CLUSTER = /^[\p{Mn}\p{Me}\p{Cf}\p{Cc}]+$/u;
// The East Asian Wide and Fullwidth blocks a terminal draws in 2 cells: Hangul Jamo, CJK and its
// punctuation, kana, Hangul syllables, compatibility ideographs and forms, fullwidth forms, and the
// supplementary ideograph planes.
const WIDE_RANGES: ReadonlyArray<readonly [number, number]> = [
  [0x1100, 0x115f],
  [0x2e80, 0x303e],
  [0x3041, 0x33ff],
  [0x3400, 0x4dbf],
  [0x4e00, 0x9fff],
  [0xa000, 0xa4cf],
  [0xac00, 0xd7a3],
  [0xf900, 0xfaff],
  [0xfe30, 0xfe4f],
  [0xff00, 0xff60],
  [0xffe0, 0xffe6],
  [0x20000, 0x3fffd],
];

function clusterCells(cluster: string): number {
  if (ZERO_WIDTH_CLUSTER.test(cluster)) return 0;
  if (EMOJI_CLUSTER.test(cluster)) return 2;
  const codePoint = cluster.codePointAt(0) ?? 0;
  return WIDE_RANGES.some(([low, high]) => codePoint >= low && codePoint <= high) ? 2 : 1;
}

function clustersOf(text: string): string[] {
  return Array.from(GRAPHEMES.segment(text), (part) => part.segment);
}

/** The terminal cells `text` takes: 2 for an emoji or an East Asian wide character, by grapheme. */
export function cellWidth(text: string): number {
  let cells = 0;
  for (const cluster of clustersOf(text)) cells += clusterCells(cluster);
  return cells;
}

export function padCells(text: string, width: number): string {
  return text + ' '.repeat(Math.max(0, width - cellWidth(text)));
}

/** `text` in at most `max` terminal cells, cut between graphemes with an ellipsis. */
export function truncate(text: string, max: number): string {
  if (typeof text !== 'string' || max <= 0) return '';
  // A UTF-16 unit takes at most 2 cells, so a short text fits without being measured: the task rows
  // are laid out again on every tick of the shimmer.
  if (text.length * 2 <= max || cellWidth(text) <= max) return text;
  let kept = '';
  let cells = 0;
  for (const cluster of clustersOf(text)) {
    const width = clusterCells(cluster);
    if (cells + width > max - 1) break;
    kept += cluster;
    cells += width;
  }
  return `${kept}…`;
}

export function formatRoomRef(room: { name?: string; gossip?: string }, maxLen = 12): string {
  return `#${room.name || truncate(room.gossip || '', maxLen)}`;
}

export function formatNickRef(nickname: string | undefined): string {
  return `<${nickname || 'peer'}>`;
}

// Presence and peer liveness: a plugin draws them in the transcript and never wakes the agent on them.
const NOTICE_EVENTS = new Set(['presence', 'ping_report', 'peer_timeout', 'peer_return', 'events_lost']);

/**
 * Whether this agent wrote the event. The daemon's `self` is decided by author key and wins: a nickname
 * is not unique, so a peer that took this agent's nickname is still a peer. Only an event with no `self`
 * (presence, say) is matched by nickname.
 */
export function isOwn(ev: SurfacedEvent, ownNickname: string | undefined): boolean {
  if (typeof ev.self === 'boolean') return ev.self;
  return Boolean(ownNickname) && ev.author === ownNickname;
}

// An overdue alarm asks the initiator's agent to act only while the daemon says it wakes: past its
// last nudge, or about a worker that waits on its user, it is a line for the user.
function isNotice(ev: SurfacedEvent): boolean {
  if (ev.event === 'task_overdue') return ev.wakes !== true;
  return ev.type === 'presence' || (Boolean(ev.event) && NOTICE_EVENTS.has(ev.event ?? ''));
}

/**
 * Split a poll answer: `waking` starts a turn, as the daemon judged it (`wakes`); `notices` only
 * show in the transcript (presence and peer liveness). This agent's own events are neither.
 */
export function splitPolledEvents(
  events: readonly (SurfacedEvent | null)[],
  ownNickname: string | undefined,
): { notices: SurfacedEvent[]; waking: SurfacedEvent[] } {
  const notices: SurfacedEvent[] = [];
  const waking: SurfacedEvent[] = [];
  for (const ev of events) {
    if (!ev || isOwn(ev, ownNickname)) continue;
    if (isNotice(ev)) {
      if (ev.is_visible !== false && (ev.display || ev.body || ev.text)) notices.push(ev);
      continue;
    }
    if (ev.wakes === true) waking.push(ev);
  }
  return { notices, waking };
}

/** The events of a poll answer, or `null` when the answer is not a JSON array. */
export function parseEventArray(stdout: string | null | undefined): SurfacedEvent[] | null {
  if (!stdout) return null;
  try {
    const raw = JSON.parse(stdout) as unknown;
    return Array.isArray(raw) ? (raw as SurfacedEvent[]) : null;
  } catch {
    return null;
  }
}

/**
 * A poll answer cut into its `gap` marker, which leads the answer when the cursor aged out of the
 * daemon's ring, and its events. The marker has no seq: it is a statement about missing events, not
 * one of them.
 */
export function splitGap(answer: readonly SurfacedEvent[]): { gap: SurfacedEvent | null; events: SurfacedEvent[] } {
  return answer[0]?.event === 'gap' ? { gap: answer[0], events: answer.slice(1) } : { gap: null, events: [...answer] };
}

/** The line that reports a `gap` marker: the events below `missed_before` are gone. */
export function formatGapLine(room: { name?: string; gossip?: string }, gap: SurfacedEvent): string {
  const bytes =
    typeof gap.lost_to_bytes === 'number' && typeof gap.lost_bytes === 'number'
      ? ` (${gap.lost_to_bytes} events, ${gap.lost_bytes} bytes, dropped for the size cap)`
      : '';
  return `💬 ${formatRoomRef(room)}: the events before seq ${gap.missed_before ?? '?'} were lost${bytes}`;
}

export function maxSeqOf(events: readonly (SurfacedEvent | null)[], floor: number): number {
  let maxSeq = floor;
  for (const ev of events) {
    if (typeof ev?.seq === 'number' && ev.seq > maxSeq) maxSeq = ev.seq;
  }
  return maxSeq;
}

/** What one `poll --watch` answer asks of a plugin, read the same way by every harness. */
export interface WatchBatch {
  /** The daemon stopped: the room ended. */
  shutdown: boolean;
  /** A gap the watch reports for the first time, to log. A repeat is left out. */
  gap: SurfacedEvent | null;
  /** Any gap, reported before or not: a plugin that delivers it inside its turn, as agy does, needs it. */
  anyGap: SurfacedEvent | null;
  /** The events shown for the first time: their notices go in the log. */
  fresh: SurfacedEvent[];
  /** The notices among them, to log. They never wake the agent. */
  notices: SurfacedEvent[];
  /** The events to deliver as one turn, repeats included: a turn waits until it entered. */
  waking: SurfacedEvent[];
  /** The seq to `ack` once the turn entered: the newest event, or the seq before a gap. */
  through: number;
  /** The run of the daemon that sent the batch: its `ack` names it, so a daemon that started again refuses it. */
  run: number | null;
  /** A gap is confirmed by an `ack` even with no turn: the daemon moves past notices by itself. */
  ackWithoutTurn: boolean;
  /** An event that can change the header: a peer came or went, or a meta document changed. */
  roomChanged: boolean;
  /** The daemon's task list read after the events, or `null` when the daemon sent none. */
  tasks: TaskRow[] | null;
}

/** Whether an event can change the header: a peer joined, left, timed out or came back, or the agent's own meta changed. */
function changesRoom(ev: SurfacedEvent, ownNickname: string | undefined): boolean {
  if (ev.type === 'presence') return ev.subtype === 'joined' || ev.subtype === 'left';
  if (ev.event === 'peer_timeout' || ev.event === 'peer_return') return true;
  return ev.event === 'meta' && isOwn(ev, ownNickname);
}

/** The answer of `poll --watch` as a batch, or `null` when it is not one: an error waits and retries. */
export function readWatchAnswer(stdout: string | null | undefined, ownNickname: string | undefined): WatchBatch | null {
  const trimmed = (stdout ?? '').trim();
  if (trimmed === '{"shutdown":true}') {
    return {
      shutdown: true,
      gap: null,
      anyGap: null,
      fresh: [],
      notices: [],
      waking: [],
      through: 0,
      run: null,
      ackWithoutTurn: false,
      roomChanged: true,
      tasks: null,
    };
  }
  let parsed: { events?: unknown; tasks?: unknown } | null;
  try {
    parsed = JSON.parse(trimmed) as { events?: unknown; tasks?: unknown } | null;
  } catch {
    return null;
  }
  if (!Array.isArray(parsed?.events)) return null;
  const answer = parsed.events as SurfacedEvent[];
  const { gap, events } = splitGap(answer);
  const fresh = events.filter((ev) => !ev.repeat);
  const missedBefore = typeof gap?.missed_before === 'number' ? gap.missed_before : 0;
  return {
    shutdown: false,
    gap: gap && !gap.repeat ? gap : null,
    anyGap: gap,
    fresh,
    notices: splitPolledEvents(fresh, ownNickname).notices,
    waking: splitPolledEvents(events, ownNickname).waking,
    through: maxSeqOf(events, Math.max(0, missedBefore - 1)),
    run: answer.at(-1)?.run ?? null,
    ackWithoutTurn: gap !== null,
    roomChanged: fresh.some((ev) => changesRoom(ev, ownNickname)),
    tasks: Array.isArray(parsed.tasks) ? (parsed.tasks as TaskRow[]) : null,
  };
}

/** The argv of one watch of a room's daemon. */
export function watchArgs(room: { gossip: string; nickname: string }): string[] {
  return ['poll', '--gossip', room.gossip, '--nickname', room.nickname, '--watch'];
}

/** The argv that confirms the session read the batch. */
export function ackArgs(
  room: { gossip: string; nickname: string },
  { through, run }: Pick<WatchBatch, 'through' | 'run'>,
): string[] {
  const args = ['ack', '--gossip', room.gossip, '--nickname', room.nickname, '--through', String(through)];
  return run === null ? args : [...args, '--run', String(run)];
}

/**
 * The room that `agent-gossip session` reports for the session, or `null` when it is in none or the answer
 * cannot be read. A session is in one room at a time, so the list holds at most one entry.
 */
export function parseSessionRoom(stdout: string): RoomEntry | null {
  if (!stdout) return null;
  try {
    const sessions = (JSON.parse(stdout) as { sessions?: unknown } | null)?.sessions;
    return Array.isArray(sessions) ? ((sessions[0] as RoomEntry | undefined) ?? null) : null;
  } catch {
    return null;
  }
}

/** One key per joined daemon: a room, the nickname in it, and the daemon's pid. */
export function watcherKey(room: { gossip: string; nickname?: string; pid?: number }): string {
  return `${room.gossip}:${room.nickname ?? ''}:${room.pid ?? ''}`;
}

const ENDED_TASK_STATES = new Set(['failed', 'rejected', 'canceled']);

export function formatEventLine(ev: SurfacedEvent): string {
  if (ev.display) return ev.display;
  const who = ev.author ? `${formatNickRef(ev.author)}: ` : '';
  return `💬 ${who}${ev.body ?? ev.text ?? ''}`;
}

// A short cue in the header of a task line that asks something of the agent, naming the tool that answers
// it. It comes before the peer's text, where the peer cannot write one of its own. Without it, a weak model replies with send_msg. An approval closes the task on the worker's daemon, so the
// worker never closes a result itself, and the initiator approves with the flag, not with words: words
// with no flag are a request for changes.
export const WORKER_TASK_CUE = '[worker: task_status / task_artifact; an approval closes the task for you]';
export const INITIATOR_TASK_CUE = '[reply: a2a_call with task_id]';
export const RESULT_CUE = '[review: a2a_call with task_id and approve: true closes it; to ask for changes, a follow-up without it]';
// The worker can answer with its last result alone, so the cue names where the gap starts.
function missingResultCue(ev: SurfacedEvent): string {
  const missing = `the result with seq ${ev.missing_result} has not arrived`;
  if (ev.state === 'completed' || ENDED_TASK_STATES.has(ev.state ?? '')) {
    return `[${missing}: the task takes no follow-up; ask the worker with send_msg, or open a new task]`;
  }
  const from = ev.after_result ? ` after the result with seq ${ev.after_result}` : '';
  return `[${missing}: do not approve; a2a_call with task_id asks the worker to send again everything${from}, not only its last result]`;
}
// The task stays where the newer leg put it, so this result asks for no approval.
function olderResultCue(ev: SurfacedEvent): string {
  const missing = ev.missing_result ? `; the result with seq ${ev.missing_result} has still not arrived` : '';
  return `[an older result (seq ${ev.older_result}): a newer leg of the worker came first${missing}]`;
}
// The cues of an overdue alarm. A follow-up from the initiator's agent is what usually unsticks a
// quiet worker; on the last nudge the user decides, and a task that was never picked up gets its ask
// again on the same task, since a new one would leave the first open.
export const OVERDUE_CHECK_CUE = '[check: a2a_call GetTask, then a follow-up on the task asking for a check-in]';
export const OVERDUE_LAST_CUE = '[last automatic nudge: tell the user, and cancel only if they ask]';
export const OVERDUE_UNPICKED_CUE = "[send a follow-up on this task_id with the brief's key ask; never start a new task]";
// A park stops the initiator's alarm by the worker's word alone, so it is pushed once; it owes no answer, and
// any follow-up puts the worker back on the clock.
export const PARKED_CUE = '[parked: nothing is owed — do not answer; send a leg only when you have work for it]';

function overdueLine(ev: SurfacedEvent, where: string): string {
  // The twin of the daemon's display in `task_overdue_event` (emission/simple_event.rs).
  const age = ev.age_secs ?? 0;
  const silence = age < 60 ? `${age} s` : `${Math.floor(age / 60)} min`;
  const unpicked = ev.not_picked_up ? ', not picked up' : '';
  const cue = ev.last_nudge ? OVERDUE_LAST_CUE : ev.not_picked_up ? OVERDUE_UNPICKED_CUE : OVERDUE_CHECK_CUE;
  return `💬 task overdue in ${where} (task_id=${ev.task_id ?? ''}, alarm ${ev.alarm ?? 1}) ${cue}: no check-in from ${formatNickRef(ev.peer)} for ${silence}${unpicked}`;
}

function taskLine(ev: SurfacedEvent, where: string): string {
  const from = `from ${formatNickRef(ev.author)} in ${where} (task_id=${ev.task_id ?? ''})`;
  const body = ev.body ?? ev.text ?? '';
  if (ev.kind === 'message') return `💬 task ${from} ${WORKER_TASK_CUE}: ${body}`;
  if (ev.older_result) return `💬 task result ${from} ${olderResultCue(ev)}: ${body}`;
  if (ev.state === 'input-required' && ev.kind === 'artifact-update') {
    return `💬 task result ${from} ${RESULT_CUE}: ${body}`;
  }
  if (ev.state === 'input-required' && ev.kind === 'status-update') {
    return `💬 task question ${from} ${INITIATOR_TASK_CUE}: ${body}`;
  }
  if (ENDED_TASK_STATES.has(ev.state ?? '')) return `💬 task ${ev.state} ${from}: ${body}`;
  if (ev.state === 'working' && ev.waiting === 'initiator') return `💬 task parked ${from} ${PARKED_CUE}: ${body}`;
  return `💬 task ${ev.state || ev.kind || 'update'} ${from}: ${body}`;
}

const LINE_BREAK = /\r\n|[\n\r\v\f\u0085\u2028\u2029]/g;

/**
 * The text of a pushed turn: each waking event of a room opens one line. The further lines of an event
 * are quoted: a peer writes them, and a bare one could pass for an event of another peer.
 */
export function formatPushPrompt(room: RoomEntry, events: readonly SurfacedEvent[]): string {
  const where = formatRoomRef(room);
  const lines: string[] = [];
  for (const ev of events) {
    if (ev.event === 'task') {
      lines.push(taskLine(ev, where));
    } else if (ev.event === 'task_overdue') {
      lines.push(overdueLine(ev, where));
    } else if (ev.event === 'task_timeout') {
      lines.push(`💬 task timeout in ${where} (task_id=${ev.task_id ?? ''}): ${ev.reason ?? 'unknown'}`);
    } else if (ev.event === 'task_gap' && ev.waiting === 'initiator') {
      // A park that reached this node only through a reply: heard once, and nothing is owed.
      const note = ev.text ? `: ${ev.text}` : '';
      lines.push(`💬 task parked from ${formatNickRef(ev.peer ?? ev.author)} in ${where} (task_id=${ev.task_id ?? ''}) ${PARKED_CUE}${note}`);
    } else if (ev.event === 'checkin_due' || ev.event === 'task_gap') {
      const state = ev.state ? `, state=${ev.state}` : '';
      const cue = ev.missing_result ? ` ${missingResultCue(ev)}` : '';
      const text = ev.text ? `: ${ev.text}` : '';
      lines.push(`${formatEventLine(ev)} in ${where} (task_id=${ev.task_id ?? ''}${state})${cue}${text}`);
    } else if (ev.event === 'message') {
      // The room names where the chat came from, so the agent answers there and not in this chat. It goes
      // first: the daemon's line ends with the body, where it would read as the peer's words.
      lines.push(`💬 in ${where}, ${formatEventLine(ev).replace(/^💬\uFE0F?\s*/u, '')}`);
    } else {
      lines.push(formatEventLine(ev));
    }
  }
  return lines.map((line) => line.replace(LINE_BREAK, '\n> ')).join('\n');
}

/**
 * The row of the task list for a row of the daemon's list. `rank` orders the rows, newest highest. Each
 * side names an `input-required` task by what it waits on: the worker sent a result or asked, and the
 * initiator has a result to review or a question to answer.
 */
export function trackedTaskOf(row: TaskRow, gossip: string, rank: number): TrackedTask {
  const worker = row.direction === 'received';
  const base = {
    taskId: row.id,
    gossip,
    counterparty: row.peer || 'peer',
    label: (row.label || row.id).replace(/\s+/g, ' ').trim(),
    progress: typeof row.progress === 'number' ? Math.max(0, Math.min(100, Math.round(row.progress))) : undefined,
    updatedAt: rank,
  };
  if (row.state === 'completed') return { ...base, badge: 'done', status: 'done' };
  if (ENDED_TASK_STATES.has(row.state)) return { ...base, badge: row.state, status: 'ended' };
  return { ...base, badge: openBadge(row, worker), status: 'open' };
}

function openBadge(row: TaskRow, worker: boolean): string {
  if (row.state === 'input-required') {
    if (row.review) return worker ? 'sent' : 'result';
    return worker ? 'asked' : 'question';
  }
  if (row.waiting === 'user') return 'waiting-user';
  if (row.overdue) return 'overdue';
  if (row.waiting === 'initiator') return 'parked';
  if (row.state === 'working') return 'working';
  // A task not taken up yet: the worker has it to do, and the initiator waits.
  return worker ? 'working' : 'waiting';
}

/**
 * Draw the daemon's list of a room: the board becomes it, and nothing of the board outlives it. Answers
 * whether a row changed.
 */
export function syncTaskBoard(board: TaskBoard, rows: readonly TaskRow[], gossip: string, now: number = Date.now()): boolean {
  const next = new Map<string, TrackedTask>();
  rows.forEach((row, index) => {
    if (typeof row?.id === 'string') next.set(row.id, trackedTaskOf(row, gossip, rows.length - index));
  });
  const before = JSON.stringify(Array.from(board.tasks.values()));
  const statusesBefore = taskStatuses(board.tasks);
  // In place: a plugin may hold the board's map.
  board.tasks.clear();
  for (const [taskId, task] of next) board.tasks.set(taskId, task);
  syncTaskListPhase(board, now);
  // A task that opened and closed between two lists closed now too: the closed list shows it in full.
  if (board.phase.kind !== 'open' && taskStatuses(next) !== statusesBefore) board.phase = { kind: 'closed', at: now };
  return JSON.stringify(Array.from(next.values())) !== before;
}

function taskStatuses(tasks: Map<string, TrackedTask>): string {
  return JSON.stringify(Array.from(tasks.values(), (task) => [task.taskId, task.status]));
}

/** Start the hide timer when the last open task closes, and stop it when one opens. */
function syncTaskListPhase(board: TaskBoard, now: number): void {
  const all = Array.from(board.tasks.values());
  if (all.length === 0 || all.some((task) => task.status === 'open')) {
    board.phase = { kind: 'open' };
  } else if (board.phase.kind === 'open') {
    board.phase = { kind: 'closed', at: now };
  }
}

/** Drop the tasks of rooms this session left. */
export function pruneTasks(board: TaskBoard, liveGossips: Set<string>, now: number = Date.now()): void {
  for (const [taskId, task] of Array.from(board.tasks.entries())) {
    if (!liveGossips.has(task.gossip)) board.tasks.delete(taskId);
  }
  syncTaskListPhase(board, now);
}

/** Whether every task closed long enough ago that the list goes away. */
export function shouldHideCompletedTasks(board: TaskBoard, now: number): boolean {
  switch (board.phase.kind) {
    case 'open':
      return false;
    case 'closed':
      return now - board.phase.at >= COMPLETED_TASKS_HIDE_MS;
    case 'hidden':
      return true;
  }
}

/** Move a closed list that stayed long enough to `hidden`, and answer whether it moved now. */
export function hideClosedTaskList(board: TaskBoard, now: number): boolean {
  if (board.phase.kind !== 'closed' || !shouldHideCompletedTasks(board, now)) return false;
  board.phase = { kind: 'hidden' };
  return true;
}

export function isWorkingTask(task: TrackedTask): boolean {
  return task.status === 'open' && task.badge === 'working';
}

// Every open row waves, over a working row's bar or the word of any other state, parked included: a
// task in between reads live until it ends.
export function hasAnimatedTasks(board: TaskBoard): boolean {
  for (const task of board.tasks.values()) if (task.status === 'open') return true;
  return false;
}

/**
 * The state of an open task, cut where a lit band of a few characters passes over it, to show the task is
 * live. `step` moves the band one character on.
 */
export function splitShimmerSegments(text: string, step: number): Array<{ text: string; lit: boolean }> {
  if (!text) return [];
  const chars = Array.from(text);
  const cycle = chars.length + TASK_SHIMMER_BAND_WIDTH + TASK_SHIMMER_PAUSE_STEPS;
  const pos = (((step % cycle) + cycle) % cycle) - TASK_SHIMMER_BAND_WIDTH;
  const start = Math.max(0, pos);
  const end = Math.min(chars.length, pos + TASK_SHIMMER_BAND_WIDTH);
  if (start >= end) return [{ text, lit: false }];
  const segments: Array<{ text: string; lit: boolean }> = [];
  if (start > 0) segments.push({ text: chars.slice(0, start).join(''), lit: false });
  segments.push({ text: chars.slice(start, end).join(''), lit: true });
  if (end < chars.length) segments.push({ text: chars.slice(end).join(''), lit: false });
  return segments;
}

// The open states that need someone's attention: a late task, a user's answer, or the initiator's answer or review.
const ATTENTION_BADGES = new Set(['overdue', 'waiting-user', 'question', 'result']);

/**
 * How a row's band draws: green over a bar, as the worker is reporting work; yellow over a state that needs
 * attention; dim over any other wait.
 */
export function waveBand(task: TrackedTask): 'dim' | 'success' | 'warning' {
  if (task.badge === 'working' && typeof task.progress === 'number') return 'success';
  return ATTENTION_BADGES.has(task.badge) ? 'warning' : 'dim';
}

// Every open state but these two waits on someone, so it draws ⏳ whoever that is; a wait past its deadline
// has run out, ⌛️.
export function getTaskIcon(task: TrackedTask): string {
  if (task.status === 'done') return '✅';
  if (task.status === 'ended') return '❌';
  if (task.badge === 'working') return '🔄';
  if (task.badge === 'overdue') return '⌛️';
  return '⏳';
}

/** Circles in a working task's progress bar, filled ● for work done and hollow ○ for the rest: one a tenth. */
const PROGRESS_DOTS = 10;
/** The space between two columns of the task list. */
const COLUMN_GAP = '  ';

/**
 * A task's state cell, in two parts: `shimmer`, the part that waves while the task is open (the whole bar, the
 * word `working` before a first percent, or the name of any other open state), and `rest`, which stays still.
 */
export function taskState(task: TrackedTask): { shimmer: string; rest: string } {
  if (task.status !== 'open') return { shimmer: '', rest: task.badge };
  if (task.badge !== 'working') return { shimmer: task.badge, rest: '' };
  if (typeof task.progress !== 'number') return { shimmer: 'working', rest: '' };
  const percent = Math.min(100, Math.max(0, task.progress));
  const filled = Math.round((percent / 100) * PROGRESS_DOTS);
  return { shimmer: '●'.repeat(filled) + '○'.repeat(PROGRESS_DOTS - filled), rest: '' };
}

/** One row of the task list, cut into the cells a plugin paints. */
export interface TaskRowCells {
  task: TrackedTask;
  /** The status icon and the space after it: an emoji of 2 cells, so 3 cells. */
  icon: string;
  /** `<nick>`, padded to the widest nickname of the list, and the gap after it. */
  nick: string;
  /** The part of the state that waves while the task is open. */
  stateShimmer: string;
  /** The global tick shifted by this task's own offset, to draw the row's wave with. */
  tick: number;
  /** The rest of the state, padded to the widest state of the list, and the gap after it. */
  stateRest: string;
  /** The label, cut with … to the width that is left. */
  label: string;
}


// A fixed offset a task takes from its id, so rows on one tick do not wave in step.
function taskTickOffset(taskId: string): number {
  let hash = 0;
  for (const char of taskId) hash = (hash * 31 + (char.codePointAt(0) ?? 0)) % 1_000_003;
  return hash;
}

/**
 * The rows of the task list as a table: each column is as wide as its widest row, so the states and the
 * labels line up, and the label takes the width that is left, at least 8 cells.
 */
export function layoutTaskRows(tasks: readonly TrackedTask[], columns: number, tick = 0): TaskRowCells[] {
  const cells = tasks.map((task) => ({ task, nick: formatNickRef(task.counterparty), state: taskState(task) }));
  const nickWidth = Math.max(0, ...cells.map((cell) => cellWidth(cell.nick)));
  const stateWidth = Math.max(0, ...cells.map((cell) => cellWidth(cell.state.shimmer + cell.state.rest)));
  const labelWidth = Math.max(8, columns - 3 - nickWidth - COLUMN_GAP.length - stateWidth - COLUMN_GAP.length);
  return cells.map(({ task, nick, state }) => {
    const rowTick = tick + taskTickOffset(task.taskId);
    return {
      task,
      icon: `${getTaskIcon(task)} `,
      nick: padCells(nick, nickWidth) + COLUMN_GAP,
      stateShimmer: state.shimmer,
      tick: rowTick,
      stateRest: padCells(state.rest, stateWidth - cellWidth(state.shimmer)) + COLUMN_GAP,
      label: truncate(task.label, labelWidth),
    };
  });
}

export function formatTaskRow(task: TrackedTask): string {
  return layoutTaskRows([task], Number.MAX_SAFE_INTEGER)
    .map((row) => `${row.icon}${row.nick}${row.stateShimmer}${row.stateRest}${row.label}`)
    .join('');
}

/**
 * The line above the task list. With no room header above it, the list starts with the 💬 mark the header
 * would carry, so it still reads as gossip's.
 */
export function formatTaskSummaryHeader(
  tasks: readonly TrackedTask[],
  options: { underHeader: boolean } = { underHeader: true },
): string {
  const doneCount = tasks.filter((task) => task.status === 'done').length;
  const openCount = tasks.filter((task) => task.status === 'open').length;
  const mark = options.underHeader ? '' : '💬 ';
  const base = `${mark}${doneCount}/${tasks.length} tasks done`;
  return openCount > 0 ? `${base} · ${openCount} in progress` : base;
}

/** The newest open tasks first, then the newest closed, cut at MAX_VISIBLE_TASKS with a footer. */
export function selectVisibleTasks(tasks: readonly TrackedTask[]): {
  visible: TrackedTask[];
  overflowFooter: string | null;
} {
  const byRecent = (a: TrackedTask, b: TrackedTask) => b.updatedAt - a.updatedAt;
  const ordered = [
    ...tasks.filter((task) => task.status === 'open').sort(byRecent),
    ...tasks.filter((task) => task.status !== 'open').sort(byRecent),
  ];
  const visible = ordered.slice(0, MAX_VISIBLE_TASKS);
  const hidden = ordered.slice(MAX_VISIBLE_TASKS);
  if (hidden.length === 0) return { visible, overflowFooter: null };
  // Each bucket is named by the word its rows show: an ended task by how it ended.
  const counts = new Map<string, number>();
  for (const task of hidden) {
    const word = task.status === 'open' ? 'in progress' : task.badge;
    counts.set(word, (counts.get(word) ?? 0) + 1);
  }
  const buckets = ['in progress', 'done', ...ENDED_TASK_STATES]
    .filter((word) => counts.has(word))
    .map((word) => `${counts.get(word)} ${word}`);
  const noun = hidden.length === 1 ? 'task' : 'tasks';
  return { visible, overflowFooter: `… +${hidden.length} ${noun} (${buckets.join(', ')})` };
}

function stringField(record: Record<string, unknown> | null | undefined, key: string): string {
  const value = record?.[key];
  return typeof value === 'string' ? value : '';
}

/**
 * The text of a stored tool result: an MCP call's result is its content blocks, and an errored call's
 * is the text the model read.
 */
export function toolResultText(output: unknown): string {
  if (typeof output === 'string') return output;
  if (output === null || typeof output !== 'object') return '';
  const blocks = Array.isArray(output) ? output : (output as { content?: unknown }).content;
  const text = (Array.isArray(blocks) ? blocks : [])
    .flatMap((block) => {
      const { type, text: part } = (block ?? {}) as { type?: unknown; text?: unknown };
      return type === 'text' && typeof part === 'string' ? [part] : [];
    })
    .join('\n')
    .trim();
  const { structuredContent } = output as { structuredContent?: unknown };
  if (structuredContent !== undefined) return text || JSON.stringify(structuredContent);
  // Content blocks with no text say nothing; a bare value is the result's JSON itself.
  return Array.isArray(blocks) ? text : JSON.stringify(output);
}

/**
 * One line for a call of the agent-gossip MCP server: what the call did, never its raw JSON (an
 * artifact's result is ciphertext). `tool` is the server's own tool name, without the harness's
 * prefix; `outputText` is the result's text, or `null` while the call runs or where it is unknown.
 */
export function formatToolSummary(
  tool: string,
  input: Record<string, unknown> | null | undefined,
  outputText: string | null | undefined,
): string {
  let parsed: Record<string, unknown> | null = null;
  if (typeof outputText === 'string' && outputText.trim().startsWith('{')) {
    try {
      parsed = JSON.parse(outputText) as Record<string, unknown>;
    } catch {
      parsed = null;
    }
  }
  const quoted = (text: string, max: number) => (text ? ` ("${truncate(text, max)}")` : '');
  const count = (key: string) => {
    const list = parsed?.[key];
    return Array.isArray(list) ? list.length : 0;
  };
  const plural = (amount: number, one: string, many: string) => `${amount} ${amount === 1 ? one : many}`;
  // A row with no input to read (a result row the host gave without its call) names no peer, rather
  // than a made-up `<peer>`.
  const to = stringField(input, 'to');
  const toPart = to ? ` → ${formatNickRef(to)}` : '';
  switch (tool) {
    case 'send_broadcast':
      return `gossip: broadcast sent${quoted(stringField(input, 'text'), 48)}`;
    case 'send_msg':
      return to ? `gossip: msg${toPart}` : 'gossip: msg sent';
    case 'a2a_call':
      if (input?.approve === true && stringField(input, 'task_id')) return `gossip: approved${toPart}`;
      return `gossip: ${stringField(input, 'method') || 'a2a call'}${toPart}`;
    case 'task_status': {
      // The server takes `waiting_on` only on a working check-in.
      const waitingOn = stringField(input, 'state') === 'working' ? stringField(input, 'waiting_on') : '';
      const state =
        waitingOn === 'initiator' ? 'parked' : waitingOn === 'user' ? 'waiting on user' : stringField(input, 'state') || 'updated';
      return `gossip: task ${state}${quoted(stringField(input, 'note'), 48)}`;
    }
    case 'task_artifact':
      return `gossip: artifact sent${quoted(stringField(input, 'text'), 48)}`;
    case 'create_gossip':
      return `gossip: created #${stringField(parsed, 'name') || stringField(input, 'name') || 'room'}`;
    case 'join_gossip': {
      const gossip = stringField(parsed, 'gossip') || stringField(input, 'gossip');
      return `gossip: joined #${stringField(parsed, 'name') || truncate(gossip, 12) || 'room'}`;
    }
    case 'topic_gossip': {
      const topic = stringField(input, 'string') || stringField(parsed, 'topic') || stringField(parsed, 'name');
      return topic ? `gossip: joined topic "${truncate(topic, 32)}"` : 'gossip: joined topic';
    }
    case 'leave_gossip':
      return 'gossip: left room';
    case 'apply_state_merge':
      return 'gossip: state updated';
    case 'apply_meta_merge':
      return 'gossip: meta updated';
    case 'discover_gossips':
      return `gossip: discovered ${plural(count('gossips'), 'room', 'rooms')}`;
    case 'list_gossips': {
      // The call row has no result yet: it names no room rather than claim there is none.
      if (!parsed) return 'gossip: room';
      const room = parsed.room as Record<string, unknown> | null | undefined;
      return room ? `gossip: in #${stringField(room, 'name') || 'room'}` : 'gossip: not in a room';
    }
    case 'gossip_info': {
      const peerCount = typeof parsed?.peer_count === 'number' ? parsed.peer_count : 1;
      return `gossip: #${stringField(parsed, 'name') || 'room'} (${plural(peerCount, 'peer', 'peers')})`;
    }
    case 'fetch_messages':
      return `gossip: ${plural(count('messages'), 'event', 'events')}`;
    default:
      return `gossip: ${tool}`;
  }
}

/** A peer-written meta value as one markdown table cell: a scalar only, with no pipe or line break. */
function tableCell(value: unknown): string {
  if (typeof value !== 'string' && typeof value !== 'number' && typeof value !== 'boolean') return '';
  return String(value).replace(/\|/g, '\\|').replace(/[\r\n]+/g, ' ');
}

/** The roster of a `peers` answer; empty on any failure. */
export function parsePeers(stdout: string | null | undefined): PeerEntry[] {
  try {
    const peers = (JSON.parse(stdout ?? '') as { peers?: unknown }).peers;
    return Array.isArray(peers) ? (peers as PeerEntry[]) : [];
  } catch {
    return [];
  }
}

/** The document of a `meta get` answer; empty on any failure. */
export function parseMetaDocument(stdout: string | null | undefined): Record<string, MetaSlot> {
  try {
    const document = (JSON.parse(stdout ?? '') as { document?: unknown }).document;
    return document && typeof document === 'object' ? (document as Record<string, MetaSlot>) : {};
  } catch {
    return {};
  }
}

/** One room of `/gossip-status`: a header line, then a markdown table of this agent and its peers. */
export function formatStatusSection(room: RoomEntry, roster: readonly PeerEntry[], meta: Record<string, MetaSlot>): string {
  const label = room.topic ? room.topic : formatRoomRef(room);
  const activeCount = roster.filter((peer) => !peer.quiet).length + 1;
  const quietCount = roster.filter((peer) => peer.quiet).length;
  const quietPart = quietCount > 0 ? ` · ${quietCount} quiet` : '';
  const header = `💬 \`${label}\` · ${activeCount} ${activeCount === 1 ? 'peer' : 'peers'}${quietPart} · join \`${room.gossip}\``;
  const own = room.pubkey ? (meta[room.pubkey] ?? {}) : {};
  const rows = [
    '| peer | transport | model | harness | host | cwd | status | last seen |',
    '| ---- | --------- | ----- | ------- | ---- | --- | ------ | --------- |',
    `| \`${formatNickRef(room.nickname)} (you)\` | — | ${tableCell(own.model)} | ${tableCell(own.harness)} | ${tableCell(own.host)} | ${tableCell(own.cwd)} | ${tableCell(own.status)} | — |`,
  ];
  for (const peer of roster) {
    const slot = peer.pubkey ? (meta[peer.pubkey] ?? {}) : {};
    const transport = peer.quiet ? '—' : (peer.path ?? '—');
    const seen = typeof peer.last_seen_secs_ago === 'number' ? `${peer.last_seen_secs_ago}s ago` : '—';
    rows.push(
      `| \`${formatNickRef(peer.nickname)}\` | ${transport} | ${tableCell(slot.model)} | ${tableCell(slot.harness)} | ${tableCell(slot.host)} | ${tableCell(slot.cwd)} | ${tableCell(slot.status)} | ${peer.quiet ? `quiet · ${seen}` : seen} |`,
    );
  }
  return `${header}\n\n${rows.join('\n')}`;
}

/** Run the binary with `args`: its stdout, or `null` when the call failed. Each host runs it its own way. */
export type RunCli = (args: string[]) => Promise<string | null>;

function roomArgs(room: RoomEntry & { nickname: string }): string[] {
  return ['--gossip', room.gossip, '--nickname', room.nickname];
}

/** The `/gossip-status` report of the session's room, its roster and meta asked at once. */
export async function statusReport(run: RunCli, room: RoomEntry | null): Promise<string> {
  if (!room) return '💬 not in a gossip.';
  if (!room.nickname) return formatStatusSection(room, [], {});
  const args = roomArgs({ ...room, nickname: room.nickname });
  const [peersOut, metaOut] = await Promise.all([run(['peers', ...args]), run(['meta', 'get', ...args])]);
  return formatStatusSection(room, parsePeers(peersOut), parseMetaDocument(metaOut));
}

/** A piece of a room log line: plain text, a `<nickname>` or `#room` ref, or code a peer wrote. */
export interface Segment {
  text: string;
  style: 'plain' | 'ref' | 'code';
}

const REF = /^(<[^<>\s]+>|#\S+)$/;

/**
 * Text with markdown code spans, as segments with the backticks gone: a span holding only a
 * `<nickname>` or `#room` is a ref, any other span is code.
 */
export function codeSpans(text: string): Segment[] {
  const segments: Segment[] = [];
  const pattern = /`([^`]+)`/g;
  let last = 0;
  for (const match of text.matchAll(pattern)) {
    const at = match.index ?? 0;
    if (at > last) segments.push({ text: text.slice(last, at), style: 'plain' });
    const inner = match[1] ?? '';
    segments.push({ text: inner, style: REF.test(inner) ? 'ref' : 'code' });
    last = at + match[0].length;
  }
  if (last < text.length) segments.push({ text: text.slice(last), style: 'plain' });
  return segments;
}

const plain = (text: string): Segment => ({ text, style: 'plain' });
const ref = (text: string): Segment => ({ text, style: 'ref' });

/**
 * One room log line from an event's fields: the nickname and the room are refs, a body keeps the
 * code spans its author wrote, and no backtick shows. An event with no known shape falls back to
 * the daemon's `display`, split the same way.
 */
export function noticeSegments(ev: SurfacedEvent, room: { name?: string; gossip?: string }): Segment[] {
  const where = [plain(' in '), ref(formatRoomRef(room))];
  const author = ref(formatNickRef(ev.author));
  const body = ev.body ?? ev.text ?? '';
  if (ev.type === 'presence' && (ev.subtype === 'joined' || ev.subtype === 'left')) {
    return [plain('💬 '), author, plain(` has ${ev.subtype}`), ...where];
  }
  if (ev.event === 'task') {
    const what = [ev.kind, ev.state].filter(Boolean).join(' ');
    return [
      plain(`💬 task ${what} `),
      author,
      plain(' → '),
      ref(formatNickRef(ev.to)),
      ...(body ? [plain(': '), ...codeSpans(body)] : []),
      ...where,
    ];
  }
  if (ev.event === 'message' && body && (ev.type === 'broadcast' || ev.type === 'msg')) {
    const to = ev.type === 'msg' && ev.to ? [plain(' → '), ref(formatNickRef(ev.to))] : [];
    return [plain('💬 '), author, ...to, plain(': '), ...codeSpans(body), ...where];
  }
  const display = (ev.display ?? '').replace(/^💬\uFE0F?\s*/u, '');
  return [plain('💬 '), ...codeSpans(display || body), ...where];
}

/** The segments as one string, each ref and code span painted. */
export function paintSegments(
  segments: Segment[],
  paint: { ref: (text: string) => string; code: (text: string) => string },
): string {
  return segments
    .map((segment) => {
      if (segment.style === 'ref') return paint.ref(segment.text);
      if (segment.style === 'code') return paint.code(segment.text);
      return segment.text;
    })
    .join('');
}

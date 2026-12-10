import type { EngineInterface, On } from 'claude-code';

const ROOM_SYNC_INTERVAL_MS = 3000;
const TASK_SHIMMER_INTERVAL_MS = 130;
const TASK_SHIMMER_BAND_WIDTH = 4;
const TASK_SHIMMER_PAUSE_STEPS = 12;
const CLI_TIMEOUT_MS = 8000;
const LONG_POLL_MAX_SECS = 55;
const LONG_POLL_TIMEOUT_MS = 70000;
const LONG_POLL_RETRY_DELAY_MS = 1000;
const GOSSIP_TOOL_PREFIXES = [
  'mcp__plugin_gossip_mcp__',
  'mcp__plugin_gossip_agent-gossip__',
  'mcp__agent-gossip__',
  'mcp__gossip__',
  'agent-gossip:',
  'gossip:',
] as const;
const MAX_TRACKED_CURSORS = 64;
const MAX_WATCHERS = 64;
const MAX_TRACKED_TASKS = 64;
const MAX_VISIBLE_TASKS = 5;
export const COMPLETED_TASKS_HIDE_MS = 2 * 60 * 1000;
// The theme key Claude Code draws inline code in, so a room or nickname above the prompt
// has the same color as the one the model prints in its reply.
const INLINE_CODE_COLOR = 'permission';

export interface RoomEntry {
  gossip: string;
  name?: string;
  nickname?: string;
  pubkey?: string;
  topic?: string;
  peer_count?: number;
  peers?: number;
  pid?: number;
  password?: boolean;
}

/** A room of `agent-gossip session`, with the wall-clock start of its daemon in milliseconds since the epoch. */
export interface SessionRoom extends RoomEntry {
  started_at_ms: number;
}

export interface PeerEntry {
  nickname: string;
  pubkey?: string;
  path?: string | null;
  last_seen_secs_ago?: number | null;
  quiet?: boolean;
}

export interface SurfacedEvent {
  seq?: number;
  event?: string;
  type?: string;
  gossip?: string;
  author?: string;
  to?: string;
  task_id?: string;
  kind?: string;
  state?: string;
  label?: string;
  waiting_user?: boolean;
  progress?: number | null;
  self?: boolean;
  is_self?: boolean;
  display?: string;
  body?: string;
  text?: string;
  is_visible?: boolean;
  visible?: boolean;
  reason?: string;
  peer?: string;
  nickname?: string;
  lost?: number;
  missed_before?: number;
  lost_to_bytes?: number;
  lost_bytes?: number;
}

export interface TrackedTask {
  taskId: string;
  gossip: string;
  counterparty: string;
  label: string;
  badge: string;
  status: 'open' | 'done' | 'dropped';
  progress?: number;
  updatedAt: number;
}

interface CliResult {
  ok: boolean;
  stdout?: string;
  error?: string;
}

interface RuntimeState {
  rooms: SessionRoom[];
  lastFingerprint: string;
  stopPolling: (() => void) | null;
  stopShimmer: (() => void) | null;
  shimmerStep: number;
  sessionAlive: boolean;
  lastSeqByGossip: Map<string, number>;
  /** The token of the watcher that owns each daemon key: a watcher whose token was replaced or removed stops. */
  activeWatchers: Map<string, symbol>;
  tasks: Map<string, TrackedTask>;
  allTasksClosedAt: number | null;
  tasksAutoHidden: boolean;
  /** `AGENT_GOSSIP_HIDE_HEADER`: a statusline that already shows the room makes the header a duplicate. */
  hideHeader: boolean;
  /** What the header shows. A refresh replaces it whole, so the header never pairs one room with another room's role. */
  header: HeaderSnapshot;
  refreshing: Promise<void> | null;
  /** The time of session start, in `$.clock.now()` milliseconds: a daemon that started before it holds old events to skip. */
  sessionStartedAt: number;
}

interface HeaderSnapshot {
  rooms: RoomEntry[];
  /** This agent's role in a graph, from the meta of the first room. */
  graph: GraphRole | null;
}

/** This agent's place in an agent-graph: its node, and the name of the graph instance. */
export interface GraphRole {
  node: string;
  instance?: string;
}

const runtime: RuntimeState = {
  rooms: [],
  lastFingerprint: '',
  stopPolling: null,
  stopShimmer: null,
  shimmerStep: 0,
  sessionAlive: false,
  lastSeqByGossip: new Map(),
  activeWatchers: new Map(),
  tasks: new Map(),
  allTasksClosedAt: null,
  tasksAutoHidden: false,
  hideHeader: false,
  header: { rooms: [], graph: null },
  refreshing: null,
  // No watcher starts before `session.start` sets the real value.
  sessionStartedAt: 0,
};

async function runCli(
  $: EngineInterface,
  args: string[],
  timeoutMs = CLI_TIMEOUT_MS,
): Promise<CliResult> {
  try {
    const res = await $.process.run(['agent-gossip', ...args], { timeoutMs });
    const stdout = res && typeof res.stdout === 'string' ? res.stdout : '';
    const stderr = res && typeof res.stderr === 'string' ? res.stderr : '';
    const exitCode = res && typeof res.exitCode === 'number' ? res.exitCode : 0;
    if (exitCode !== 0) {
      return {
        ok: false,
        stdout: stdout.trim(),
        error: stderr.trim() || stdout.trim() || `agent-gossip exited with code ${exitCode}`,
      };
    }
    return { ok: true, stdout: stdout.trim() };
  } catch (error: unknown) {
    const errObj = error as { stderr?: unknown; message?: unknown } | null;
    const stderr = errObj && errObj.stderr ? String(errObj.stderr).trim() : '';
    const message = errObj && typeof errObj.message === 'string' ? errObj.message : '';
    return {
      ok: false,
      error: stderr || message || String(error),
    };
  }
}

function setRoomCursor(gossip: string, seq: number): void {
  if (!runtime.lastSeqByGossip.has(gossip) && runtime.lastSeqByGossip.size >= MAX_TRACKED_CURSORS) {
    const oldest = runtime.lastSeqByGossip.keys().next().value;
    if (oldest !== undefined) {
      runtime.lastSeqByGossip.delete(oldest);
    }
  }
  runtime.lastSeqByGossip.set(gossip, seq);
}

const PASSIVE_EVENTS = new Set([
  'presence',
  'ping_report',
  'peer_timeout',
  'peer_return',
  'task_overdue',
  'events_lost',
]);

// The daemon hides these from a printed poll, but each one asks the agent to act on a task.
const HIDDEN_WAKING_EVENTS = new Set(['task_timeout', 'checkin_due', 'task_gap']);

const ENDED_TASK_STATES = new Set(['completed', 'failed', 'rejected', 'canceled']);

export function splitInboundEvents(
  events: SurfacedEvent[],
  ownNickname: string | undefined,
): { passive: SurfacedEvent[]; waking: SurfacedEvent[] } {
  const passive: SurfacedEvent[] = [];
  const waking: SurfacedEvent[] = [];
  for (const ev of events) {
    const isSelf =
      ev.self === true || ev.is_self === true || (Boolean(ownNickname) && ev.author === ownNickname);
    if (isSelf) continue;
    if (ev.event === 'task') {
      if (
        ev.kind === 'message' ||
        ev.state === 'input-required' ||
        ENDED_TASK_STATES.has(ev.state ?? '')
      ) {
        waking.push(ev);
      }
      continue;
    }
    if (ev.event && HIDDEN_WAKING_EVENTS.has(ev.event)) {
      waking.push(ev);
      continue;
    }
    if (ev.is_visible === false || ev.visible === false) continue;
    const isPassive =
      ev.type === 'presence' || (Boolean(ev.event) && PASSIVE_EVENTS.has(ev.event!));
    if (isPassive) {
      if (ev.display || ev.body || ev.text) {
        passive.push(ev);
      }
      continue;
    }
    if (ev.event === 'message' || ev.event === 'nickname_held') {
      if (ev.display || ev.body || ev.text) {
        waking.push(ev);
      }
      continue;
    }
  }
  return { passive, waking };
}

export function filterPushableEvents(
  events: SurfacedEvent[],
  ownNickname: string | undefined,
): SurfacedEvent[] {
  return splitInboundEvents(events, ownNickname).waking;
}

function formatRoomRef(room: { name?: string; gossip?: string }, maxLen = 12): string {
  return `#${room.name || truncate(room.gossip || '', maxLen)}`;
}

function formatNickRef(nickname: string | undefined): string {
  return `<${nickname || 'peer'}>`;
}

let taskUpdateSeq = 0;

export function trackTaskEvent(
  tasks: Map<string, TrackedTask>,
  ev: SurfacedEvent,
  gossip: string,
  ownNickname: string | undefined,
): boolean {
  const taskId = ev.task_id;
  if (!taskId) return false;
  if (
    ev.event !== 'task' &&
    ev.event !== 'task_progress' &&
    ev.event !== 'task_timeout' &&
    ev.event !== 'task_overdue'
  ) {
    return false;
  }

  const existing = tasks.get(taskId);
  const isSelf =
    ev.self === true || ev.is_self === true || (Boolean(ownNickname) && ev.author === ownNickname);
  const counterparty = isSelf
    ? ev.to || existing?.counterparty || 'peer'
    : ev.author || existing?.counterparty || 'peer';
  const rawLabel = (ev.label || existing?.label || ev.body || ev.text || taskId)
    .replace(/\s+/g, ' ')
    .trim();
  const label = rawLabel.length > 512 ? rawLabel.slice(0, 512) : rawLabel;

  let badge = existing?.badge ?? 'waiting';
  let status: 'open' | 'done' | 'dropped' = existing?.status ?? 'open';

  if (ev.event === 'task_timeout') {
    badge = 'dropped';
    status = 'dropped';
  } else if (ev.event === 'task_overdue') {
    badge = ev.waiting_user ? 'waiting-user' : 'overdue';
    status = 'open';
  } else if (ev.event === 'task_progress') {
    badge = existing?.badge ?? 'working';
    status = 'open';
  } else if (ev.state === 'completed') {
    badge = 'done';
    status = 'done';
  } else if (ev.state === 'failed' || ev.state === 'canceled' || ev.state === 'rejected') {
    badge = 'dropped';
    status = 'dropped';
  } else if (ev.state === 'input-required') {
    if (ev.kind === 'artifact-update') {
      badge = isSelf ? 'sent' : 'result';
    } else if (ev.kind === 'status-update') {
      badge = isSelf ? 'asked' : 'question';
    }
    status = 'open';
  } else if (ev.state === 'working') {
    badge = ev.waiting_user ? 'waiting-user' : 'working';
    status = 'open';
  } else if (ev.kind === 'message') {
    badge = isSelf ? (existing ? existing.badge : 'waiting') : 'working';
    status = 'open';
  }

  const progress =
    typeof ev.progress === 'number'
      ? Math.max(0, Math.min(100, Math.round(ev.progress)))
      : existing?.progress;

  if (!tasks.has(taskId) && tasks.size >= MAX_TRACKED_TASKS) {
    const oldest = tasks.keys().next().value;
    if (oldest !== undefined) {
      tasks.delete(oldest);
    }
  }
  taskUpdateSeq += 1;
  tasks.set(taskId, {
    taskId,
    gossip,
    counterparty,
    label,
    badge,
    status,
    progress,
    updatedAt: taskUpdateSeq,
  });
  return true;
}

export function isWorkingTask(task: TrackedTask): boolean {
  return task.status === 'open' && task.badge === 'working';
}

export function shouldHideCompletedTasks(
  tasks: TrackedTask[],
  allTasksClosedAt: number | null,
  now: number,
): boolean {
  if (tasks.length === 0 || allTasksClosedAt === null) return false;
  if (tasks.some((task) => task.status === 'open')) return false;
  return now - allTasksClosedAt >= COMPLETED_TASKS_HIDE_MS;
}

export interface TaskBoard {
  tasks: Map<string, TrackedTask>;
  allTasksClosedAt: number | null;
  tasksAutoHidden: boolean;
}

function syncTasksClosedTimestamp(board: TaskBoard = runtime, now = Date.now()): void {
  const allTasks = Array.from(board.tasks.values());
  if (allTasks.length === 0 || allTasks.some((task) => task.status === 'open')) {
    board.allTasksClosedAt = null;
    board.tasksAutoHidden = false;
    return;
  }
  if (board.allTasksClosedAt === null) {
    board.allTasksClosedAt = now;
    board.tasksAutoHidden = false;
  }
}

/**
 * Track a batch of events on the board, and answer whether a task changed. The closure time follows each
 * event in order: a task that opens and closes in one batch must restart the hide timer, as it does
 * when its events come in separate batches.
 */
export function applyTaskEvents(
  board: TaskBoard,
  events: SurfacedEvent[],
  gossip: string,
  nickname: string,
  now = Date.now(),
): boolean {
  let taskChanged = false;
  for (const ev of events) {
    if (trackTaskEvent(board.tasks, ev, gossip, nickname)) {
      syncTasksClosedTimestamp(board, now);
      taskChanged = true;
    }
  }
  return taskChanged;
}

function toStopFn(handle: unknown): (() => void) | null {
  if (typeof handle === 'function') {
    return handle as () => void;
  }
  if (
    handle &&
    typeof handle === 'object' &&
    typeof (handle as { cancel?: unknown }).cancel === 'function'
  ) {
    return () => {
      (handle as { cancel: () => void }).cancel();
    };
  }
  return null;
}

export function splitShimmerSegments(
  text: string,
  step: number,
): Array<{ text: string; dim: boolean }> {
  if (!text) return [];
  const chars = Array.from(text);
  const cycle = chars.length + TASK_SHIMMER_BAND_WIDTH + TASK_SHIMMER_PAUSE_STEPS;
  const pos = (((step % cycle) + cycle) % cycle) - TASK_SHIMMER_BAND_WIDTH;
  const start = Math.max(0, pos);
  const end = Math.min(chars.length, pos + TASK_SHIMMER_BAND_WIDTH);
  if (start >= end) {
    return [{ text, dim: false }];
  }
  const segments: Array<{ text: string; dim: boolean }> = [];
  if (start > 0) {
    segments.push({ text: chars.slice(0, start).join(''), dim: false });
  }
  segments.push({ text: chars.slice(start, end).join(''), dim: true });
  if (end < chars.length) {
    segments.push({ text: chars.slice(end).join(''), dim: false });
  }
  return segments;
}

function hasWorkingTasks(): boolean {
  for (const task of runtime.tasks.values()) {
    if (isWorkingTask(task)) return true;
  }
  return false;
}

function syncTaskShimmer($: EngineInterface): void {
  const shouldShimmer = runtime.sessionAlive && hasWorkingTasks();
  if (shouldShimmer && !runtime.stopShimmer) {
    const stop = $.clock.every(TASK_SHIMMER_INTERVAL_MS, () => {
      if (!runtime.sessionAlive || !hasWorkingTasks()) {
        if (runtime.stopShimmer) {
          runtime.stopShimmer();
          runtime.stopShimmer = null;
        }
        runtime.shimmerStep = 0;
        return;
      }
      runtime.shimmerStep += 1;
      void $.ui.invalidate('ui.render');
    });
    runtime.stopShimmer = toStopFn(stop);
  } else if (!shouldShimmer && runtime.stopShimmer) {
    runtime.stopShimmer();
    runtime.stopShimmer = null;
    runtime.shimmerStep = 0;
  }
}

export function formatTaskMiddle(task: TrackedTask): string {
  if (task.status !== 'open') {
    return ' · ';
  }
  const progress =
    task.badge === 'working' && typeof task.progress === 'number' ? ` ${task.progress}%` : '';
  return ` · ${task.badge}${progress} · `;
}

export function getTaskIcon(task: TrackedTask): string {
  if (task.status === 'done') return '✅';
  if (task.status === 'dropped') return '❌';
  if (task.badge === 'working') return '🔄';
  if (
    task.badge === 'waiting' ||
    task.badge === 'sent' ||
    task.badge === 'asked' ||
    task.badge === 'waiting-user'
  ) {
    return '⏳';
  }
  return '⬜';
}

export function formatTaskRow(task: TrackedTask): string {
  return `${getTaskIcon(task)} ${formatNickRef(task.counterparty)}${formatTaskMiddle(task)}${task.label}`;
}

export function formatTaskSummaryHeader(tasks: TrackedTask[]): string {
  const total = tasks.length;
  const doneCount = tasks.filter((task) => task.status === 'done').length;
  const openCount = tasks.filter((task) => task.status === 'open').length;
  const base = `${doneCount}/${total} tasks done`;
  return openCount > 0 ? `${base} · ${openCount} in progress` : base;
}

export function selectVisibleTasks(tasks: TrackedTask[]): {
  visible: TrackedTask[];
  overflowFooter: string | null;
} {
  const openTasks = tasks
    .filter((task) => task.status === 'open')
    .sort((a, b) => b.updatedAt - a.updatedAt);
  const closedTasks = tasks
    .filter((task) => task.status !== 'open')
    .sort((a, b) => b.updatedAt - a.updatedAt);
  const ordered = [...openTasks, ...closedTasks];
  const visible = ordered.slice(0, MAX_VISIBLE_TASKS);
  const hidden = ordered.slice(MAX_VISIBLE_TASKS);
  if (hidden.length === 0) {
    return { visible, overflowFooter: null };
  }
  const hiddenOpen = hidden.filter((task) => task.status === 'open').length;
  const hiddenDone = hidden.filter((task) => task.status === 'done').length;
  const hiddenDropped = hidden.filter((task) => task.status === 'dropped').length;
  const buckets: string[] = [];
  if (hiddenOpen > 0) buckets.push(`${hiddenOpen} in progress`);
  if (hiddenDone > 0) buckets.push(`${hiddenDone} done`);
  if (hiddenDropped > 0) buckets.push(`${hiddenDropped} dropped`);
  const detail = buckets.length > 0 ? ` (${buckets.join(', ')})` : '';
  return {
    visible,
    overflowFooter: `… +${hidden.length} ${hidden.length === 1 ? 'task' : 'tasks'}${detail}`,
  };
}

export function formatEventLine(ev: SurfacedEvent): string {
  if (ev.display) return ev.display;
  const who = ev.author ? `${formatNickRef(ev.author)}: ` : '';
  return `💬 ${who}${ev.body ?? ev.text ?? ''}`;
}

export function formatPushPrompt(room: RoomEntry, events: SurfacedEvent[]): string {
  const lines: string[] = [];
  for (const ev of events) {
    if (ev.event === 'task') {
      const from = formatNickRef(ev.author);
      const taskId = ev.task_id ?? '';
      const body = ev.body ?? ev.text ?? '';
      if (ev.kind === 'message') {
        lines.push(`💬 task from ${from} in ${formatRoomRef(room)} (task_id=${taskId}): ${body}`);
      } else if (ev.state === 'input-required' && ev.kind === 'artifact-update') {
        lines.push(
          `💬 task result from ${from} in ${formatRoomRef(room)} (task_id=${taskId}): ${body}`,
        );
      } else if (ev.state === 'input-required' && ev.kind === 'status-update') {
        lines.push(
          `💬 task question from ${from} in ${formatRoomRef(room)} (task_id=${taskId}): ${body}`,
        );
      } else if (ENDED_TASK_STATES.has(ev.state ?? '')) {
        lines.push(
          `💬 task ${ev.state} from ${from} in ${formatRoomRef(room)} (task_id=${taskId}): ${body}`,
        );
      }
      continue;
    }
    if (ev.event === 'task_timeout') {
      lines.push(
        `💬 task timeout in ${formatRoomRef(room)} (task_id=${ev.task_id ?? ''}): ${ev.reason ?? 'unknown'}`,
      );
      continue;
    }
    if (ev.event === 'checkin_due' || ev.event === 'task_gap') {
      const state = ev.state ? `, state=${ev.state}` : '';
      const text = ev.text ? `: ${ev.text}` : '';
      lines.push(
        `${formatEventLine(ev)} in ${formatRoomRef(room)} (task_id=${ev.task_id ?? ''}${state})${text}`,
      );
      continue;
    }
    lines.push(formatEventLine(ev));
  }
  return lines.join('\n');
}

/** The events of a poll answer, or `null` when the answer is not a JSON array. */
function parseEventArray(stdout: string | undefined): SurfacedEvent[] | null {
  if (!stdout) return null;
  try {
    const raw = JSON.parse(stdout) as unknown;
    return Array.isArray(raw) ? (raw as SurfacedEvent[]) : null;
  } catch {
    return null;
  }
}

/**
 * The line that reports a `gap` marker: the cursor aged out of the daemon's ring, so the events below
 * `missed_before` are gone. The marker has no seq: it is a statement about missing events, not one of them.
 */
function formatGapLine(room: { name?: string; gossip?: string }, gap: SurfacedEvent): string {
  const bytes =
    typeof gap.lost_to_bytes === 'number' && typeof gap.lost_bytes === 'number'
      ? ` (${gap.lost_to_bytes} events, ${gap.lost_bytes} bytes, dropped for the size cap)`
      : '';
  return `💬️ ${formatRoomRef(room)}: the events before seq ${gap.missed_before ?? '?'} were lost${bytes}`;
}

function maxSeqOf(events: SurfacedEvent[], floor: number): number {
  let maxSeq = floor;
  for (const ev of events) {
    if (typeof ev.seq === 'number' && ev.seq > maxSeq) {
      maxSeq = ev.seq;
    }
  }
  return maxSeq;
}

function daemonWatcherKey(room: { gossip: string; nickname?: string; pid?: number }): string {
  return `${room.gossip}:${room.nickname ?? ''}:${room.pid ?? ''}`;
}

async function watchRoom(
  $: EngineInterface,
  key: string,
  gossip: string,
  nickname: string,
  seedHistoryOnly: boolean,
): Promise<void> {
  const token = Symbol(key);
  runtime.activeWatchers.set(key, token);
  // Each await can outlive the room: a refresh can remove it, or start a successor under the same key.
  const owns = () => runtime.sessionAlive && runtime.activeWatchers.get(key) === token;
  let lastLoggedPassiveSeq = 0;
  // A dropped prompt keeps the cursor, so the next poll answers the same gap marker again.
  let lastGapLine = '';
  try {
    if (seedHistoryOnly && !runtime.lastSeqByGossip.has(key)) {
      // A daemon that started before this session holds events that the agent saw or does not need
      // pushed: so they seed the cursor, and the seed repeats until the daemon gives a snapshot. A
      // daemon that started later is not seeded: it keeps no event from before it joined, so all it
      // holds is new, and a seed would swallow a brief sent in the first seconds.
      let snapshot: SurfacedEvent[] | null = null;
      while (snapshot === null) {
        const seed = await runCli($, [
          'poll',
          '--gossip',
          gossip,
          '--nickname',
          nickname,
          '--after',
          '0',
        ]);
        if (!owns()) return;
        snapshot = seed.ok ? parseEventArray(seed.stdout) : null;
        if (snapshot === null) {
          await $.clock.sleep(LONG_POLL_RETRY_DELAY_MS);
          if (!owns()) return;
        }
      }
      const maxSeq = maxSeqOf(snapshot, 0);
      const taskChanged = applyTaskEvents(runtime, snapshot, gossip, nickname);
      setRoomCursor(key, maxSeq);
      lastLoggedPassiveSeq = maxSeq;
      if (taskChanged) {
        syncTaskShimmer($);
        await $.ui.invalidate('ui.render');
        if (!owns()) return;
      }
    }
    while (owns()) {
      const cursor = runtime.lastSeqByGossip.get(key) ?? 0;
      const res = await runCli(
        $,
        [
          'poll',
          '--gossip',
          gossip,
          '--nickname',
          nickname,
          '--long',
          '--after',
          String(cursor),
          '--max-secs',
          String(LONG_POLL_MAX_SECS),
        ],
        LONG_POLL_TIMEOUT_MS,
      );
      if (!owns()) break;
      // An error object, such as a mesh that ended, is not an event array: wait as for a failed poll.
      const answer = res.ok ? parseEventArray(res.stdout) : null;
      if (answer === null) {
        await $.clock.sleep(LONG_POLL_RETRY_DELAY_MS);
        continue;
      }
      const gap = answer[0]?.event === 'gap' ? answer[0] : null;
      const parsed = gap ? answer.slice(1) : answer;
      const room =
        runtime.rooms.find((item) => item.gossip === gossip && item.nickname === nickname) ?? {
          gossip,
          nickname,
        };
      const gapLine = gap ? formatGapLine(room, gap) : '';
      if (gapLine && gapLine !== lastGapLine) {
        await logLine($, gapLine);
        if (!owns()) break;
        lastGapLine = gapLine;
      }
      if (parsed.length === 0) continue;

      const maxSeq = maxSeqOf(parsed, cursor);
      if (applyTaskEvents(runtime, parsed, gossip, nickname)) {
        syncTaskShimmer($);
        await $.ui.invalidate('ui.render');
        if (!owns()) break;
      }

      const { passive, waking } = splitInboundEvents(parsed, nickname);
      for (const ev of passive) {
        if (typeof ev.seq === 'number' && ev.seq <= lastLoggedPassiveSeq) continue;
        await logLine($, formatEventLine(ev));
        if (!owns()) return;
        if (typeof ev.seq === 'number' && ev.seq > lastLoggedPassiveSeq) {
          lastLoggedPassiveSeq = ev.seq;
        }
      }
      if (waking.length === 0) {
        setRoomCursor(key, maxSeq);
        continue;
      }

      await $.ui.invalidate('ui.render');
      if (!owns()) break;
      // The cursor moves only when the prompt entered: a dropped or failed submit keeps the batch
      // pending, and the next poll answers it again.
      let entered = false;
      try {
        const result = await $.prompt.submit({
          text: formatPushPrompt(room, waking),
        });
        entered = result.drop === undefined;
      } catch {
        entered = false;
      }
      if (!owns()) break;
      if (entered) {
        setRoomCursor(key, maxSeq);
      } else {
        await $.clock.sleep(LONG_POLL_RETRY_DELAY_MS);
      }
    }
  } finally {
    if (runtime.activeWatchers.get(key) === token) {
      runtime.activeWatchers.delete(key);
    }
  }
}

/** Write a line to the log and to the transcript, without waking Claude. */
async function logLine($: EngineInterface, line: string): Promise<void> {
  await $.ui.log(line);
  await $.session.append({
    message: { type: 'system', content: [{ type: 'text', text: line }] },
  });
}

/**
 * Whether the daemon of a room started before this session, so its events are old. A record with no start
 * time compares as false: the room is not seeded, and a brief in it still wakes Claude.
 */
function startedBeforeSession(room: SessionRoom): boolean {
  return room.started_at_ms < runtime.sessionStartedAt;
}

function syncRoomWatchers($: EngineInterface): void {
  const activeGossips = new Set(runtime.rooms.map((room) => room.gossip));
  const activeKeys = new Set(
    runtime.rooms
      .filter((room) => Boolean(room.gossip && room.nickname))
      .map((room) => daemonWatcherKey(room)),
  );
  for (const key of Array.from(runtime.activeWatchers.keys())) {
    if (!activeKeys.has(key)) {
      runtime.activeWatchers.delete(key);
    }
  }
  for (const key of Array.from(runtime.lastSeqByGossip.keys())) {
    if (!activeKeys.has(key)) {
      runtime.lastSeqByGossip.delete(key);
    }
  }
  for (const [taskId, task] of Array.from(runtime.tasks.entries())) {
    if (!activeGossips.has(task.gossip)) {
      runtime.tasks.delete(taskId);
    }
  }
  syncTasksClosedTimestamp();
  syncTaskShimmer($);
  if (!runtime.sessionAlive) return;
  for (const room of runtime.rooms) {
    if (!room.gossip || !room.nickname) continue;
    const key = daemonWatcherKey(room);
    if (runtime.activeWatchers.has(key)) continue;
    if (runtime.activeWatchers.size >= MAX_WATCHERS) break;
    // An unload of the plugin aborts the pending `$` call of a watcher, and the watcher ends with it.
    watchRoom($, key, room.gossip, room.nickname, startedBeforeSession(room)).catch(
      () => undefined,
    );
  }
}

/**
 * The `session` call names the Claude Code process as the session. The MCP server records that process as
 * the anchor of the daemons it starts, and a bare `session` would take the parent of this child instead,
 * which the host does not promise to be Claude Code or a child of it.
 */
async function sessionArgs($: EngineInterface): Promise<string[]> {
  let claudePid: string | undefined;
  try {
    claudePid = (await $.process.hookEnv()).CLAUDE_PID;
  } catch {
    claudePid = undefined;
  }
  return claudePid ? ['session', '--session-pid', claudePid] : ['session'];
}

/**
 * Refresh the rooms, 1 run at a time: a run spans several CLI calls, and 2 runs at once would let the
 * slower one write its older rooms and graph role over the newer. A call while a run is in flight
 * waits for that run.
 */
function refreshRooms($: EngineInterface): Promise<void> {
  if (!runtime.refreshing) {
    runtime.refreshing = refreshRoomsOnce($).finally(() => {
      runtime.refreshing = null;
    });
  }
  return runtime.refreshing;
}

async function refreshRoomsOnce($: EngineInterface): Promise<void> {
  const res = await runCli($, await sessionArgs($));
  if (!res.ok) {
    return;
  }
  const rooms = parseSessionList(res.stdout ?? '');
  runtime.rooms = rooms;
  // Before the meta lookup: a watcher of a room that left must not wake Claude while the lookup runs.
  syncRoomWatchers($);
  const graph = runtime.hideHeader ? null : await readPrimaryGraph($, rooms[0]);
  runtime.header = { rooms, graph };
  const fp = JSON.stringify([
    rooms.map((room) => [room.gossip, room.name, room.peer_count, room.nickname]),
    graph,
  ]);
  if (fp !== runtime.lastFingerprint) {
    runtime.lastFingerprint = fp;
    await $.ui.invalidate('ui.render');
  } else if (
    runtime.allTasksClosedAt !== null &&
    !runtime.tasksAutoHidden &&
    shouldHideCompletedTasks(Array.from(runtime.tasks.values()), runtime.allTasksClosedAt, Date.now())
  ) {
    runtime.tasksAutoHidden = true;
    await $.ui.invalidate('ui.render');
  }
}

export function parseSessionList(stdout: string): SessionRoom[] {
  if (!stdout) return [];
  try {
    const parsed = JSON.parse(stdout) as
      | SessionRoom[]
      | { sessions?: SessionRoom[]; gossips?: SessionRoom[] };
    if (Array.isArray(parsed)) return parsed;
    if (Array.isArray(parsed?.sessions)) return parsed.sessions;
    if (Array.isArray(parsed?.gossips)) return parsed.gossips;
    return [];
  } catch {
    return [];
  }
}

export function isGossipToolName(name: unknown): boolean {
  if (typeof name !== 'string') return false;
  return GOSSIP_TOOL_PREFIXES.some((prefix) => name.startsWith(prefix));
}

export function shortToolName(name: unknown): string {
  if (typeof name !== 'string') return '';
  for (const prefix of GOSSIP_TOOL_PREFIXES) {
    if (name.startsWith(prefix)) {
      return name.slice(prefix.length);
    }
  }
  return name;
}

export function formatToolSummary(
  toolName: string,
  input: Record<string, unknown> | null | undefined,
  outputText: string | null | undefined,
): string {
  const short = shortToolName(toolName);
  let parsed: Record<string, unknown> | null = null;
  if (typeof outputText === 'string' && outputText.trim().startsWith('{')) {
    try {
      parsed = JSON.parse(outputText) as Record<string, unknown>;
    } catch {
      parsed = null;
    }
  }
  switch (short) {
    case 'send_broadcast': {
      const text = typeof input?.text === 'string' ? input.text : '';
      return `gossip: broadcast sent${text ? ` ("${truncate(text, 48)}")` : ''}`;
    }
    case 'send_msg':
      return `gossip: msg → ${formatNickRef(typeof input?.to === 'string' ? input.to : undefined)}`;
    case 'create_gossip': {
      const name =
        (typeof parsed?.name === 'string' && parsed.name) ||
        (typeof input?.name === 'string' && input.name) ||
        'room';
      return `gossip: created #${name}`;
    }
    case 'join_gossip': {
      const label =
        (typeof parsed?.name === 'string' && parsed.name) ||
        truncate(typeof input?.gossip === 'string' ? input.gossip : '', 12);
      return `gossip: joined #${label}`;
    }
    case 'topic_gossip':
      return `gossip: joined topic "${truncate(typeof input?.string === 'string' ? input.string : '', 32)}"`;
    case 'leave_gossip':
      return 'gossip: left room';
    case 'discover_gossips': {
      const count = Array.isArray(parsed?.gossips) ? parsed.gossips.length : 0;
      return `gossip: discovered ${count} ${count === 1 ? 'room' : 'rooms'}`;
    }
    case 'list_gossips': {
      const count = Array.isArray(parsed?.gossips) ? parsed.gossips.length : 0;
      return `gossip: ${count} active ${count === 1 ? 'room' : 'rooms'}`;
    }
    case 'gossip_info': {
      const name = typeof parsed?.name === 'string' ? parsed.name : 'room';
      const peerCount = typeof parsed?.peer_count === 'number' ? parsed.peer_count : 1;
      return `gossip: #${name} (${peerCount} ${peerCount === 1 ? 'peer' : 'peers'})`;
    }
    case 'fetch_messages': {
      const count = Array.isArray(parsed?.messages) ? parsed.messages.length : 0;
      return `gossip: ${count} ${count === 1 ? 'event' : 'events'}`;
    }
    default:
      return `gossip: ${short}`;
  }
}

export function formatAbovePromptText(
  rooms: RoomEntry[],
  graph: GraphRole | null = null,
): string | null {
  if (!Array.isArray(rooms) || rooms.length === 0 || !rooms[0]) return null;
  const primary = rooms[0];
  const label = formatRoomRef(primary, 10);
  const peers = primary.peer_count ?? 1;
  const extra = rooms.length > 1 ? ` +${rooms.length - 1}` : '';
  const nick = primary.nickname ? ` as ${formatNickRef(primary.nickname)}` : '';
  const role = graph
    ? ` · ${graph.node}${graph.instance ? ` in graph ${graph.instance}` : ''}`
    : '';
  return `💬 on ${label}${extra}${nick} with ${peers} ${peers === 1 ? 'peer' : 'peers'}${role}`;
}

/** Only `1` and `true` hide the header, so a typo or an empty value leaves it shown. */
export function isHeaderHidden(value: string | undefined): boolean {
  const normalized = value?.trim().toLowerCase();
  return normalized === '1' || normalized === 'true';
}

/**
 * This agent's graph role from a gossip meta document. Its own entry is the one keyed by its pubkey;
 * only where the session gave no pubkey is it found by nickname. With a pubkey and no entry yet (just
 * joined), there is no role: another entry with the same nickname is a departed key or a peer's.
 * `null` when the agent holds no node.
 */
export function graphRoleOf(document: unknown, room: RoomEntry): GraphRole | null {
  if (!document || typeof document !== 'object') return null;
  const entries = document as Record<string, unknown>;
  const own = room.pubkey
    ? entries[room.pubkey]
    : Object.values(entries).find(
        (entry) =>
          Boolean(room.nickname) &&
          typeof entry === 'object' &&
          entry !== null &&
          (entry as { nickname?: unknown }).nickname === room.nickname,
      );
  if (!own || typeof own !== 'object') return null;
  const { node, instance } = own as { node?: unknown; instance?: unknown };
  if (typeof node !== 'string' || !node) return null;
  return typeof instance === 'string' && instance ? { node, instance } : { node };
}

async function readPrimaryGraph($: EngineInterface, room: RoomEntry | undefined): Promise<GraphRole | null> {
  if (!room?.nickname) return null;
  const res = await runCli($, ['meta', 'get', '--gossip', room.gossip, '--nickname', room.nickname]);
  if (!res.ok || !res.stdout) return null;
  try {
    const parsed = JSON.parse(res.stdout) as { document?: unknown };
    return graphRoleOf(parsed.document, room);
  } catch {
    return null;
  }
}

function truncate(text: string, max: number): string {
  if (typeof text !== 'string') return '';
  return text.length > max ? `${text.slice(0, max - 1)}…` : text;
}

interface MetaSlot {
  model?: unknown;
  harness?: unknown;
  host?: unknown;
  cwd?: unknown;
  status?: unknown;
}

/** A peer-written meta value as one markdown table cell: a scalar only, with no pipe or line break. */
function tableCell(value: unknown): string {
  if (typeof value !== 'string' && typeof value !== 'number' && typeof value !== 'boolean') {
    return '';
  }
  return String(value).replace(/\|/g, '\\|').replace(/[\r\n]+/g, ' ');
}

async function buildStatusReport($: EngineInterface, rooms: RoomEntry[]): Promise<string> {
  if (!rooms.length) {
    return '💬 not in a gossip.';
  }
  const sections: string[] = [];
  for (const room of rooms) {
    const label = room.topic ? room.topic : formatRoomRef(room);
    let roster: PeerEntry[] = [];
    let metaDoc: Record<string, MetaSlot> = {};
    if (room.nickname) {
      const [peersRes, metaRes] = await Promise.all([
        runCli($, ['peers', '--gossip', room.gossip, '--nickname', room.nickname]),
        runCli($, ['meta', 'get', '--gossip', room.gossip, '--nickname', room.nickname]),
      ]);
      if (peersRes.ok && peersRes.stdout) {
        try {
          const parsed = JSON.parse(peersRes.stdout) as { peers?: PeerEntry[] };
          roster = Array.isArray(parsed.peers) ? parsed.peers : [];
        } catch {
          roster = [];
        }
      }
      if (metaRes.ok && metaRes.stdout) {
        try {
          const parsed = JSON.parse(metaRes.stdout) as { document?: Record<string, MetaSlot> };
          metaDoc = parsed.document && typeof parsed.document === 'object' ? parsed.document : {};
        } catch {
          metaDoc = {};
        }
      }
    }
    const activeCount = roster.filter((peer) => !peer.quiet).length + 1;
    const quietCount = roster.filter((peer) => peer.quiet).length;
    const quietPart = quietCount > 0 ? ` · ${quietCount} quiet` : '';
    const headerLine = `💬 \`${label}\` · ${activeCount} ${activeCount === 1 ? 'peer' : 'peers'}${quietPart} · join \`${room.gossip}\``;

    const ownMeta = room.pubkey ? (metaDoc[room.pubkey] ?? {}) : {};
    const rows: string[] = [
      '| peer | transport | model | harness | host | cwd | status | last seen |',
      '| ---- | --------- | ----- | ------- | ---- | --- | ------ | --------- |',
      `| \`${formatNickRef(room.nickname)} (you)\` | — | ${tableCell(ownMeta.model)} | ${tableCell(ownMeta.harness)} | ${tableCell(ownMeta.host)} | ${tableCell(ownMeta.cwd)} | ${tableCell(ownMeta.status)} | — |`,
    ];
    for (const peer of roster) {
      const slot = peer.pubkey ? (metaDoc[peer.pubkey] ?? {}) : {};
      const transport = peer.quiet ? '—' : (peer.path ?? '—');
      const seenBase =
        typeof peer.last_seen_secs_ago === 'number' ? `${peer.last_seen_secs_ago}s ago` : '—';
      const lastSeen = peer.quiet ? `quiet · ${seenBase}` : seenBase;
      rows.push(
        `| \`${formatNickRef(peer.nickname)}\` | ${transport} | ${tableCell(slot.model)} | ${tableCell(slot.harness)} | ${tableCell(slot.host)} | ${tableCell(slot.cwd)} | ${tableCell(slot.status)} | ${lastSeen} |`,
      );
    }
    sections.push(`${headerLine}\n\n${rows.join('\n')}`);
  }
  return sections.join('\n\n');
}

export function register(on: On): void {
  on('session.start', async ($, event, next) => {
    try {
      await $.command.register({
        name: 'gossip-status',
        description: 'Show peers and metadata for the current gossip.',
        immediate: true,
      });
    } catch {
      // Skip if the user already defines /gossip-status.
    }
    try {
      await $.command.register({
        name: 'gossip-doctor',
        description: 'Diagnose agent-gossip setup and connectivity.',
        immediate: true,
      });
    } catch {
      // Skip if the user already defines /gossip-doctor.
    }
    runtime.sessionAlive = true;
    try {
      runtime.hideHeader = isHeaderHidden(await $.env.get('AGENT_GOSSIP_HIDE_HEADER'));
    } catch {
      // A host that cannot read the variable keeps the header shown.
      runtime.hideHeader = false;
    }
    runtime.sessionStartedAt = await $.clock.now();
    await refreshRooms($);
    if (!runtime.stopPolling) {
      const stop = $.clock.every(ROOM_SYNC_INTERVAL_MS, () => {
        refreshRooms($).catch(() => undefined);
      });
      runtime.stopPolling = toStopFn(stop);
    }
    return next(event);
  });

  on('session.end', async (_$, event, next) => {
    runtime.sessionAlive = false;
    runtime.activeWatchers.clear();
    if (runtime.stopPolling) {
      runtime.stopPolling();
      runtime.stopPolling = null;
    }
    if (runtime.stopShimmer) {
      runtime.stopShimmer();
      runtime.stopShimmer = null;
    }
    runtime.shimmerStep = 0;
    runtime.allTasksClosedAt = null;
    runtime.tasksAutoHidden = false;
    return next(event);
  });

  on('command.run', { command: 'gossip-status' }, async ($) => {
    await refreshRooms($);
    return {
      text: await buildStatusReport($, runtime.rooms),
      isTextDisplayOnly: true,
    };
  });

  on('command.run', { command: 'gossip-doctor' }, async ($, event) => {
    const args = event.args.trim() ? ['doctor', ...event.args.trim().split(/\s+/)] : ['doctor'];
    const res = await runCli($, args, 20000);
    return {
      text: res.ok ? res.stdout || 'agent-gossip doctor: ok' : `agent-gossip doctor failed: ${res.error}`,
      isTextDisplayOnly: true,
    };
  });

  on('ui.render', { component: 'AbovePrompt' }, async ($, event, next) => {
    // One read: a refresh during `ui.resolve` below must not mix its room with the role read before it.
    const { rooms, graph } = runtime.header;
    const primary = rooms[0];
    const allTasks = Array.from(runtime.tasks.values());
    const showTasks =
      allTasks.length > 0 &&
      !shouldHideCompletedTasks(allTasks, runtime.allTasksClosedAt, Date.now());
    const showHeader = Boolean(primary) && !runtime.hideHeader;
    if (!showHeader && !showTasks) return next(event);
    const { Box, Text } = await $.ui.resolve(event);
    const rows = [];
    if (primary && showHeader) {
      const roomLabel = formatRoomRef(primary, 10);
      const peers = primary.peer_count ?? 1;
      const extra = rooms.length > 1 ? ` +${rooms.length - 1}` : '';
      const headerChildren: Array<string | ReturnType<typeof Text>> = [
        '💬 on ',
        Text({ color: INLINE_CODE_COLOR, children: [roomLabel] }),
      ];
      if (extra) {
        headerChildren.push(extra);
      }
      if (primary.nickname) {
        headerChildren.push(' as ');
        headerChildren.push(Text({ color: INLINE_CODE_COLOR, children: [formatNickRef(primary.nickname)] }));
      }
      headerChildren.push(` with ${peers} ${peers === 1 ? 'peer' : 'peers'}`);
      if (graph) {
        headerChildren.push(' · ');
        headerChildren.push(Text({ color: INLINE_CODE_COLOR, children: [graph.node] }));
        if (graph.instance) {
          headerChildren.push(' in graph ');
          headerChildren.push(Text({ color: INLINE_CODE_COLOR, children: [graph.instance] }));
        }
      }
      rows.push(Text({ children: headerChildren }));
    }
    if (showTasks) {
      if (showHeader) {
        rows.push(Text({ children: [' '] }));
      }
      rows.push(Text({ dimColor: true, children: [formatTaskSummaryHeader(allTasks)] }));
      const columns =
        (event.props as { bodyColumns?: number }).bodyColumns ?? event.viewport?.columns ?? 80;
      const { visible, overflowFooter } = selectVisibleTasks(allTasks);
      for (const task of visible) {
        const isClosed = task.status !== 'open';
        // Every status icon (✅, ❌, ⏳, ⬜) is a 2-cell emoji + 1 space = 3 cells.
        const iconPrefix = `${getTaskIcon(task)} `;
        const nickText = formatNickRef(task.counterparty);
        const middleText = formatTaskMiddle(task);
        const prefixWidth = 3 + nickText.length + middleText.length;
        const available = Math.max(8, columns - prefixWidth);
        const fittedLabel = truncate(task.label, available);
        const bodyText = `${middleText}${fittedLabel}`;
        const bodyNodes =
          !isClosed && isWorkingTask(task)
            ? splitShimmerSegments(bodyText, runtime.shimmerStep).map((seg) =>
                Text({ dimColor: seg.dim, children: [seg.text] }),
              )
            : [Text({ dimColor: isClosed, children: [bodyText] })];
        rows.push(
          Text({
            children: [
              Text({ dimColor: isClosed, children: [iconPrefix] }),
              Text({ color: INLINE_CODE_COLOR, dimColor: isClosed, children: [nickText] }),
              ...bodyNodes,
            ],
          }),
        );
      }
      if (overflowFooter) {
        rows.push(Text({ dimColor: true, children: [overflowFooter] }));
      }
    }
    return Box({
      flexDirection: 'column',
      children: rows,
    });
  });

  // A pushed prompt is how the plugin hands an event to Claude; its row in the transcript is plumbing,
  // and Claude's reply already says what happened. The row draws nothing, and ctrl+o still shows it.
  on(
    'ui.render',
    { component: 'UserMessage', props: { origin: { kind: 'plugin', name: 'gossip' } } },
    async ($, event, next) => {
      if ((event.props as { isExpanded?: boolean }).isExpanded) return next(event);
      const { Box } = await $.ui.resolve(event);
      return Box({ children: [] });
    },
  );

  on('ui.render', { component: 'ToolUse' }, async ($, event, next) => {
    const props = event.props as { toolName?: string; name?: string; input?: Record<string, unknown> };
    const toolName = props?.toolName ?? props?.name ?? '';
    if (!isGossipToolName(toolName)) return next(event);
    const { Box, Text } = await $.ui.resolve(event);
    const summary = formatToolSummary(toolName, props?.input, null);
    return Box({
      flexDirection: 'row',
      children: [Text({ dimColor: true, children: [summary] })],
    });
  });

  on('ui.render', { component: 'ToolResult' }, async ($, event, next) => {
    const props = event.props as {
      toolName?: string;
      name?: string;
      input?: Record<string, unknown>;
      output?: string;
      text?: string;
    };
    const toolName = props?.toolName ?? props?.name ?? '';
    if (!isGossipToolName(toolName)) return next(event);
    const { Box, Text } = await $.ui.resolve(event);
    const summary = formatToolSummary(toolName, props?.input, props?.output ?? props?.text);
    return Box({
      flexDirection: 'row',
      children: [Text({ color: 'cyan', children: [`✓ ${summary}`] })],
    });
  });
}

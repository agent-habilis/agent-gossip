import type { EngineInterface, On } from 'claude-code';

const PANE_ID = 'gossip';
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

type TabName = 'active' | 'discover' | 'peers';
const TABS: readonly TabName[] = ['active', 'discover', 'peers'];
const TAB_STATE = { plugin: 'gossip', key: 'tab' } as const;
const FILTER_STATE = { plugin: 'gossip', key: 'filter' } as const;

export interface RoomEntry {
  gossip: string;
  name?: string;
  nickname?: string;
  pubkey?: string;
  topic?: string;
  peer_count?: number;
  peers?: number;
  password?: boolean;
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
  rooms: RoomEntry[];
  discovered: RoomEntry[];
  peers: PeerEntry[];
  lastFingerprint: string;
  stopPolling: (() => void) | null;
  stopShimmer: (() => void) | null;
  shimmerStep: number;
  discoverBusy: boolean;
  sessionAlive: boolean;
  quickMessage: string;
  selectedGossip: string | null;
  lastError: string;
  lastSeqByGossip: Map<string, number>;
  activeWatchers: Map<string, boolean>;
  tasks: Map<string, TrackedTask>;
}

const runtime: RuntimeState = {
  rooms: [],
  discovered: [],
  peers: [],
  lastFingerprint: '',
  stopPolling: null,
  stopShimmer: null,
  shimmerStep: 0,
  discoverBusy: false,
  sessionAlive: false,
  quickMessage: '',
  selectedGossip: null,
  lastError: '',
  lastSeqByGossip: new Map(),
  activeWatchers: new Map(),
  tasks: new Map(),
};

async function runCli(
  $: EngineInterface,
  args: string[],
  timeoutMs = CLI_TIMEOUT_MS,
): Promise<CliResult> {
  try {
    const res = await $.process.run(['agent-gossip', ...args], { timeoutMs });
    const stdout = res && typeof res.stdout === 'string' ? res.stdout : '';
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
  'task_timeout',
  'task_overdue',
]);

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
      if (ev.kind === 'message' || ev.state === 'input-required') {
        waking.push(ev);
      }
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
    if (ev.event === 'message') {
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
  if (ev.event !== 'task' && ev.event !== 'task_timeout' && ev.event !== 'task_overdue') {
    return false;
  }

  const existing = tasks.get(taskId);
  const isSelf = ev.is_self === true || (Boolean(ownNickname) && ev.author === ownNickname);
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

export function splitShimmerSegments(
  text: string,
  step: number,
): Array<{ text: string; dim: boolean }> {
  if (!text) return [];
  const cycle = text.length + TASK_SHIMMER_BAND_WIDTH + TASK_SHIMMER_PAUSE_STEPS;
  const pos = (((step % cycle) + cycle) % cycle) - TASK_SHIMMER_BAND_WIDTH;
  const start = Math.max(0, pos);
  const end = Math.min(text.length, pos + TASK_SHIMMER_BAND_WIDTH);
  if (start >= end) {
    return [{ text, dim: false }];
  }
  const segments: Array<{ text: string; dim: boolean }> = [];
  if (start > 0) {
    segments.push({ text: text.slice(0, start), dim: false });
  }
  segments.push({ text: text.slice(start, end), dim: true });
  if (end < text.length) {
    segments.push({ text: text.slice(end), dim: false });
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
    runtime.stopShimmer = typeof stop === 'function' ? stop : null;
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
      }
      continue;
    }
    lines.push(formatEventLine(ev));
  }
  return lines.join('\n');
}

async function watchRoom(
  $: EngineInterface,
  gossip: string,
  nickname: string,
): Promise<void> {
  runtime.activeWatchers.set(gossip, true);
  try {
    while (runtime.sessionAlive && runtime.activeWatchers.get(gossip)) {
      const cursor = runtime.lastSeqByGossip.get(gossip) ?? 0;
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
      if (!runtime.sessionAlive || !runtime.activeWatchers.get(gossip)) break;
      if (!res.ok) {
        await $.clock.sleep(LONG_POLL_RETRY_DELAY_MS);
        continue;
      }
      if (!res.stdout) continue;

      let parsed: SurfacedEvent[];
      try {
        const raw = JSON.parse(res.stdout) as unknown;
        parsed = Array.isArray(raw) ? (raw as SurfacedEvent[]) : [];
      } catch {
        continue;
      }
      if (parsed.length === 0) continue;

      let maxSeq = cursor;
      let taskChanged = false;
      for (const ev of parsed) {
        if (typeof ev.seq === 'number' && ev.seq > maxSeq) {
          maxSeq = ev.seq;
        }
        if (trackTaskEvent(runtime.tasks, ev, gossip, nickname)) {
          taskChanged = true;
        }
      }
      setRoomCursor(gossip, maxSeq);
      if (taskChanged) {
        syncTaskShimmer($);
        await $.ui.invalidate('ui.render');
      }

      const { passive, waking } = splitInboundEvents(parsed, nickname);
      for (const ev of passive) {
        const line = formatEventLine(ev);
        await $.ui.log(line);
        await $.session.append({
          message: { type: 'system', content: [{ type: 'text', text: line }] },
        });
      }
      if (waking.length === 0) continue;

      const room =
        runtime.rooms.find((item) => item.gossip === gossip) ?? { gossip, nickname };
      await $.ui.invalidate('ui.render');
      await $.prompt.submit({
        text: formatPushPrompt(room, waking),
        asUser: true,
      });
    }
  } finally {
    runtime.activeWatchers.delete(gossip);
  }
}

function syncRoomWatchers($: EngineInterface): void {
  const activeIds = new Set(runtime.rooms.map((room) => room.gossip));
  for (const key of Array.from(runtime.activeWatchers.keys())) {
    if (!activeIds.has(key)) {
      runtime.activeWatchers.delete(key);
    }
  }
  for (const key of Array.from(runtime.lastSeqByGossip.keys())) {
    if (!activeIds.has(key)) {
      runtime.lastSeqByGossip.delete(key);
    }
  }
  for (const [taskId, task] of Array.from(runtime.tasks.entries())) {
    if (!activeIds.has(task.gossip)) {
      runtime.tasks.delete(taskId);
    }
  }
  syncTaskShimmer($);
  if (!runtime.sessionAlive) return;
  for (const room of runtime.rooms) {
    if (!room.gossip || !room.nickname) continue;
    if (runtime.activeWatchers.has(room.gossip)) continue;
    if (runtime.activeWatchers.size >= MAX_WATCHERS) break;
    void watchRoom($, room.gossip, room.nickname);
  }
}

async function refreshRooms($: EngineInterface): Promise<void> {
  const res = await runCli($, ['session']);
  if (!res.ok) {
    runtime.lastError = res.error ?? 'Failed to run agent-gossip session';
    return;
  }
  runtime.lastError = '';
  const rooms = parseSessionList(res.stdout ?? '');
  runtime.rooms = rooms;
  if (!runtime.selectedGossip && rooms.length > 0 && rooms[0]) {
    runtime.selectedGossip = rooms[0].gossip;
  }
  const fp = JSON.stringify(
    rooms.map((room) => [room.gossip, room.name, room.peer_count, room.nickname]),
  );
  if (fp !== runtime.lastFingerprint) {
    runtime.lastFingerprint = fp;
    await $.ui.invalidate('ui.render');
  }
  syncRoomWatchers($);
}

async function refreshDiscover($: EngineInterface): Promise<void> {
  if (runtime.discoverBusy) return;
  runtime.discoverBusy = true;
  await $.ui.invalidate('ui.render');
  const res = await runCli($, ['discover', '--window-secs', '4'], 10000);
  runtime.discoverBusy = false;
  if (res.ok && res.stdout) {
    const lines = res.stdout.split('\n').filter(Boolean);
    const byId = new Map<string, RoomEntry>();
    for (const line of lines) {
      try {
        const ev = JSON.parse(line) as { event?: string } & RoomEntry;
        if (ev.event === 'gossip_found' && ev.gossip) {
          byId.set(ev.gossip, ev);
        } else if (ev.event === 'gossip_lost' && ev.gossip) {
          byId.delete(ev.gossip);
        }
      } catch {
        // Ignore non-JSON lines from discovery stream.
      }
    }
    runtime.discovered = Array.from(byId.values());
  }
  await $.ui.invalidate('ui.render');
}

async function refreshPeers($: EngineInterface): Promise<void> {
  const room =
    runtime.rooms.find((item) => item.gossip === runtime.selectedGossip) ?? runtime.rooms[0];
  if (!room || !room.nickname) {
    runtime.peers = [];
    return;
  }
  const res = await runCli($, ['peers', '--gossip', room.gossip, '--nickname', room.nickname]);
  if (res.ok && res.stdout) {
    try {
      const parsed = JSON.parse(res.stdout) as { peers?: PeerEntry[] };
      runtime.peers = Array.isArray(parsed?.peers) ? parsed.peers : [];
    } catch {
      runtime.peers = [];
    }
  }
  await $.ui.invalidate('ui.render');
}

export function parseSessionList(stdout: string): RoomEntry[] {
  if (!stdout) return [];
  try {
    const parsed = JSON.parse(stdout) as
      | RoomEntry[]
      | { sessions?: RoomEntry[]; gossips?: RoomEntry[] };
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

export function formatAbovePromptText(rooms: RoomEntry[]): string | null {
  if (!Array.isArray(rooms) || rooms.length === 0 || !rooms[0]) return null;
  const primary = rooms[0];
  const label = formatRoomRef(primary, 10);
  const peers = primary.peer_count ?? 1;
  const extra = rooms.length > 1 ? ` +${rooms.length - 1}` : '';
  const nick = primary.nickname ? ` as ${formatNickRef(primary.nickname)}` : '';
  return `💬 on ${label}${extra}${nick} with ${peers} ${peers === 1 ? 'peer' : 'peers'}`;
}

function truncate(text: string, max: number): string {
  if (typeof text !== 'string') return '';
  return text.length > max ? `${text.slice(0, max - 1)}…` : text;
}

interface MetaSlot {
  model?: string;
  harness?: string;
  host?: string;
  cwd?: string;
  status?: string;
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
      `| ${formatNickRef(room.nickname)} (you) | — | ${ownMeta.model ?? ''} | ${ownMeta.harness ?? ''} | ${ownMeta.host ?? ''} | ${ownMeta.cwd ?? ''} | ${ownMeta.status ?? ''} | — |`,
    ];
    for (const peer of roster) {
      const slot = peer.pubkey ? (metaDoc[peer.pubkey] ?? {}) : {};
      const transport = peer.quiet ? '—' : (peer.path ?? '—');
      const seenBase =
        typeof peer.last_seen_secs_ago === 'number' ? `${peer.last_seen_secs_ago}s ago` : '—';
      const lastSeen = peer.quiet ? `quiet · ${seenBase}` : seenBase;
      rows.push(
        `| ${formatNickRef(peer.nickname)} | ${transport} | ${slot.model ?? ''} | ${slot.harness ?? ''} | ${slot.host ?? ''} | ${slot.cwd ?? ''} | ${slot.status ?? ''} | ${lastSeen} |`,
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
        name: 'gossip',
        description: 'Open the interactive agent-gossip pane (zero-turn)',
        immediate: true,
      });
    } catch {
      // Skip if the user already defines /gossip.
    }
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
    await refreshRooms($);
    if (!runtime.stopPolling) {
      const stop = $.clock.every(ROOM_SYNC_INTERVAL_MS, () => {
        void refreshRooms($);
      });
      runtime.stopPolling = typeof stop === 'function' ? stop : null;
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
    return next(event);
  });

  on('command.run', { command: 'gossip' }, async ($) => {
    await refreshRooms($);
    await $.ui.open({ id: PANE_ID, title: '💬 gossip', focus: true });
    return {};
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
    const primary = runtime.rooms[0];
    const allTasks = Array.from(runtime.tasks.values());
    if (!primary && allTasks.length === 0) return next(event);
    const { Box, Text } = await $.ui.resolve(event);
    const rows = [];
    if (primary) {
      const roomLabel = formatRoomRef(primary, 10);
      const peers = primary.peer_count ?? 1;
      const extra = runtime.rooms.length > 1 ? ` +${runtime.rooms.length - 1}` : '';
      const headerChildren = [
        Text({ children: ['💬 on '] }),
        Text({ color: 'blue', children: [roomLabel] }),
      ];
      if (extra) {
        headerChildren.push(Text({ children: [extra] }));
      }
      if (primary.nickname) {
        headerChildren.push(Text({ children: [' as '] }));
        headerChildren.push(Text({ color: 'blue', children: [formatNickRef(primary.nickname)] }));
      }
      headerChildren.push(
        Text({ children: [` with ${peers} ${peers === 1 ? 'peer' : 'peers'}`] }),
      );
      rows.push(Box({ flexDirection: 'row', children: headerChildren }));
    }
    if (allTasks.length > 0) {
      if (primary) {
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
          Box({
            flexDirection: 'row',
            children: [
              Text({ dimColor: isClosed, children: [iconPrefix] }),
              Text({ color: 'blue', dimColor: isClosed, children: [nickText] }),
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

  on('ui.render', { component: 'Pane' }, async ($, event, next) => {
    if (event.requestId && event.requestId !== PANE_ID) {
      return next(event);
    }
    const { Box, Text, Button, Input } = await $.ui.resolve(event);
    const tabRead = await $.state.get(TAB_STATE);
    const filterRead = await $.state.get(FILTER_STATE);
    const activeTab = (tabRead.value as TabName | undefined) ?? 'active';
    const filterText = filterRead.value ?? '';

    const tabButtons = TABS.map((tab) =>
      Button({
        key: `tab-${tab}`,
        label: tab === activeTab ? `[${tab.toUpperCase()}]` : tab,
        onPress: async () => {
          await $.state.set(TAB_STATE, tab);
          if (tab === 'discover') await refreshDiscover($);
          if (tab === 'peers') await refreshPeers($);
          await $.ui.invalidate('ui.render');
        },
      }),
    );

    const header = Box({
      flexDirection: 'row',
      columnGap: 1,
      children: [Text({ bold: true, children: ['💬 gossip'] }), ...tabButtons],
    });

    if (activeTab === 'discover') {
      const query = filterText.trim().toLowerCase();
      const visible = runtime.discovered.filter(
        (room) =>
          !query ||
          (room.name || '').toLowerCase().includes(query) ||
          (room.gossip || '').toLowerCase().includes(query),
      );
      const rows = visible.length
        ? visible.map((room) =>
            Box({
              key: `disc-${room.gossip}`,
              flexDirection: 'row',
              columnGap: 1,
              children: [
                Text({
                  color: 'blue',
                  children: [
                    `${room.password ? '🔒 ' : ''}${formatRoomRef(room)}`,
                  ],
                }),
                Text({ dimColor: true, children: [`${room.peers ?? 0} peers`] }),
                Button({
                  key: `join-${room.gossip}`,
                  label: 'Join',
                  onPress: async () => {
                    await $.prompt.submit({
                      text: `Join agent-gossip room ${formatRoomRef(room)} (${room.gossip}) using join_gossip.`,
                    });
                    await $.state.set(TAB_STATE, 'active');
                    await $.ui.invalidate('ui.render');
                  },
                }),
              ],
            }),
          )
        : [
            Text({
              dimColor: true,
              children: [
                runtime.discoverBusy ? 'Scanning directory...' : 'No advertised rooms found.',
              ],
            }),
          ];

      return Box({
        flexDirection: 'column',
        rowGap: 1,
        padding: 1,
        children: [
          header,
          Box({
            flexDirection: 'row',
            columnGap: 1,
            children: [
              Input({
                key: 'discover-filter',
                value: filterText,
                placeholder: 'Filter rooms...',
                onSubmit: async (val: string) => {
                  await $.state.set(FILTER_STATE, val);
                  await $.ui.invalidate('ui.render');
                },
              }),
              Button({
                key: 'discover-refresh',
                label: 'Refresh',
                onPress: () => refreshDiscover($),
              }),
            ],
          }),
          ...rows,
        ],
      });
    }

    if (activeTab === 'peers') {
      const peerRows = runtime.peers.length
        ? runtime.peers.map((peer) =>
            Box({
              key: `peer-${peer.nickname}`,
              flexDirection: 'row',
              columnGap: 1,
              children: [
                Text({ color: 'blue', children: [formatNickRef(peer.nickname)] }),
                Text({ dimColor: true, children: [peer.quiet ? 'quiet' : 'online'] }),
                Button({
                  key: `review-${peer.nickname}`,
                  label: 'Review with Claude',
                  onPress: async () => {
                    await $.prompt.submit({
                      text: `Start a gossip review with peer ${formatNickRef(peer.nickname)} using agent-gossip.`,
                    });
                  },
                }),
              ],
            }),
          )
        : [Text({ dimColor: true, children: ['No connected peers yet.'] })];

      return Box({
        flexDirection: 'column',
        rowGap: 1,
        padding: 1,
        children: [header, ...peerRows],
      });
    }

    const roomRows = runtime.rooms.length
      ? runtime.rooms.map((room) =>
          Box({
            key: `room-${room.gossip}`,
            flexDirection: 'row',
            columnGap: 1,
            children: [
              Text({
                bold: room.gossip === runtime.selectedGossip,
                color: 'blue',
                children: [formatRoomRef(room)],
              }),
              Text({
                dimColor: true,
                children: [
                  `${room.peer_count ?? 1} ${(room.peer_count ?? 1) === 1 ? 'peer' : 'peers'}`,
                ],
              }),
              Button({
                key: `send-${room.gossip}`,
                label: 'Send to Claude',
                onPress: async () => {
                  await $.prompt.submit({
                    text: `Check agent-gossip room ${formatRoomRef(room)} (${room.gossip}) for new messages and respond if needed.`,
                  });
                },
              }),
              Button({
                key: `leave-${room.gossip}`,
                label: 'Leave',
                onPress: async () => {
                  const leaveArgs = ['leave', room.gossip];
                  if (room.nickname) {
                    leaveArgs.push('--nickname', room.nickname);
                  }
                  await runCli($, leaveArgs);
                  await refreshRooms($);
                },
              }),
            ],
          }),
        )
      : [
          Text({
            dimColor: true,
            children: [
              runtime.lastError
                ? `CLI error: ${runtime.lastError}`
                : 'Not in any gossip. Switch to Discover or ask Claude to create one.',
            ],
          }),
        ];

    return Box({
      flexDirection: 'column',
      rowGap: 1,
      padding: 1,
      children: [
        header,
        ...roomRows,
        Box({
          flexDirection: 'row',
          columnGap: 1,
          children: [
            Input({
              key: 'quick-broadcast',
              value: runtime.quickMessage,
              placeholder: 'Quick broadcast (zero-turn)...',
              onSubmit: async (val: string) => {
                const room = runtime.rooms[0];
                const text = val.trim();
                if (!room || !room.nickname || !text) return;
                await runCli($, [
                  'a2a',
                  'broadcast',
                  '--gossip',
                  room.gossip,
                  '--nickname',
                  room.nickname,
                  '--text',
                  text,
                ]);
                runtime.quickMessage = '';
                await $.ui.invalidate('ui.render');
              },
            }),
          ],
        }),
      ],
    });
  });
}

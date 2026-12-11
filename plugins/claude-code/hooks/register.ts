import type { EngineInterface, On } from 'claude-code';

import {
  MAX_TRACKED_CURSORS,
  MAX_WATCHERS,
  TASK_SHIMMER_INTERVAL_MS,
  type GraphRole,
  type RoomEntry,
  type SurfacedEvent,
  type TaskBoard,
  type TrackedTask,
  agentGossipBin,
  applyTaskEvents,
  noticeSegments,
  paintSegments,
  formatNickRef,
  formatPushPrompt,
  formatRoomRef,
  formatStatusSection,
  formatTaskMiddle,
  formatTaskSummaryHeader,
  getTaskIcon,
  graphRoleOf,
  hasWorkingTasks,
  isHiddenByEnv,
  isWorkingTask,
  maxSeqOf,
  parseEventArray,
  parseMetaDocument,
  parsePeers,
  parseSessionList,
  pruneTasks,
  selectVisibleTasks,
  shouldHideCompletedTasks,
  splitPolledEvents,
  splitShimmerSegments,
  syncRefreshed,
  truncate,
  watcherKey,
} from './gossip-core';

const PLAIN_PAINT = { ref: (text: string) => text, code: (text: string) => text };

const ROOM_SYNC_INTERVAL_MS = 3000;
// The theme key Claude Code draws inline code in, so a room or nickname above the prompt
// has the same color as the one the model prints in its reply.
const INLINE_CODE_COLOR = 'permission';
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

interface CliResult {
  ok: boolean;
  stdout?: string;
  error?: string;
}

interface RuntimeState extends TaskBoard {
  rooms: RoomEntry[];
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
  /** `AGENT_GOSSIP_HIDE_TASK_LIST`: the same choice for the task list under the header. */
  hideTaskList: boolean;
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
  hideTaskList: false,
  header: { rooms: [], graph: null },
  refreshing: null,
  // No watcher starts before `session.start` sets the real value.
  sessionStartedAt: 0,
};

// After a binary upgrade, the installed plugin still holds the old binary's copy until the binary
// rewrites it; Claude Code loads the new copy on /reload-plugins.
async function syncInstall($: EngineInterface): Promise<void> {
  const res = await runCli($, ['plug', '--sync']);
  if (res.ok && syncRefreshed(res.stdout, 'claude-code')) {
    $.ui.toast('agent-gossip updated its plugin: run /reload-plugins to load it');
  }
}

async function runCli(
  $: EngineInterface,
  args: string[],
  timeoutMs = CLI_TIMEOUT_MS,
): Promise<CliResult> {
  try {
    const res = await $.process.run([agentGossipBin(), ...args], { timeoutMs });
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

function syncTaskShimmer($: EngineInterface): void {
  const shouldShimmer = runtime.sessionAlive && hasWorkingTasks(runtime);
  if (shouldShimmer && !runtime.stopShimmer) {
    const stop = $.clock.every(TASK_SHIMMER_INTERVAL_MS, () => {
      if (!runtime.sessionAlive || !hasWorkingTasks(runtime)) {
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
  let lastLoggedNoticeSeq = 0;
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
      lastLoggedNoticeSeq = maxSeq;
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
      const room =
        runtime.rooms.find((item) => item.gossip === gossip && item.nickname === nickname) ?? {
          gossip,
          nickname,
        };
      const gap = answer[0]?.event === 'gap' ? answer[0] : null;
      const parsed = gap ? answer.slice(1) : answer;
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

      const { notices, waking } = splitPolledEvents(parsed, nickname);
      for (const ev of notices) {
        if (typeof ev.seq === 'number' && ev.seq <= lastLoggedNoticeSeq) continue;
        // A transcript row is plain text: the line is built from the event's fields, so no
        // markdown backtick of the daemon's `display` shows.
        await logLine($, paintSegments(noticeSegments(ev, room), PLAIN_PAINT));
        if (!owns()) return;
        if (typeof ev.seq === 'number' && ev.seq > lastLoggedNoticeSeq) {
          lastLoggedNoticeSeq = ev.seq;
        }
      }
      const text = formatPushPrompt(room, waking);
      if (!text) {
        setRoomCursor(key, maxSeq);
        continue;
      }
      await $.ui.invalidate('ui.render');
      if (!owns()) break;
      // The cursor moves only when the prompt entered: a dropped or failed submit keeps the batch
      // pending, and the next poll answers it again.
      let entered = false;
      try {
        const result = await $.prompt.submit({ text });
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
 * The line that reports a `gap` marker: the cursor aged out of the daemon's ring, so the events below
 * `missed_before` are gone. The marker has no seq: it is a statement about missing events, not one of them.
 */
function formatGapLine(room: RoomEntry, gap: SurfacedEvent): string {
  const bytes =
    typeof gap.lost_to_bytes === 'number' && typeof gap.lost_bytes === 'number'
      ? ` (${gap.lost_to_bytes} events, ${gap.lost_bytes} bytes, dropped for the size cap)`
      : '';
  return `💬 ${formatRoomRef(room)}: the events before seq ${gap.missed_before ?? '?'} were lost${bytes}`;
}

/**
 * Whether the daemon of a room started before this session, so its events are old. A record with no start
 * time compares as false: the room is not seeded, and a brief in it still wakes Claude.
 */
function startedBeforeSession(room: RoomEntry): boolean {
  return typeof room.started_at_ms === 'number' && room.started_at_ms < runtime.sessionStartedAt;
}

function syncRoomWatchers($: EngineInterface): void {
  const activeKeys = new Set(
    runtime.rooms
      .filter((room) => Boolean(room.gossip && room.nickname))
      .map((room) => watcherKey(room)),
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
  pruneTasks(runtime, new Set(runtime.rooms.map((room) => room.gossip)));
  syncTaskShimmer($);
  if (!runtime.sessionAlive) return;
  for (const room of runtime.rooms) {
    if (!room.gossip || !room.nickname) continue;
    const key = watcherKey(room);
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
    shouldHideCompletedTasks(runtime, Date.now())
  ) {
    runtime.tasksAutoHidden = true;
    await $.ui.invalidate('ui.render');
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

async function readPrimaryGraph($: EngineInterface, room: RoomEntry | undefined): Promise<GraphRole | null> {
  if (!room?.nickname) return null;
  const res = await runCli($, ['meta', 'get', '--gossip', room.gossip, '--nickname', room.nickname]);
  return res.ok ? graphRoleOf(parseMetaDocument(res.stdout), room) : null;
}

/** The `/gossip-status` report: one section per room, the rooms asked at once. */
async function buildStatusReport($: EngineInterface, rooms: RoomEntry[]): Promise<string> {
  if (!rooms.length) {
    return '💬 not in a gossip.';
  }
  const sections = await Promise.all(
    rooms.map(async (room) => {
      if (!room.nickname) return formatStatusSection(room, [], {});
      const [peersRes, metaRes] = await Promise.all([
        runCli($, ['peers', '--gossip', room.gossip, '--nickname', room.nickname]),
        runCli($, ['meta', 'get', '--gossip', room.gossip, '--nickname', room.nickname]),
      ]);
      return formatStatusSection(
        room,
        peersRes.ok ? parsePeers(peersRes.stdout) : [],
        metaRes.ok ? parseMetaDocument(metaRes.stdout) : {},
      );
    }),
  );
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
      runtime.hideHeader = isHiddenByEnv(await $.env.get('AGENT_GOSSIP_HIDE_HEADER'));
      runtime.hideTaskList = isHiddenByEnv(await $.env.get('AGENT_GOSSIP_HIDE_TASK_LIST'));
    } catch {
      // A host that cannot read the variables keeps the whole band shown.
      runtime.hideHeader = false;
      runtime.hideTaskList = false;
    }
    syncInstall($).catch(() => undefined);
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
      !runtime.hideTaskList &&
      allTasks.length > 0 &&
      !shouldHideCompletedTasks(runtime, Date.now());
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
            // One row per task: the label is fitted above, and the edge cuts anything wider still.
            wrap: 'truncate-end',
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
  // and Claude's reply already says what happened. The row draws nothing even when `isExpanded`: the
  // engine sets it for a short body under the plugin's speaker label too, not only for ctrl+o.
  on(
    'ui.render',
    { component: 'UserMessage', props: { origin: { kind: 'plugin', name: 'gossip' } } },
    async ($, event, next) => {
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

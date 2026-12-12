import type { EngineInterface, On } from 'claude-code';

import {
  TASK_TICK_MS,
  type GraphRole,
  type RoomEntry,
  type SurfacedEvent,
  type TaskBoard,
  type TrackedTask,
  agentGossipBin,
  applyTaskEvents,
  emptyTaskBoard,
  noticeSegments,
  paintSegments,
  formatGapLine,
  formatNickRef,
  formatPushPrompt,
  formatRoomRef,
  formatStatusSection,
  formatTaskSummaryHeader,
  formatToolSummary,
  layoutTaskRows,
  graphRoleOf,
  hasAnimatedTasks,
  waveBand,
  hideClosedTaskList,
  isHiddenByEnv,
  maxSeqOf,
  parseEventArray,
  parseMetaDocument,
  parsePeers,
  parseSessionRoom,
  pruneTasks,
  selectVisibleTasks,
  shouldHideCompletedTasks,
  splitGap,
  splitShimmerSegments,
  splitPolledEvents,
  syncRefreshed,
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
  /** The session's room: a session is in one room at a time. */
  room: RoomEntry | null;
  lastFingerprint: string;
  stopPolling: (() => void) | null;
  stopTick: (() => void) | null;
  tick: number;
  sessionAlive: boolean;
  /** The last seq the room's watcher handed on, by its watcher key: a new daemon or room starts at 0. */
  cursor: { key: string; seq: number } | null;
  /**
   * The watcher of the room's daemon, by its key and token. A watcher whose token is no longer here stops: a
   * leave and a join (or a new daemon of the room) replace it, and its pending poll must not outlive it.
   */
  watcher: { key: string; token: symbol } | null;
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
  room: RoomEntry | null;
  /** This agent's role in a graph, from the meta of the room. */
  graph: GraphRole | null;
}

const runtime: RuntimeState = {
  room: null,
  lastFingerprint: '',
  stopPolling: null,
  stopTick: null,
  tick: 0,
  sessionAlive: false,
  cursor: null,
  watcher: null,
  ...emptyTaskBoard(),
  hideHeader: false,
  hideTaskList: false,
  header: { room: null, graph: null },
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

function setRoomCursor(key: string, seq: number): void {
  runtime.cursor = { key, seq };
}

function roomCursor(key: string): number | undefined {
  return runtime.cursor?.key === key ? runtime.cursor.seq : undefined;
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

function syncTaskTick($: EngineInterface): void {
  const shouldTick = runtime.sessionAlive && !runtime.hideTaskList && hasAnimatedTasks(runtime);
  if (shouldTick && !runtime.stopTick) {
    const stop = $.clock.every(TASK_TICK_MS, () => {
      if (!runtime.sessionAlive || runtime.hideTaskList || !hasAnimatedTasks(runtime)) {
        if (runtime.stopTick) {
          runtime.stopTick();
          runtime.stopTick = null;
        }
        runtime.tick = 0;
        return;
      }
      runtime.tick += 1;
      void $.ui.invalidate('ui.render');
    });
    runtime.stopTick = toStopFn(stop);
  } else if (!shouldTick && runtime.stopTick) {
    runtime.stopTick();
    runtime.stopTick = null;
    runtime.tick = 0;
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
  runtime.watcher = { key, token };
  // Each await can outlive the room: a refresh can remove it, or start a successor under the same key.
  const owns = () => runtime.sessionAlive && runtime.watcher?.token === token;
  // The events up to this seq are on the task board and in the log: a dropped prompt keeps the cursor,
  // and the next poll answers them again, to submit, not to apply or log a second time.
  let seenThrough = 0;
  // A dropped prompt keeps the cursor, so the next poll answers the same gap marker again.
  let lastGapLine = '';
  try {
    if (seedHistoryOnly && roomCursor(key) === undefined) {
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
      seenThrough = maxSeq;
      if (taskChanged) {
        syncTaskTick($);
        await $.ui.invalidate('ui.render');
        if (!owns()) return;
      }
    }
    while (owns()) {
      const cursor = roomCursor(key) ?? 0;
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
      const current = runtime.room;
      const room =
        current && current.gossip === gossip && current.nickname === nickname ? current : { gossip, nickname };
      const { gap, events: parsed } = splitGap(answer);
      const gapLine = gap ? formatGapLine(room, gap) : '';
      if (gapLine && gapLine !== lastGapLine) {
        await logLine($, gapLine);
        if (!owns()) break;
        lastGapLine = gapLine;
      }
      if (parsed.length === 0) continue;

      const maxSeq = maxSeqOf(parsed, cursor);
      const fresh = parsed.filter((ev) => typeof ev.seq !== 'number' || ev.seq > seenThrough);
      if (applyTaskEvents(runtime, fresh, gossip, nickname)) {
        syncTaskTick($);
        await $.ui.invalidate('ui.render');
        if (!owns()) break;
      }

      const { waking } = splitPolledEvents(parsed, nickname);
      for (const ev of splitPolledEvents(fresh, nickname).notices) {
        // A transcript row is plain text: the line is built from the event's fields, so no
        // markdown backtick of the daemon's `display` shows.
        await logLine($, paintSegments(noticeSegments(ev, room), PLAIN_PAINT));
        if (!owns()) return;
      }
      seenThrough = Math.max(seenThrough, maxSeq);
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
    if (runtime.watcher?.token === token) {
      runtime.watcher = null;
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
function startedBeforeSession(room: RoomEntry): boolean {
  return typeof room.started_at_ms === 'number' && room.started_at_ms < runtime.sessionStartedAt;
}

function syncRoomWatcher($: EngineInterface): void {
  const room = runtime.room;
  const activeKey = room?.gossip && room.nickname ? watcherKey(room) : null;
  if (runtime.watcher && runtime.watcher.key !== activeKey) {
    runtime.watcher = null;
  }
  if (runtime.cursor && runtime.cursor.key !== activeKey) {
    runtime.cursor = null;
  }
  pruneTasks(runtime, new Set(room ? [room.gossip] : []));
  syncTaskTick($);
  if (!runtime.sessionAlive || !room?.nickname || activeKey === null || runtime.watcher) return;
  // An unload of the plugin aborts the pending `$` call of a watcher, and the watcher ends with it.
  watchRoom($, activeKey, room.gossip, room.nickname, startedBeforeSession(room)).catch(() => undefined);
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
 * Refresh the room, 1 run at a time: a run spans several CLI calls, and 2 runs at once would let the
 * slower one write its older room and graph role over the newer. A call while a run is in flight
 * waits for that run.
 */
function refreshRoom($: EngineInterface): Promise<void> {
  if (!runtime.refreshing) {
    runtime.refreshing = refreshRoomOnce($).finally(() => {
      runtime.refreshing = null;
    });
  }
  return runtime.refreshing;
}

async function refreshRoomOnce($: EngineInterface): Promise<void> {
  const res = await runCli($, await sessionArgs($));
  if (!res.ok) {
    return;
  }
  const room = parseSessionRoom(res.stdout ?? '');
  runtime.room = room;
  // Before the meta lookup: a watcher of a room that left must not wake Claude while the lookup runs.
  syncRoomWatcher($);
  const graph = runtime.hideHeader ? null : await readGraph($, room);
  runtime.header = { room, graph };
  const fp = JSON.stringify([room && [room.gossip, room.name, room.peer_count, room.nickname], graph]);
  if (fp !== runtime.lastFingerprint) {
    runtime.lastFingerprint = fp;
    await $.ui.invalidate('ui.render');
  } else if (hideClosedTaskList(runtime, Date.now())) {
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
  if (text || Array.isArray(output)) return text;
  // A result with no text block carries its JSON as structured content, or is that JSON itself.
  return JSON.stringify((output as { structuredContent?: unknown }).structuredContent ?? output);
}

// The input of each gossip call the ToolUse row drew, by tool_use_id, for its ToolResult row, which
// the engine gives no input: capped at TOOL_INPUTS_CAP, the oldest dropped first, cleared at session end.
const TOOL_INPUTS_CAP = 64;
const toolInputs = new Map<string, unknown>();

export function rememberToolInput(toolUseId: string, input: unknown): void {
  toolInputs.delete(toolUseId);
  if (toolInputs.size >= TOOL_INPUTS_CAP) {
    const oldest = toolInputs.keys().next().value;
    if (oldest !== undefined) toolInputs.delete(oldest);
  }
  toolInputs.set(toolUseId, input);
}

export function rememberedToolInputs(): number {
  return toolInputs.size;
}

export function formatAbovePromptText(
  room: RoomEntry | null,
  graph: GraphRole | null = null,
): string | null {
  if (!room) return null;
  const label = formatRoomRef(room, 10);
  const peers = room.peer_count ?? 1;
  const nick = room.nickname ? ` as ${formatNickRef(room.nickname)}` : '';
  const role = graph
    ? ` · ${graph.node}${graph.instance ? ` in graph ${graph.instance}` : ''}`
    : '';
  return `💬 on ${label}${nick} with ${peers} ${peers === 1 ? 'peer' : 'peers'}${role}`;
}

async function readGraph($: EngineInterface, room: RoomEntry | null): Promise<GraphRole | null> {
  if (!room?.nickname) return null;
  const res = await runCli($, ['meta', 'get', '--gossip', room.gossip, '--nickname', room.nickname]);
  return res.ok ? graphRoleOf(parseMetaDocument(res.stdout), room) : null;
}

/** The `/gossip-status` report of the session's room, its roster and meta asked at once. */
async function buildStatusReport($: EngineInterface, room: RoomEntry | null): Promise<string> {
  if (!room) {
    return '💬 not in a gossip.';
  }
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
    await refreshRoom($);
    if (!runtime.stopPolling) {
      const stop = $.clock.every(ROOM_SYNC_INTERVAL_MS, () => {
        refreshRoom($).catch(() => undefined);
      });
      runtime.stopPolling = toStopFn(stop);
    }
    return next(event);
  });

  // The runtime outlives a session (a /clear starts the next in this module): the next session starts
  // empty, so a failed first lookup cannot show the last session's tasks or reuse its cursor.
  on('session.end', async (_$, event, next) => {
    runtime.sessionAlive = false;
    runtime.watcher = null;
    toolInputs.clear();
    runtime.tasks.clear();
    runtime.room = null;
    runtime.header = { room: null, graph: null };
    runtime.lastFingerprint = '';
    runtime.cursor = null;
    if (runtime.stopPolling) {
      runtime.stopPolling();
      runtime.stopPolling = null;
    }
    if (runtime.stopTick) {
      runtime.stopTick();
      runtime.stopTick = null;
    }
    runtime.tick = 0;
    runtime.phase = { kind: 'open' };
    return next(event);
  });

  on('command.run', { command: 'gossip-status' }, async ($) => {
    await refreshRoom($);
    return {
      text: await buildStatusReport($, runtime.room),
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
    const { room, graph } = runtime.header;
    const allTasks = Array.from(runtime.tasks.values());
    const showTasks =
      !runtime.hideTaskList &&
      allTasks.length > 0 &&
      !shouldHideCompletedTasks(runtime, Date.now());
    const showHeader = Boolean(room) && !runtime.hideHeader;
    if (!showHeader && !showTasks) return next(event);
    const { Box, Text } = await $.ui.resolve(event);
    const rows = [];
    if (room && showHeader) {
      const roomLabel = formatRoomRef(room, 10);
      const peers = room.peer_count ?? 1;
      const headerChildren: Array<string | ReturnType<typeof Text>> = [
        '💬 on ',
        Text({ color: INLINE_CODE_COLOR, children: [roomLabel] }),
      ];
      if (room.nickname) {
        headerChildren.push(' as ');
        headerChildren.push(Text({ color: INLINE_CODE_COLOR, children: [formatNickRef(room.nickname)] }));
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
      // One blank row above the list: under the header it parts the two, and with the header hidden it
      // keeps the list off the spinner and tips the engine draws just above the band.
      rows.push(Text({ children: [' '] }));
      // The summary and the overflow footer frame the rows, so both take the fainter `subtle` key:
      // `dimColor` is the gray of the closed rows themselves.
      rows.push(
        Text({ color: 'subtle', children: [formatTaskSummaryHeader(allTasks, { underHeader: showHeader })] }),
      );
      const columns =
        (event.props as { bodyColumns?: number }).bodyColumns ?? event.viewport?.columns ?? 80;
      const { visible, overflowFooter } = selectVisibleTasks(allTasks);
      for (const row of layoutTaskRows(visible, columns, runtime.tick)) {
        const isClosed = row.task.status !== 'open';
        // A closed row stays gray but for its state, which reads at a glance: done green, dropped red.
        const closedColor = row.task.status === 'done' ? 'success' : row.task.status === 'dropped' ? 'error' : undefined;
        // The wave runs over the bar or the state's word alone, so the peer and label read still.
        const band = waveBand(row.task);
        const shimmerNodes = splitShimmerSegments(row.stateShimmer, row.tick).map((seg) =>
          band === 'dim'
            ? Text({ dimColor: seg.lit, children: [seg.text] })
            : Text({ color: seg.lit ? band : undefined, children: [seg.text] }),
        );
        rows.push(
          Text({
            // One row per task: the label is fitted above, and the edge cuts anything wider still.
            wrap: 'truncate-end',
            children: [
              Text({ dimColor: isClosed, children: [row.icon] }),
              Text({ color: INLINE_CODE_COLOR, dimColor: isClosed, children: [row.nick] }),
              ...shimmerNodes,
              Text({ color: closedColor, children: [row.stateRest] }),
              Text({ dimColor: isClosed, children: [row.label] }),
            ],
          }),
        );
      }
      if (overflowFooter) {
        rows.push(Text({ color: 'subtle', children: [overflowFooter] }));
      }
    }
    return Box({
      flexDirection: 'column',
      children: rows,
    });
  });

  on('ui.render', { component: 'ToolUse' }, async ($, event, next) => {
    const { tool_use_id, tool, input, isExpanded } = event.props as {
      tool_use_id: string;
      tool: string;
      input: unknown;
      isExpanded?: boolean;
    };
    if (isGossipToolName(tool)) rememberToolInput(tool_use_id, input);
    // Expanded (ctrl+o, --verbose), the row shows all, as the engine draws it.
    if (!isGossipToolName(tool) || isExpanded) return next(event);
    const { Box, Text } = await $.ui.resolve(event);
    const summary = formatToolSummary(shortToolName(tool), input as Record<string, unknown>, null);
    return Box({
      flexDirection: 'row',
      children: [Text({ dimColor: true, children: [summary] })],
    });
  });

  on('ui.render', { component: 'ToolResult' }, async ($, event, next) => {
    const { tool_use_id, tool, output, isErrored, isExpanded } = event.props as {
      tool_use_id: string;
      tool: string;
      output: unknown;
      isErrored: boolean;
      isExpanded?: boolean;
    };
    if (!isGossipToolName(tool) || isExpanded) return next(event);
    const { Box, Text } = await $.ui.resolve(event);
    const text = toolResultText(output);
    const input = (toolInputs.get(tool_use_id) ?? null) as Record<string, unknown> | null;
    const line = isErrored
      ? Text({ color: 'error', children: [`✗ ${formatToolSummary(shortToolName(tool), input, null)}: ${text.split('\n')[0] ?? ''}`] })
      : Text({ color: 'cyan', children: [`✓ ${formatToolSummary(shortToolName(tool), input, text)}`] });
    return Box({ flexDirection: 'row', children: [line] });
  });
}

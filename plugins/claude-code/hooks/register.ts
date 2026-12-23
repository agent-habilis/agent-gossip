import type { EngineInterface, On } from 'claude-code';

import {
  TASK_TICK_MS,
  type GraphRole,
  type RoomEntry,
  type SurfacedEvent,
  type TaskBoard,
  type TrackedTask,
  agentGossipBin,
  emptyTaskBoard,
  noticeSegments,
  paintSegments,
  formatGapLine,
  formatNickRef,
  graphName,
  formatPushPrompt,
  formatRoomRef,
  formatTaskSummaryHeader,
  formatToolSummary,
  toolResultText,
  layoutTaskRows,
  hasAnimatedTasks,
  waveBand,
  hideClosedTaskList,
  isHiddenByEnv,
  parseSessionRoom,
  pruneTasks,
  syncTaskBoard,
  selectVisibleTasks,
  shouldHideCompletedTasks,
  splitShimmerSegments,
  syncRefreshed,
  watcherKey,
  ackArgs,
  readWatchAnswer,
  type RunCli,
  watchArgs,
  statusReport,
} from './gossip-core';

const PLAIN_PAINT = { ref: (text: string) => text, code: (text: string) => text };

// While the session is in no room, a slow check finds one joined from outside the agent's tools (the
// terminal command of a protected join, a CLI join). A watched room needs no timer: its watch answers.
const ROOM_CHECK_INTERVAL_MS = 15000;
// The theme key Claude Code draws inline code in, so a room or nickname above the prompt
// has the same color as the one the model prints in its reply.
const INLINE_CODE_COLOR = 'permission';
const CLI_TIMEOUT_MS = 8000;
// A watch parks up to one daemon park (~60 s); past this the call is stuck, and the loop retries.
const LONG_POLL_TIMEOUT_MS = 70000;
const LONG_POLL_RETRY_DELAY_MS = 1000;
/** The gossip tools whose result changes the room or the agent's role. */
const ROOM_TOOLS = new Set(['create_gossip', 'join_gossip', 'topic_gossip', 'leave_gossip', 'apply_meta_merge']);
// Claude Code names a plugin's MCP tool `mcp__plugin_<plugin>_<server>__<tool>`: `.mcp.json` names the server `mcp`.
const GOSSIP_TOOL_PREFIX = 'mcp__plugin_gossip_mcp__';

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
  /** The one run queued behind `refreshing`, shared by every call made while it runs. */
  nextRefresh: Promise<void> | null;
}

interface HeaderSnapshot {
  room: RoomEntry | null;
  /** This agent's role in a graph, as the daemon records it. */
  graph: GraphRole | null;
}

const runtime: RuntimeState = {
  room: null,
  lastFingerprint: '',
  stopPolling: null,
  stopTick: null,
  tick: 0,
  sessionAlive: false,
  watcher: null,
  ...emptyTaskBoard(),
  hideHeader: false,
  hideTaskList: false,
  header: { room: null, graph: null },
  refreshing: null,
  nextRefresh: null,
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

async function watchRoom($: EngineInterface, key: string, gossip: string, nickname: string): Promise<void> {
  const token = Symbol(key);
  runtime.watcher = { key, token };
  // Each await can outlive the room: a refresh can remove it, or start a successor under the same key.
  const owns = () => runtime.sessionAlive && runtime.watcher?.token === token;
  const target = { gossip, nickname };
  try {
    // The daemon keeps what this session read: a watch serves what it has not confirmed, each shown event
    // once unless it is a turn still to deliver, so the loop holds no cursor of its own.
    while (owns()) {
      const res = await runCli($, watchArgs(target), LONG_POLL_TIMEOUT_MS);
      if (!owns()) break;
      const batch = res.ok ? readWatchAnswer(res.stdout, nickname) : null;
      if (batch === null) {
        // The daemon may have died with no shutdown answer: the refresh ends this watcher when its room is
        // gone or replaced, and a room still there is watched again.
        void refreshRoom($);
        await $.clock.sleep(LONG_POLL_RETRY_DELAY_MS);
        continue;
      }
      if (batch.shutdown) {
        // The room ended: the refresh finds no room, and the slow check takes over.
        void refreshRoom($);
        break;
      }
      const current = runtime.room;
      const room =
        current && current.gossip === gossip && current.nickname === nickname ? current : { gossip, nickname };
      if (batch.gap) {
        await logLine($, formatGapLine(room, batch.gap), owns);
        if (!owns()) break;
      }
      if (batch.tasks && syncTaskBoard(runtime, batch.tasks, gossip)) {
        syncTaskTick($);
        await $.ui.invalidate('ui.render');
        if (!owns()) break;
      }
      for (const ev of batch.notices) {
        // A transcript row is plain text: the line is built from the event's fields, so no
        // markdown backtick of the daemon's `display` shows.
        await logLine($, paintSegments(noticeSegments(ev, room), PLAIN_PAINT), owns);
        if (!owns()) return;
      }
      if (batch.roomChanged) void refreshRoom($);
      if (!batch.gap && batch.fresh.length === 0 && batch.waking.length === 0) {
        // A quiet park, or a watch another one replaced. The refresh keeps the header and the closing
        // task list current; the pause keeps a daemon that answers at once from spinning the loop.
        void refreshRoom($);
        await $.clock.sleep(LONG_POLL_RETRY_DELAY_MS);
        continue;
      }
      const text = formatPushPrompt(room, batch.waking);
      if (!text) {
        if (batch.ackWithoutTurn) await runCli($, ackArgs(target, batch.through));
        continue;
      }
      await $.ui.invalidate('ui.render');
      if (!owns()) break;
      // The daemon marks the batch read only on the ack: a dropped or failed submit leaves it pending,
      // and the next watch serves it again.
      let entered = false;
      try {
        const result = await $.prompt.submit({ text });
        entered = result.drop === undefined;
      } catch {
        entered = false;
      }
      if (!owns()) break;
      if (entered) {
        await runCli($, ackArgs(target, batch.through));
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

/**
 * Write a line to the log and to the transcript, without waking Claude. `owns` is asked again between
 * the two: a watcher that a refresh revoked while the log was written leaves the transcript to its
 * successor.
 */
async function logLine($: EngineInterface, line: string, owns: () => boolean): Promise<void> {
  await $.ui.log(line);
  if (!owns()) return;
  await $.session.append({
    message: { type: 'system', content: [{ type: 'text', text: line }] },
  });
}

function syncRoomWatcher($: EngineInterface): void {
  const room = runtime.room;
  const activeKey = room?.gossip && room.nickname ? watcherKey(room) : null;
  if (runtime.watcher && runtime.watcher.key !== activeKey) {
    runtime.watcher = null;
  }
  if (room?.tasks) syncTaskBoard(runtime, room.tasks, room.gossip);
  pruneTasks(runtime, new Set(room ? [room.gossip] : []));
  syncTaskTick($);
  if (!runtime.sessionAlive || !room?.nickname || activeKey === null || runtime.watcher) return;
  // An unload of the plugin aborts the pending `$` call of a watcher, and the watcher ends with it.
  watchRoom($, activeKey, room.gossip, room.nickname).catch(() => undefined);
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
 * waits for one more run after it, since the run in flight may have read the room before the change
 * that asked for this one.
 */
function refreshRoom($: EngineInterface): Promise<void> {
  if (runtime.refreshing) {
    runtime.nextRefresh ??= runtime.refreshing.catch(() => undefined).then(() => {
      runtime.nextRefresh = null;
      return refreshRoom($);
    });
    return runtime.nextRefresh;
  }
  runtime.refreshing = refreshRoomOnce($).finally(() => {
    runtime.refreshing = null;
  });
  return runtime.refreshing;
}

async function refreshRoomOnce($: EngineInterface): Promise<void> {
  const res = await runCli($, await sessionArgs($));
  if (!res.ok) {
    return;
  }
  const room = parseSessionRoom(res.stdout ?? '');
  runtime.room = room;
  syncRoomWatcher($);
  const graph = runtime.hideHeader ? null : (room?.graph ?? null);
  runtime.header = { room, graph };
  const fp = JSON.stringify([room && [room.gossip, room.name, room.peer_count, room.nickname], graph, room?.tasks ?? null]);
  if (fp !== runtime.lastFingerprint) {
    runtime.lastFingerprint = fp;
    await $.ui.invalidate('ui.render');
  } else if (hideClosedTaskList(runtime, Date.now())) {
    await $.ui.invalidate('ui.render');
  }
}

export function isGossipToolName(name: unknown): name is string {
  return typeof name === 'string' && name.startsWith(GOSSIP_TOOL_PREFIX);
}

/** The server's own name of a gossip tool: Claude Code's prefix taken off. */
export function shortToolName(name: string): string {
  return name.startsWith(GOSSIP_TOOL_PREFIX) ? name.slice(GOSSIP_TOOL_PREFIX.length) : name;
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
  const name = graph ? graphName(graph) : undefined;
  const role = graph ? ` · ${graph.node}${name ? ` in graph ${name}` : ''}` : '';
  return `💬 on ${label}${nick} with ${peers} ${peers === 1 ? 'peer' : 'peers'}${role}`;
}

/** The binary's stdout, or `null` when the call failed: the shared lookups of gossip-core take it. */
function cliRunner($: EngineInterface): RunCli {
  return async (args) => {
    const res = await runCli($, args);
    return res.ok ? (res.stdout ?? null) : null;
  };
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
    await refreshRoom($);
    if (!runtime.stopPolling) {
      const stop = $.clock.every(ROOM_CHECK_INTERVAL_MS, () => {
        if (runtime.watcher) return;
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

  // A gossip tool that joins, leaves or changes the agent's meta changes the header: refresh it now, not
  // at the next slow check.
  on('tool.call', async ($, event, next) => {
    const result = await next(event);
    if (isGossipToolName(event.tool) && ROOM_TOOLS.has(shortToolName(event.tool))) {
      refreshRoom($).catch(() => undefined);
    }
    return result;
  });

  on('command.run', { command: 'gossip-status' }, async ($) => {
    await refreshRoom($);
    return {
      text: await statusReport(cliRunner($), runtime.room),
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
        const name = graphName(graph);
        if (name) {
          headerChildren.push(' in graph ');
          headerChildren.push(Text({ color: INLINE_CODE_COLOR, children: [name] }));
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
        // A closed row stays gray but for its state, which reads at a glance: done green, ended red.
        const closedColor = row.task.status === 'done' ? 'success' : row.task.status === 'ended' ? 'error' : undefined;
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

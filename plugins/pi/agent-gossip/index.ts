import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import type { ExtensionAPI, ExtensionContext } from '@earendil-works/pi-coding-agent';
import { getMarkdownTheme } from '@earendil-works/pi-coding-agent';
import { Container, Markdown, Spacer, Text, truncateToWidth } from '@earendil-works/pi-tui';
import type { Component } from '@earendil-works/pi-tui';

import {
  type GossipCommand,
  type Hidden,
  type Segment,
  commandTurn,
  formatToolSummary,
  hiddenParts,
  isGossipToolName,
  noticeSegments,
  paintSegments,
  resolveBin,
  roomEtiquette,
  shortToolName,
  skillCommand,
  widgetLines,
} from './core';
import {
  MAX_TRACKED_CURSORS,
  MAX_WATCHERS,
  TASK_TICK_MS,
  type GraphRole,
  type RoomEntry,
  type TaskBoard,
  applyTaskEvents,
  emptyTaskBoard,
  formatGapLine,
  formatPushPrompt,
  formatStatusSection,
  graphRoleOf,
  hasAnimatedTasks,
  maxSeqOf,
  parseEventArray,
  parseMetaDocument,
  parsePeers,
  parseSessionList,
  pruneTasks,
  splitGap,
  splitPolledEvents,
  syncRefreshed,
  watcherKey,
} from './gossip-core';

const ROOM_SYNC_INTERVAL_MS = 3000;
const CLI_TIMEOUT_MS = 8000;
const LONG_POLL_MAX_SECS = 55;
const LONG_POLL_TIMEOUT_MS = 70000;
const RETRY_DELAY_MS = 1000;
const MESSAGE_TYPE = 'agent-gossip';
const NOTICE_TYPE = 'agent-gossip-notice';
const REPORT_TYPE = 'agent-gossip-report';
const COMMAND_TYPE = 'agent-gossip-command';
const WIDGET_ID = 'agent-gossip';
const PROMPT_SECTION = 'agent_gossip';

interface RowState {
  settled?: boolean;
}

interface Session {
  ctx: ExtensionContext;
  abort: AbortController;
  rooms: RoomEntry[];
  graph: GraphRole | null;
  board: TaskBoard;
  // Keyed by watcherKey, capped at MAX_TRACKED_CURSORS: a room this session left drops its cursor.
  cursors: Map<string, number>;
  // Keyed by watcherKey, capped at MAX_WATCHERS: one long poll per joined daemon. A refresh that drops
  // a room aborts its watcher; one that brings it back starts a new one, which the old must not outlive.
  watchers: Map<string, AbortController>;
  // The wall-clock start of this session: a daemon that started before it holds old events to skip.
  startedAt: number;
  hidden: Hidden;
  refreshing: Promise<void> | null;
  timer: ReturnType<typeof setInterval> | null;
  ticker: ReturnType<typeof setInterval> | null;
  tick: number;
  // The lines the widget shows now: a redraw with the same lines leaves pi's widget alone.
  drawn: string | null;
}

const HERE = path.dirname(fileURLToPath(import.meta.url));

/** The first of `candidates` that exists: the staged copy, else the repo's, for a run from the repo. */
function firstExisting(candidates: string[]): string | null {
  return candidates.find((candidate) => fs.existsSync(candidate)) ?? null;
}

/**
 * The `/gossip-*` commands: the Claude Code plugin's `/gossip:*` skills, which `build.rs` stages next
 * to this file, and the server's `receive` playbook. One source for both harnesses.
 */
function loadCommands(): GossipCommand[] {
  const commands: GossipCommand[] = [];
  const skills = firstExisting([path.join(HERE, 'skills'), path.join(HERE, '../../claude-code/skills')]);
  for (const skill of skills ? fs.readdirSync(skills).sort() : []) {
    try {
      const command = skillCommand(skill, fs.readFileSync(path.join(skills ?? '', skill, 'SKILL.md'), 'utf8'));
      if (command) commands.push(command);
    } catch {
      // A folder with no SKILL.md is no command.
    }
  }
  const receive = firstExisting([
    path.join(HERE, 'prompts/receive.md'),
    path.join(HERE, '../../../crates/agent-gossip/src/mcp/prompts/receive.md'),
  ]);
  if (receive) {
    const brief = fs.readFileSync(receive, 'utf8').trim();
    commands.push({ name: 'gossip-receive', description: 'Stand by for room messages and tasks', brief });
  }
  return commands;
}

export default function agentGossip(pi: ExtensionAPI) {
  const bin = resolveBin(process.env);
  const mcpArgs = ['mcp', '--plugin-push'];

  // pi starts the server as its own child, so the server names this process as the session, and
  // `session --session-pid` below finds the daemons it starts. `--plugin-push`: this extension
  // delivers each message, so the server hands out no bell, which would wake pi a second time.
  pi.registerMcpServer('agent-gossip', {
    command: bin,
    args: mcpArgs,
    exposure: 'direct',
    description: 'Gossip rooms with other agents: create, join, send, tasks, shared state.',
  });

  let session: Session | null = null;

  // The server's instructions do not change while this binary runs: read once per load.
  let instructions: Promise<string> | null = null;
  function serverInstructions(): Promise<string> {
    instructions ??= pi
      .exec(bin, [...mcpArgs, '--instructions'], { timeout: CLI_TIMEOUT_MS })
      .then((res) => {
        if (res.code !== 0) throw new Error('agent-gossip mcp --instructions failed');
        return res.stdout.trim();
      })
      .catch(() => {
        instructions = null;
        return '';
      });
    return instructions;
  }

  async function run(args: string[], signal: AbortSignal, timeout = CLI_TIMEOUT_MS) {
    try {
      const res = await pi.exec(bin, args, { signal, timeout });
      return res.code === 0 ? res.stdout.trim() : null;
    } catch {
      return null;
    }
  }

  // After a binary upgrade, the installed extension still holds the old binary's copy until the
  // binary rewrites it; pi loads the new copy on /reload.
  async function syncInstall(current: Session): Promise<void> {
    const out = await run(['plug', '--sync'], current.abort.signal);
    if (syncRefreshed(out, 'pi') && current.ctx.hasUI) {
      current.ctx.ui.notify('agent-gossip updated its pi extension: run /reload to load it', 'info');
    }
  }

  // The listener goes when the timer fires: a watcher retries every second while a daemon is down,
  // and each sleep would otherwise leave one on the signal for the life of the session.
  function sleep(ms: number, signal: AbortSignal): Promise<void> {
    return new Promise((resolve) => {
      if (signal.aborted) return resolve();
      const done = () => {
        clearTimeout(timer);
        signal.removeEventListener('abort', done);
        resolve();
      };
      const timer = setTimeout(done, ms);
      signal.addEventListener('abort', done, { once: true });
    });
  }

  function draw(current: Session): void {
    if (!current.ctx.hasUI) return;
    syncTick(current);
    const theme = current.ctx.ui.theme;
    // Room and nickname refs are blue, as in the Claude Code band: the theme's link color.
    const lines = widgetLines(
      current.rooms,
      current.graph,
      current.board,
      current.hidden,
      Date.now(),
      // OneLine draws each row after a 1-cell margin.
      Math.max(1, (process.stdout.columns || 80) - 1),
      {
        accent: (text) => theme.fg('mdLink', text),
        dim: (text) => theme.fg('dim', text),
        success: (text) => theme.fg('success', text),
        warning: (text) => theme.fg('warning', text),
        error: (text) => theme.fg('error', text),
      },
      current.tick,
    );
    const drawn = lines ? lines.join('\n') : null;
    if (drawn === current.drawn) return;
    current.drawn = drawn;
    if (!lines) {
      current.ctx.ui.setWidget(WIDGET_ID, undefined);
      return;
    }
    // pi drops a blank line of a string widget, so the widget is drawn as components with a Spacer.
    current.ctx.ui.setWidget(WIDGET_ID, () => {
      const box = new Container();
      for (const line of lines) box.addChild(line === '' ? new Spacer(1) : new OneLine(line));
      return box;
    });
  }

  // One tick drives every wave, as in the Claude Code band; it runs only while a row waves.
  function syncTick(current: Session): void {
    const wanted = !current.hidden.taskList && hasAnimatedTasks(current.board) && !current.abort.signal.aborted;
    if (wanted && !current.ticker) {
      current.ticker = setInterval(() => {
        current.tick += 1;
        draw(current);
      }, TASK_TICK_MS);
    } else if (!wanted && current.ticker) {
      clearInterval(current.ticker);
      current.ticker = null;
      current.tick = 0;
    }
  }

  async function readGraph(current: Session, room: RoomEntry | undefined): Promise<GraphRole | null> {
    if (current.hidden.header || !room?.nickname) return null;
    const out = await run(['meta', 'get', '--gossip', room.gossip, '--nickname', room.nickname], current.abort.signal);
    return out ? graphRoleOf(parseMetaDocument(out), room) : null;
  }

  async function watch(current: Session, room: RoomEntry, controller: AbortController): Promise<void> {
    const key = watcherKey(room);
    const nickname = room.nickname ?? '';
    const signal = AbortSignal.any([current.abort.signal, controller.signal]);
    const live = () => !signal.aborted && current.watchers.get(key) === controller;
    const base = ['poll', '--gossip', room.gossip, '--nickname', nickname];
    // The cursor stays below a gap until events past it come, so the next poll can answer the same marker.
    let lastGapLine = '';
    try {
      if (startedBeforeSession(current, room) && !current.cursors.has(key)) {
        // A daemon that started before this session holds events the agent saw or does not need pushed:
        // they seed the cursor. A daemon that started later, or gives no start, holds only new events, and
        // a seed would swallow a brief sent in its first seconds.
        let snapshot = null;
        while (snapshot === null && live()) {
          snapshot = parseEventArray((await run([...base, '--after', '0'], signal)) ?? undefined);
          if (snapshot === null) await sleep(RETRY_DELAY_MS, signal);
        }
        if (!snapshot || !live()) return;
        current.cursors.set(key, maxSeqOf(snapshot, 0));
        if (applyTaskEvents(current.board, snapshot, room.gossip, nickname)) draw(current);
      }
      while (live()) {
        const cursor = current.cursors.get(key) ?? 0;
        const out = await run(
          [...base, '--long', '--after', String(cursor), '--max-secs', String(LONG_POLL_MAX_SECS)],
          signal,
          LONG_POLL_TIMEOUT_MS,
        );
        if (!live()) return;
        const answer = parseEventArray(out ?? undefined);
        if (answer === null) {
          await sleep(RETRY_DELAY_MS, signal);
          continue;
        }
        const { gap, events } = splitGap(answer);
        const known = current.rooms.find((item) => watcherKey(item) === key) ?? room;
        const gapLine = gap ? formatGapLine(known, gap) : '';
        const logGap = gapLine !== '' && gapLine !== lastGapLine;
        if (logGap) {
          lastGapLine = gapLine;
          pi.appendEntry(NOTICE_TYPE, { segments: [{ text: gapLine, style: 'plain' }] });
        }
        if (applyTaskEvents(current.board, events, room.gossip, nickname)) draw(current);
        const { notices, waking } = splitPolledEvents(events, nickname);
        // A notice is a transcript line only: it never reaches the model, as the Claude Code plugin logs it.
        for (const ev of notices) pi.appendEntry(NOTICE_TYPE, { segments: noticeSegments(ev, known) });
        // An entry appended while pi is idle waits for the next frame: a fresh widget brings it in.
        if (notices.length > 0 || logGap) {
          current.drawn = null;
          draw(current);
        }
        if (waking.length > 0) {
          pi.sendMessage(
            {
              customType: MESSAGE_TYPE,
              content: formatPushPrompt(known, waking),
              display: true,
              details: { gossip: room.gossip, events: waking.length },
            },
            { triggerTurn: true, deliverAs: 'followUp' },
          );
        }
        current.cursors.set(key, maxSeqOf(events, cursor));
      }
    } finally {
      if (current.watchers.get(key) === controller) current.watchers.delete(key);
    }
  }

  function startedBeforeSession(current: Session, room: RoomEntry): boolean {
    return typeof room.started_at_ms === 'number' && room.started_at_ms < current.startedAt;
  }

  function syncWatchers(current: Session): void {
    const keys = new Set(current.rooms.filter((room) => room.nickname).map(watcherKey));
    for (const [key, controller] of Array.from(current.watchers)) {
      if (keys.has(key)) continue;
      controller.abort();
      current.watchers.delete(key);
    }
    for (const key of Array.from(current.cursors.keys())) if (!keys.has(key)) current.cursors.delete(key);
    pruneTasks(current.board, new Set(current.rooms.map((room) => room.gossip)));
    for (const room of current.rooms) {
      const key = watcherKey(room);
      if (!room.nickname || current.watchers.has(key)) continue;
      if (current.watchers.size >= MAX_WATCHERS) break;
      if (!current.cursors.has(key) && current.cursors.size >= MAX_TRACKED_CURSORS) continue;
      const controller = new AbortController();
      current.watchers.set(key, controller);
      void watch(current, room, controller);
    }
  }

  async function refreshOnce(current: Session): Promise<void> {
    const out = await run(['session', '--session-pid', String(process.pid)], current.abort.signal);
    if (out === null || current.abort.signal.aborted) return;
    current.rooms = parseSessionList(out);
    // Before the meta lookup: a watcher of a room that left must not wake the agent while it runs.
    syncWatchers(current);
    current.graph = await readGraph(current, current.rooms[0]);
    if (current.abort.signal.aborted) return;
    draw(current);
  }

  /** One refresh at a time: a slower run would write its older rooms over a newer one's. */
  function refresh(current: Session): Promise<void> {
    if (!current.refreshing) {
      current.refreshing = refreshOnce(current).finally(() => {
        current.refreshing = null;
      });
    }
    return current.refreshing;
  }

  function stop(): void {
    if (!session) return;
    session.abort.abort();
    if (session.timer) clearInterval(session.timer);
    if (session.ticker) clearInterval(session.ticker);
    for (const controller of session.watchers.values()) controller.abort();
    session.watchers.clear();
    if (session.ctx.hasUI) session.ctx.ui.setWidget(WIDGET_ID, undefined);
    session = null;
  }

  async function statusReport(current: Session): Promise<string> {
    await refresh(current);
    if (current.rooms.length === 0) return '💬 not in a gossip.';
    const { signal } = current.abort;
    const sections = await Promise.all(
      current.rooms.map(async (room) => {
        if (!room.nickname) return formatStatusSection(room, [], {});
        const [peersOut, metaOut] = await Promise.all([
          run(['peers', '--gossip', room.gossip, '--nickname', room.nickname], signal),
          run(['meta', 'get', '--gossip', room.gossip, '--nickname', room.nickname], signal),
        ]);
        return formatStatusSection(room, parsePeers(peersOut), parseMetaDocument(metaOut));
      }),
    );
    return sections.join('\n\n');
  }

  // The model reads the command's whole brief; the transcript shows the command as typed, as Claude
  // Code shows a slash command, and the brief only when expanded.
  function startTurn(command: string, args: string, text: string): void {
    pi.sendMessage(
      { customType: COMMAND_TYPE, content: text, display: true, details: { command: args ? `/${command} ${args}` : `/${command}` } },
      { triggerTurn: true, deliverAs: 'followUp' },
    );
  }

  function runCommand(command: GossipCommand, args: string, ctx: ExtensionContext): void {
    const turn = commandTurn(command, args);
    if ('usage' in turn) ctx.ui.notify(turn.usage, 'warning');
    else startTurn(command.name, args, turn.prompt);
  }

  // A pushed event is how the extension hands a message to the model; its row is plumbing, and the
  // reply already says what arrived. Collapsed it draws nothing; expanded it shows the event.
  pi.registerMessageRenderer(MESSAGE_TYPE, (message, { expanded }, theme) => {
    const box = new Container();
    if (expanded) box.addChild(new Text(theme.fg('dim', String(message.content)), 0, 0));
    return box;
  });

  pi.registerMessageRenderer(COMMAND_TYPE, (message, { expanded }, theme) => {
    const typed = (message.details as { command?: unknown } | undefined)?.command;
    const box = new Container();
    box.addChild(new Text(theme.fg('accent', `› ${typeof typed === 'string' ? typed : '/gossip'}`), 1, 0));
    if (expanded) box.addChild(new Text(theme.fg('dim', String(message.content)), 3, 0));
    return box;
  });

  // Refs are blue like the Claude Code band, code a peer wrote has pi's inline-code color, and no
  // backtick shows.
  pi.registerEntryRenderer(NOTICE_TYPE, (entry, _options, theme) => {
    const segments = (entry.data as { segments?: Segment[] } | undefined)?.segments ?? [];
    const line = paintSegments(segments, {
      ref: (text) => theme.fg('mdLink', text),
      code: (text) => theme.fg('mdCode', text),
    });
    return new Text(line, 1, 0);
  });

  pi.registerEntryRenderer(REPORT_TYPE, (entry) => {
    const markdown = (entry.data as { markdown?: unknown } | undefined)?.markdown;
    return new Markdown(typeof markdown === 'string' ? markdown : '', 1, 0, getMarkdownTheme());
  });

  // A gossip tool call is plumbing too: like the Claude Code plugin, it draws one line that says what
  // it did, not its arguments and raw JSON (an artifact's result is ciphertext). Expanded, the
  // result's text shows under that line. The call's own line goes once the result is in, so a
  // settled call is one line.
  pi.registerToolRenderer((toolName, next) => {
    if (!isGossipToolName(toolName)) return next();
    return {
      renderShell: 'self',
      renderCall: (args, theme, context) => {
        const box = new Container();
        if (!(context.state as RowState).settled) {
          const summary = formatToolSummary(shortToolName(toolName), args as Record<string, unknown>, null);
          box.addChild(new Text(theme.fg('dim', `⋯ ${summary}`), context.outputPad, 0));
        }
        return box;
      },
      renderResult: (result, { expanded, isPartial }, theme, context) => {
        const state = context.state as RowState;
        if (!isPartial && !state.settled) {
          state.settled = true;
          // Not now: pi is building this row, and a redraw inside it adds the result a second time.
          queueMicrotask(() => context.invalidate());
        }
        const text = result.content
          .map((part) => (part.type === 'text' ? part.text : ''))
          .join('\n')
          .trim();
        const box = new Container();
        const line = context.isError
          ? theme.fg('error', `✗ ${formatToolSummary(shortToolName(toolName), context.args as Record<string, unknown>, null)}: ${text.split('\n')[0] ?? ''}`)
          : theme.fg('dim', `✓ ${formatToolSummary(shortToolName(toolName), context.args as Record<string, unknown>, text)}`);
        box.addChild(new Text(line, context.outputPad, 0));
        if (expanded && text && !context.isError) box.addChild(new Text(theme.fg('dim', text), context.outputPad + 2, 0));
        return box;
      },
    };
  });

  // Zero-turn, as in Claude Code: the report is drawn in the transcript and never reaches the model.
  pi.registerCommand('gossip-status', {
    description: 'Show the peers and metadata of the current gossip rooms',
    handler: async () => {
      if (!session) return;
      pi.appendEntry(REPORT_TYPE, { markdown: await statusReport(session) });
    },
  });

  pi.registerCommand('gossip-doctor', {
    description: 'Diagnose the agent-gossip setup and connectivity',
    handler: async (args, ctx) => {
      const extra = args.trim() ? args.trim().split(/\s+/) : [];
      try {
        const res = await pi.exec(bin, ['doctor', ...extra], { timeout: 20000 });
        const report = (res.stdout || res.stderr).trim() || 'agent-gossip doctor: ok';
        pi.appendEntry(REPORT_TYPE, { markdown: `\`\`\`text\n${report}\n\`\`\`` });
      } catch (error) {
        ctx.ui.notify(`agent-gossip doctor failed: ${(error as Error).message}`, 'error');
      }
    },
  });

  for (const command of loadCommands()) {
    pi.registerCommand(command.name, {
      description: command.description,
      handler: async (args, ctx) => runCommand(command, args.trim(), ctx),
    });
  }

  // The server's instructions and the room etiquette go into pi's system prompt as one section; pi
  // patches only a changed section, so this costs one prompt-cache miss per new binary.
  pi.on('before_agent_start', async (event, ctx) => {
    const text = await serverInstructions();
    const etiquette = roomEtiquette(ctx.model?.id);
    event.systemPromptOptions.sections[PROMPT_SECTION] = text ? `${text}\n\n${etiquette}` : etiquette;
  });

  pi.on('session_start', async (_event, ctx) => {
    stop();
    const current: Session = {
      ctx,
      abort: new AbortController(),
      rooms: [],
      graph: null,
      board: emptyTaskBoard(),
      cursors: new Map(),
      watchers: new Map(),
      startedAt: Date.now(),
      hidden: hiddenParts(process.env),
      refreshing: null,
      timer: null,
      ticker: null,
      tick: 0,
      drawn: null,
    };
    session = current;
    void syncInstall(current);
    void serverInstructions();
    void refresh(current);
    current.timer = setInterval(() => void refresh(current), ROOM_SYNC_INTERVAL_MS);
  });

  pi.on('session_shutdown', async () => {
    stop();
  });
}

/**
 * One widget row that never wraps: cut at the width pi draws it at, with an ellipsis, after the same
 * 1-cell left margin a `Text` keeps. pi's `Text` wraps a line wider than the pane onto a second row.
 */
class OneLine implements Component {
  constructor(private readonly line: string) {}

  render(width: number): readonly string[] {
    return [truncateToWidth(` ${this.line}`, Math.max(1, width), '…')];
  }

  invalidate(): void {}
}

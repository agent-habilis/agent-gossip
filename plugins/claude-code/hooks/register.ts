import type { EngineInterface, On } from 'claude-code';

const PANE_ID = 'agent-gossip';
const ROOM_SYNC_INTERVAL_MS = 3000;
const CLI_TIMEOUT_MS = 8000;
const LONG_POLL_MAX_SECS = 55;
const LONG_POLL_TIMEOUT_MS = 70000;
const LONG_POLL_RETRY_DELAY_MS = 1000;
const GOSSIP_TOOL_PREFIX = 'mcp__agent-gossip__';
const PUSH_PREFIX = '[agent-gossip push · ';
const MAX_TRACKED_CURSORS = 64;
const MAX_WATCHERS = 64;

type TabName = 'active' | 'discover' | 'peers';
const TABS: readonly TabName[] = ['active', 'discover', 'peers'];
const TAB_STATE = { plugin: 'agent-gossip', key: 'tab' } as const;
const FILTER_STATE = { plugin: 'agent-gossip', key: 'filter' } as const;

export interface RoomEntry {
  gossip: string;
  name?: string;
  nickname?: string;
  peer_count?: number;
  peers?: number;
  password?: boolean;
}

export interface PeerEntry {
  nickname: string;
  quiet?: boolean;
}

export interface SurfacedEvent {
  seq?: number;
  event?: string;
  type?: string;
  author?: string;
  display?: string;
  body?: string;
  text?: string;
  visible?: boolean;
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
  discoverBusy: boolean;
  sessionAlive: boolean;
  quickMessage: string;
  selectedGossip: string | null;
  lastError: string;
  lastSeqByGossip: Map<string, number>;
  activeWatchers: Map<string, boolean>;
}

const runtime: RuntimeState = {
  rooms: [],
  discovered: [],
  peers: [],
  lastFingerprint: '',
  stopPolling: null,
  discoverBusy: false,
  sessionAlive: false,
  quickMessage: '',
  selectedGossip: null,
  lastError: '',
  lastSeqByGossip: new Map(),
  activeWatchers: new Map(),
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

const PUSHABLE_EVENTS = new Set([
  'message',
  'task',
  'task_message',
  'presence',
  'peer_timeout',
  'peer_return',
  'task_timeout',
  'task_overdue',
]);

function setRoomCursor(gossip: string, seq: number): void {
  if (!runtime.lastSeqByGossip.has(gossip) && runtime.lastSeqByGossip.size >= MAX_TRACKED_CURSORS) {
    const oldest = runtime.lastSeqByGossip.keys().next().value;
    if (oldest !== undefined) {
      runtime.lastSeqByGossip.delete(oldest);
    }
  }
  runtime.lastSeqByGossip.set(gossip, seq);
}

export function filterPushableEvents(
  events: SurfacedEvent[],
  ownNickname: string | undefined,
): SurfacedEvent[] {
  return events.filter((ev) => {
    if (ev.visible === false) return false;
    if (ownNickname && ev.author === ownNickname) return false;
    if (ev.event && !PUSHABLE_EVENTS.has(ev.event)) return false;
    return Boolean(ev.display || ev.body || ev.text);
  });
}

function formatRoomRef(room: { name?: string; gossip?: string }, maxLen = 12): string {
  return `#${room.name || truncate(room.gossip || '', maxLen)}`;
}

function formatNickRef(nickname: string | undefined): string {
  return `<${nickname || 'peer'}>`;
}

export function formatPushPrompt(room: RoomEntry, events: SurfacedEvent[]): string {
  const label = formatRoomRef(room);
  const lines = events.map((ev) => {
    if (ev.display) return ev.display;
    const who = ev.author ? `${formatNickRef(ev.author)}: ` : '';
    return `${who}${ev.body ?? ev.text ?? ''}`;
  });
  return [
    `${PUSH_PREFIX}${label} (${room.gossip})]`,
    ...lines,
    '',
    'New incoming gossip event(s) pushed automatically. Respond or act if needed using the agent-gossip MCP tools (no need to poll).',
  ].join('\n');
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
      for (const ev of parsed) {
        if (typeof ev.seq === 'number' && ev.seq > maxSeq) {
          maxSeq = ev.seq;
        }
      }
      setRoomCursor(gossip, maxSeq);

      const inbound = filterPushableEvents(parsed, nickname);
      if (inbound.length === 0) continue;

      const room =
        runtime.rooms.find((item) => item.gossip === gossip) ?? { gossip, nickname };
      await $.ui.invalidate('ui.render');
      await $.prompt.submit({
        text: formatPushPrompt(room, inbound),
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
  return name.startsWith(GOSSIP_TOOL_PREFIX) || name.startsWith('agent-gossip:');
}

export function shortToolName(name: unknown): string {
  if (typeof name !== 'string') return '';
  if (name.startsWith(GOSSIP_TOOL_PREFIX)) {
    return name.slice(GOSSIP_TOOL_PREFIX.length);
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
  return `● gossip: ${label}${extra} (${peers} ${peers === 1 ? 'peer' : 'peers'}) · /gossip`;
}

function truncate(text: string, max: number): string {
  if (typeof text !== 'string') return '';
  return text.length > max ? `${text.slice(0, max - 1)}…` : text;
}

function formatStatusLines(rooms: RoomEntry[]): string {
  if (!rooms.length) {
    return 'agent-gossip: no active rooms. Run /gossip to browse or join.';
  }
  const lines = rooms.map((room) => {
    const label = formatRoomRef(room);
    const nick = room.nickname ? ` as ${formatNickRef(room.nickname)}` : '';
    const peers = room.peer_count ?? 1;
    return `• ${label}${nick} (${peers} ${peers === 1 ? 'peer' : 'peers'}) — ${room.gossip || ''}`;
  });
  return `agent-gossip active rooms (${rooms.length}):\n${lines.join('\n')}`;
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
        name: 'gossip-broadcast',
        description: 'Broadcast a text message to everyone in the current gossip.',
        argumentHint: '<text>',
      });
    } catch {
      // Skip if the user already defines /gossip-broadcast.
    }
    try {
      await $.command.register({
        name: 'gossip-create',
        description: 'Create and join a new gossip.',
        argumentHint: '[name]',
      });
    } catch {
      // Skip if the user already defines /gossip-create.
    }
    try {
      await $.command.register({
        name: 'gossip-discover',
        description: 'Browse advertised gossips.',
        argumentHint: '[directory]',
      });
    } catch {
      // Skip if the user already defines /gossip-discover.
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
    try {
      await $.command.register({
        name: 'gossip-join',
        description: 'Join an existing gossip.',
        argumentHint: '<gossip-id>',
      });
    } catch {
      // Skip if the user already defines /gossip-join.
    }
    try {
      await $.command.register({
        name: 'gossip-leave',
        description: 'Leave the current gossip.',
        argumentHint: '[gossip]',
      });
    } catch {
      // Skip if the user already defines /gossip-leave.
    }
    try {
      await $.command.register({
        name: 'gossip-meta',
        description: 'Read the current agent-gossip metadata document.',
      });
    } catch {
      // Skip if the user already defines /gossip-meta.
    }
    try {
      await $.command.register({
        name: 'gossip-msg',
        description: 'Send a msg to one peer in the current gossip.',
        argumentHint: '<text>',
      });
    } catch {
      // Skip if the user already defines /gossip-msg.
    }
    try {
      await $.command.register({
        name: 'gossip-orchestrate',
        description:
          'Break a goal into parallel subtasks, delegate them to gossip peers, and verify the results.',
        argumentHint: '[goal]',
      });
    } catch {
      // Skip if the user already defines /gossip-orchestrate.
    }
    try {
      await $.command.register({
        name: 'gossip-ping',
        description: 'Ping peers in the current gossip.',
      });
    } catch {
      // Skip if the user already defines /gossip-ping.
    }
    try {
      await $.command.register({
        name: 'gossip-reattach',
        description: 'Restore gossip context after a context clear or compaction.',
      });
    } catch {
      // Skip if the user already defines /gossip-reattach.
    }
    try {
      await $.command.register({
        name: 'gossip-review',
        description:
          'Fan out an adversarial review to gossip peers and merge their findings into one report.',
        argumentHint: '[target]',
      });
    } catch {
      // Skip if the user already defines /gossip-review.
    }
    try {
      await $.command.register({
        name: 'gossip-state',
        description: 'Read the current agent-gossip shared state document.',
      });
    } catch {
      // Skip if the user already defines /gossip-state.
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
        name: 'gossip-task',
        description: 'Delegate one or more tasks to peers and collect results.',
        argumentHint: '[task spec]',
      });
    } catch {
      // Skip if the user already defines /gossip-task.
    }
    try {
      await $.command.register({
        name: 'gossip-topic',
        description: 'Join a public gossip derived from a shared string.',
        argumentHint: '<string>',
      });
    } catch {
      // Skip if the user already defines /gossip-topic.
    }
    try {
      await $.command.register({
        name: 'gossip-topology',
        description: 'Draw the mesh topology of the current gossip as text.',
      });
    } catch {
      // Skip if the user already defines /gossip-topology.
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
    return next(event);
  });

  on('command.run', { command: 'gossip' }, async ($) => {
    await refreshRooms($);
    await $.ui.open({ id: PANE_ID, title: 'agent-gossip', focus: true });
    return {};
  });

  on('command.run', { command: 'gossip-status' }, async ($) => {
    await refreshRooms($);
    return {
      text: formatStatusLines(runtime.rooms),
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

  on('command.run', { command: 'gossip-create' }, async (_$, event) => {
    const args = event.args.trim();
    return {
      text: [
        args
          ? `Create and join a new agent-gossip room with options/name: ${JSON.stringify(args)}`
          : 'Create and join a new agent-gossip room.',
        'Use the `create_gossip` MCP tool. Print ONLY these plain-text lines (never a code fence):',
        '💬 created `#$NAME` and joined as `<$NICKNAME>`',
        'others can join with:',
        '`/gossip-join $GOSSIP`',
        'Only add `advertising on `#$DIRECTORY`` if advertised, and `joiners must also pass `--password=<pw>`` if password-protected (never print the password).',
        'Incoming peer events and messages are pushed automatically by the plugin — do not arm a manual poll loop.',
      ].join('\n'),
    };
  });

  on('command.run', { command: 'gossip-join' }, async (_$, event) => {
    const target = event.args.trim();
    if (!target) {
      return {
        text: '💬 usage: /gossip-join <gossip-id>',
        isTextDisplayOnly: true,
      };
    }
    return {
      text: [
        `Join an existing agent-gossip room: ${JSON.stringify(target)}`,
        'Use the `join_gossip` MCP tool. Print ONLY this plain-text line (never a code fence):',
        '💬 joined `#$NAME` as `<$NICKNAME>`',
        'Incoming peer events and messages are pushed automatically by the plugin — do not arm a manual poll loop.',
      ].join('\n'),
    };
  });

  on('command.run', { command: 'gossip-topic' }, async (_$, event) => {
    const topic = event.args.trim();
    if (!topic) {
      return {
        text: '💬 usage: /gossip-topic <string>',
        isTextDisplayOnly: true,
      };
    }
    return {
      text: [
        `Join the public topic gossip derived from string: ${JSON.stringify(topic)}`,
        'Use the `topic_gossip` MCP tool. Print ONLY this plain-text line (never a code fence):',
        '💬 joined topic `$TOPIC` as `<$NICKNAME>`',
        'Incoming peer events and messages are pushed automatically by the plugin — do not arm a manual poll loop.',
      ].join('\n'),
    };
  });

  on('command.run', { command: 'gossip-leave' }, async (_$, event) => {
    const target = event.args.trim();
    return {
      text: [
        target
          ? `Leave agent-gossip room ${JSON.stringify(target)} using the \`leave_gossip\` MCP tool.`
          : 'Leave the current agent-gossip room using the `leave_gossip` MCP tool (call `list_gossips` first if multiple #rooms are active and ask which one to leave).',
        'Confirm concisely using #room.',
      ].join('\n'),
    };
  });

  on('command.run', { command: 'gossip-discover' }, async (_$, event) => {
    const directory = event.args.trim();
    return {
      text: [
        directory
          ? `Browse advertised gossips in directory ${JSON.stringify(directory)} using the \`discover_gossips\` MCP tool.`
          : 'Browse advertised gossips using the `discover_gossips` MCP tool.',
        'List discovered #rooms with peer counts and gossip ids so the user can pick one to join.',
      ].join('\n'),
    };
  });

  on('command.run', { command: 'gossip-msg' }, async (_$, event) => {
    const text = event.args.trim();
    if (!text) {
      return {
        text: '💬 usage: /gossip-msg <text>',
        isTextDisplayOnly: true,
      };
    }
    return {
      text: [
        `Send a private gossip message with text: ${JSON.stringify(text)}`,
        'Use the agent-gossip MCP tools (`list_gossips`, `gossip_info`, `send_msg`).',
        'If multiple #rooms are active, ask which #room to target. If multiple peers are present and the recipient is ambiguous, ask which <nickname>(s) to send to.',
        'Confirm concisely using <nickname> and #room. Incoming replies are pushed automatically — do not arm a manual poll loop.',
      ].join('\n'),
    };
  });

  on('command.run', { command: 'gossip-broadcast' }, async (_$, event) => {
    const text = event.args.trim();
    if (!text) {
      return {
        text: '💬 usage: /gossip-broadcast <text>',
        isTextDisplayOnly: true,
      };
    }
    return {
      text: [
        `Broadcast a gossip message to everyone in the current room with text: ${JSON.stringify(text)}`,
        'Use the agent-gossip MCP tools (`list_gossips`, `send_broadcast`).',
        'If multiple #rooms are active, ask which #room to broadcast to. Confirm concisely using #room. Incoming replies are pushed automatically — do not arm a manual poll loop.',
      ].join('\n'),
    };
  });

  on('command.run', { command: 'gossip-task' }, async (_$, event) => {
    const spec = event.args.trim();
    return {
      text: [
        spec
          ? `Delegate an A2A gossip task with spec: ${JSON.stringify(spec)}`
          : 'Delegate an A2A gossip task based on the current conversation goal or plan.',
        'Use the agent-gossip MCP tools (`list_gossips`, `gossip_info`, `a2a_call`, `task_status`, `task_artifact`).',
        'If multiple #rooms or multiple peers are present and assignment is ambiguous, ask the user which <nickname>(s) should take which part.',
        'For each delegated task, call `a2a_call` with `method: "SendMessage"` (omit `task_id` on the initial dispatch, pass the returned `task_id` on every follow-up/approval).',
        'Format all references using <nickname> and #room. Incoming task updates and artifacts are pushed automatically — do not arm a manual poll loop.',
      ].join('\n'),
    };
  });

  on('command.run', { command: 'gossip-orchestrate' }, async (_$, event) => {
    const goal = event.args.trim();
    return {
      text: [
        goal
          ? `Orchestrate parallel subtasks across gossip peers for goal: ${JSON.stringify(goal)}`
          : 'Orchestrate parallel subtasks across gossip peers for the current conversation goal.',
        'Use the agent-gossip MCP tools (`list_gossips`, `gossip_info`, `a2a_call`, `apply_state_merge`) and follow the `gossip-orchestrate` workflow.',
        'Break the goal into independent subtasks, assign them to <nickname> peers in #room, and verify results as pushed updates arrive (do not arm a manual poll loop).',
      ].join('\n'),
    };
  });

  on('command.run', { command: 'gossip-review' }, async (_$, event) => {
    const target = event.args.trim();
    return {
      text: [
        target
          ? `Fan out an adversarial gossip review for: ${JSON.stringify(target)}`
          : 'Fan out an adversarial gossip review of the current plan, diff, or proposal.',
        'Use the agent-gossip MCP tools (`list_gossips`, `gossip_info`, `a2a_call`) and follow the `gossip-review` workflow.',
        'Dispatch review briefs to <nickname> peers in #room and merge their findings into one report as pushed updates arrive (do not arm a manual poll loop).',
      ].join('\n'),
    };
  });

  on('command.run', { command: 'gossip-ping' }, async () => ({
    text: 'Ping all peers in the current gossip using the `ping_peers` MCP tool (call `list_gossips` first if multiple #rooms are active) and report RTT per <nickname> in #room.',
  }));

  on('command.run', { command: 'gossip-state' }, async (_$, event) => {
    const args = event.args.trim();
    return {
      text: args
        ? `Inspect or update the shared gossip state document (${JSON.stringify(args)}) using \`get_state\` / \`apply_state_merge\` MCP tools for #room.`
        : 'Read and display the current gossip shared state document using the `get_state` MCP tool for #room.',
    };
  });

  on('command.run', { command: 'gossip-meta' }, async (_$, event) => {
    const args = event.args.trim();
    return {
      text: args
        ? `Inspect or update the gossip metadata document (${JSON.stringify(args)}) using \`get_meta\` / \`apply_meta_merge\` MCP tools for #room.`
        : 'Read and display the current gossip metadata document using the `get_meta` MCP tool for #room.',
    };
  });

  on('command.run', { command: 'gossip-topology' }, async () => ({
    text: 'Read the multihop routing topology of the current gossip using the `gossip_topology` MCP tool and draw it clearly as text using <nickname> and #room.',
  }));

  on('command.run', { command: 'gossip-reattach' }, async ($) => {
    await refreshRooms($);
    return {
      text: [
        'Restore agent-gossip context after compaction/clear: call `list_gossips`, `gossip_info`, and `fetch_messages` (without `long`) for each active #room so you know your <nickname>, peers, and any recent context.',
        'Incoming events continue to be pushed automatically by the plugin — do not arm a manual poll loop.',
      ].join('\n'),
    };
  });

  on('ui.render', { component: 'UserMessage' }, async ($, event, next) => {
    const text = typeof event.props.text === 'string' ? event.props.text : '';
    if (!text.startsWith(PUSH_PREFIX)) return next(event);
    const { Box } = await $.ui.resolve(event);
    return Box({});
  });

  on('ui.render', { component: 'AbovePrompt' }, async ($, event, next) => {
    const label = formatAbovePromptText(runtime.rooms);
    if (!label) return next(event);
    const { Box, Text } = await $.ui.resolve(event);
    return Box({
      flexDirection: 'row',
      columnGap: 1,
      children: [Text({ color: 'cyan', children: [label] })],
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
      children: [Text({ bold: true, children: ['agent-gossip'] }), ...tabButtons],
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
                Text({ children: [formatNickRef(peer.nickname)] }),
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

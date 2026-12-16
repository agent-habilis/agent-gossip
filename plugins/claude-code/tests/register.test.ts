import type { On } from 'claude-code';
import { type Engine, expect, mock, test } from 'claude-code/testing';
import {
  agentGossipBin,
  applyTaskEvents,
  cellWidth,
  getTaskIcon,
  taskState,
  waveBand,
  hasAnimatedTasks,
  emptyTaskBoard,
  hideClosedTaskList,
  pruneTasks,
  COMPLETED_TASKS_HIDE_MS,
  formatPushPrompt,
  formatTaskRow,
  layoutTaskRows,
  formatTaskSummaryHeader,
  formatToolSummary,
  graphRoleOf,
  isHiddenByEnv,
  isWorkingTask,
  parseSessionRoom,
  selectVisibleTasks,
  shouldHideCompletedTasks,
  splitPolledEvents,
  splitShimmerSegments,
  syncRefreshed,
  trackTaskEvent,
  truncate,
  type TaskBoard,
  type TrackedTask,
  toolResultText,
} from '../hooks/gossip-core';
import {
  formatAbovePromptText,
  isGossipToolName,
  register,
  rememberedToolInputs,
  rememberToolInput,
} from '../hooks/register';

const DEFAULT_SCROLL = {
  offset: 0,
  total: 0,
  visible: 30,
  atTop: true,
  atBottom: true,
} as const;

test('session.start registers commands and returns cleanly even on conflict', async ($, on) => {
  const attempted: string[] = [];
  const registered: string[] = [];
  on('command.register', (_$, event) => {
    attempted.push(event.name);
    if (event.name === 'gossip-status') {
      throw new Error('"/gossip-status" refused: it is the user\'s /gossip-status');
    }
    registered.push(event.name);
    return { value: { command: event.name } };
  });
  on('process.run', () => ({
    value: {
      stdout: '{"sessions":[]}',
      stderr: '',
      exitCode: 0,
      isStdoutTruncated: false,
      isStderrTruncated: false,
    },
  }));
  on('ui.invalidate', () => ({ value: undefined }));
  on('session.start', (_$, event) => ({ cwd: event.cwd }));
  on('session.end', (_$, event) => ({ sessionId: event.sessionId }));

  await $.session.start({ cwd: '/tmp' } as never);
  await $.session.end({ sessionId: 'test-session' } as never);
  expect(attempted).toContain('gossip-status');
  expect(registered).not.toContain('gossip-status');
  expect(registered).not.toContain('gossip');
  expect(registered).toContain('gossip-doctor');
  expect(registered).not.toContain('gossip-list');
});

test('renders AbovePrompt status band after refreshing active rooms', async ($, on) => {
  on('process.run', () => ({
    value: {
      stdout: JSON.stringify({
        sessions: [{ gossip: 'abc123456789', name: 'swift-cedar', nickname: 'alice', peer_count: 3 }],
      }),
      stderr: '',
      exitCode: 0,
      isStdoutTruncated: false,
      isStderrTruncated: false,
    },
  }));
  on('ui.invalidate', () => ({ value: undefined }));

  await $.command.run({
    command: 'gossip-status',
    args: '',
    origin: 'user',
    presentation: 'command',
  } as never);

  const bar = await $.ui.mount({
    plugin: 'gossip',
    surface: 'terminal',
    component: 'AbovePrompt',
    props: {
      hasSurvey: false,
      isCollapsed: false,
      isWorking: false,
      maxRows: 3,
      bodyColumns: 100,
      scroll: DEFAULT_SCROLL,
      view: { columns: 100, rows: 3 },
    } as never,
    viewport: { columns: 100, rows: 3 },
  });
  const barJson = JSON.stringify(await bar.drawn());
  expect(barJson).toContain('#swift-cedar');
  expect(barJson).toContain('3 peers');
  // Claude Code draws inline code in the `permission` theme color; the header
  // names must match the room and nickname the model prints as inline code.
  expect(barJson).toContain('{"color":"permission"},"children":["#swift-cedar"]');
  expect(barJson).toContain('{"color":"permission"},"children":["<alice>"]');
  bar.unmount();
});

test('identifies and formats agent-gossip MCP tool rows compactly', () => {
  expect(isGossipToolName('mcp__plugin_gossip_mcp__send_broadcast')).toBe(true);
  expect(isGossipToolName('mcp__other__tool')).toBe(false);

  expect(
    formatToolSummary('send_broadcast',
      { text: 'hello peers' },
      '{"ok":true}',
    ),
  ).toBe('gossip: broadcast sent ("hello peers")');

  expect(
    formatToolSummary('send_msg', { to: 'apex-raven' }, '{"ok":true}'),
  ).toBe('gossip: msg → <apex-raven>');

  expect(
    formatToolSummary('create_gossip', { name: 'swift-cedar' }, '{}'),
  ).toBe('gossip: created #swift-cedar');

  expect(
    formatToolSummary('discover_gossips',
      {},
      JSON.stringify({ gossips: [{ gossip: 'a' }, { gossip: 'b' }] }),
    ),
  ).toBe('gossip: discovered 2 rooms');

  expect(
    formatToolSummary('list_gossips',
      {},
      JSON.stringify({ room: { gossip: 'a', name: 'swift-cedar' } }),
    ),
  ).toBe('gossip: in #swift-cedar');

  expect(formatToolSummary('list_gossips', {}, JSON.stringify({ room: null }))).toBe('gossip: not in a room');
});

test('formats AbovePrompt status band only when the session is in a room', () => {
  expect(formatAbovePromptText(null)).toBeNull();
  expect(
    formatAbovePromptText({ gossip: 'abc123', name: 'swift-cedar', nickname: 'alice', peer_count: 3 }),
  ).toBe('💬 on #swift-cedar as <alice> with 3 peers');
});

test('the header names the graph role and instance when the agent holds a node', () => {
  const room = { gossip: 'abc123', name: 'dawn-abyss', nickname: 'equal-stoop', peer_count: 4 };
  expect(formatAbovePromptText(room, { node: 'worker', instance: '1df4656' })).toBe(
    '💬 on #dawn-abyss as <equal-stoop> with 4 peers · worker in graph 1df4656',
  );
  expect(formatAbovePromptText(room, { node: 'worker' })).toBe(
    '💬 on #dawn-abyss as <equal-stoop> with 4 peers · worker',
  );
});

test('the graph role is read from the own meta entry, by pubkey or else by nickname', () => {
  const document = {
    k1: { nickname: 'foam-stair', node: 'leader', instance: '1df4656', leader: true },
    k2: { node: 'worker', instance: '1df4656' },
    k3: { nickname: 'loner' },
  };
  expect(graphRoleOf(document, { gossip: 'g', nickname: 'x', pubkey: 'k2' })).toEqual({
    node: 'worker',
    instance: '1df4656',
  });
  expect(graphRoleOf(document, { gossip: 'g', nickname: 'foam-stair' })).toEqual({
    node: 'leader',
    instance: '1df4656',
  });
  expect(graphRoleOf(document, { gossip: 'g', nickname: 'loner' })).toBeNull();
  expect(
    graphRoleOf(document, { gossip: 'g', nickname: 'foam-stair', pubkey: 'k-new' }),
  ).toBeNull();
  expect(graphRoleOf(null, { gossip: 'g', nickname: 'loner' })).toBeNull();
});

test('only 1 and true hide the header', () => {
  expect(isHiddenByEnv('1')).toBe(true);
  expect(isHiddenByEnv(' TRUE ')).toBe(true);
  expect(isHiddenByEnv(undefined)).toBe(false);
  expect(isHiddenByEnv('')).toBe(false);
  expect(isHiddenByEnv('0')).toBe(false);
  expect(isHiddenByEnv('yes')).toBe(false);
});

test('parses the room of the session from its JSON', () => {
  expect(parseSessionRoom('')).toBeNull();
  expect(parseSessionRoom('not json')).toBeNull();
  expect(parseSessionRoom(JSON.stringify({ sessions: [] }))).toBeNull();
  expect(
    parseSessionRoom(JSON.stringify({ sessions: [{ gossip: 'g1', name: 'alpha', peer_count: 2 }] }))?.gossip,
  ).toBe('g1');
  expect(parseSessionRoom(JSON.stringify([{ gossip: 'g1' }])), 'the daemon answers an object, never a bare list').toBeNull();
});

test('registers session, command, and ui.render hooks', () => {
  const registered: Array<{ event: string; filter?: unknown }> = [];
  const fakeOn = ((event: string, filterOrFn: unknown) => {
    registered.push({
      event,
      filter: typeof filterOrFn === 'function' ? undefined : filterOrFn,
    });
  }) as unknown as On;
  register(fakeOn);

  const events = registered.map((entry) => entry.event);
  expect(events).toContain('session.start');
  expect(events).toContain('session.end');
  expect(events).toContain('command.run');
  expect(events).toContain('ui.render');
});

test('only the events the daemon marks as waking, and none of this agent, start a turn', () => {
  const inbound = splitPolledEvents(
    [
      {
        seq: 1,
        event: 'message',
        author: 'wager-honey',
        display: '💬️ <wager-honey>: my own echo',
        wakes: true,
      },
      {
        seq: 2,
        event: 'message',
        author: 'apex-raven',
        display: '💬️ <apex-raven> → <wager-honey>: hi',
        wakes: true,
      },
      {
        seq: 3,
        event: 'receipt',
        author: 'apex-raven',
        is_visible: false,
        wakes: false,
      },
      {
        seq: 4,
        event: 'task',
        author: 'apex-raven',
        task_id: 't-1',
        kind: 'status-update',
        state: 'working',
        is_visible: false,
        wakes: false,
      },
      {
        seq: 5,
        event: 'task',
        author: 'apex-raven',
        task_id: 't-1',
        kind: 'status-update',
        state: 'completed',
        is_visible: false,
      },
    ],
    'wager-honey',
  ).waking;
  expect(inbound).toHaveLength(1);
  expect(inbound[0]?.author).toBe('apex-raven');

  const prompt = formatPushPrompt(
    { gossip: 'abc123456789', name: 'cairn-trace', nickname: 'wager-honey' },
    inbound,
  );
  expect(prompt, 'the chat names its room, for an agent in several').toBe('💬 in #cairn-trace, <apex-raven> → <wager-honey>: hi');
});

test("a peer that took this agent's nickname still wakes it: the daemon's self wins over the name", () => {
  const events = [
    { seq: 1, event: 'message', author: 'wager-honey', body: 'from another key', self: false, wakes: true },
    { seq: 2, event: 'message', author: 'wager-honey', body: 'my own echo', self: true, wakes: true },
    { seq: 3, event: 'task', author: 'wager-honey', task_id: 't-9', kind: 'message', body: 'brief', self: false, wakes: true },
  ];
  expect(splitPolledEvents(events, 'wager-honey').waking.map((ev) => ev.seq)).toEqual([1, 3]);
  const tasks = new Map<string, TrackedTask>();
  trackTaskEvent(tasks, events[2]!, 'g', 'wager-honey');
  expect(tasks.get('t-9')?.badge, 'a brief from the other key is work for this agent').toBe('working');
});

test('presence is a notice for the transcript even when the daemon marks it as waking', () => {
  const { notices, waking } = splitPolledEvents(
    [
      {
        seq: 1,
        event: 'message',
        type: 'presence',
        author: 'canopy-alloy',
        display: '💬 <canopy-alloy> has joined',
        is_visible: true,
        wakes: true,
      },
      {
        seq: 2,
        event: 'message',
        type: 'msg',
        author: 'canopy-alloy',
        display: '💬 <canopy-alloy> → <alice>: hi',
        is_visible: true,
        wakes: true,
      },
    ],
    'alice',
  );
  expect(notices).toHaveLength(1);
  expect(notices[0]?.type).toBe('presence');
  expect(waking).toHaveLength(1);
  expect(waking[0]?.type).toBe('msg');
});

test('zero-turn /gossip-status and /gossip-doctor commands execute cleanly', async ($, on) => {
  let doctorArgv: string[] = [];
  on('process.run', (_$, event) => {
    const sub = event.argv[1];
    let stdout = '';
    let exitCode = 0;
    if (sub === 'session') {
      stdout = JSON.stringify({
        sessions: [
          {
            gossip: 'abc123456789',
            name: 'swift-cedar',
            nickname: 'alice',
            pubkey: 'pk-alice',
            peer_count: 2,
          },
        ],
      });
    } else if (sub === 'peers') {
      stdout = JSON.stringify({
        peers: [{ nickname: 'bob', pubkey: 'pk-bob', path: 'direct', last_seen_secs_ago: 2 }],
      });
    } else if (sub === 'meta') {
      stdout = JSON.stringify({ document: {} });
    } else if (sub === 'doctor') {
      doctorArgv = [...event.argv];
      stdout = 'agent-gossip doctor: ok';
    } else {
      exitCode = 2;
    }
    return {
      value: {
        stdout,
        stderr: '',
        exitCode,
        isStdoutTruncated: false,
        isStderrTruncated: false,
      },
    };
  });
  on('ui.invalidate', () => ({ value: undefined }));

  const statusRes = await $.command.run({
    command: 'gossip-status',
    args: '',
    origin: 'user',
    presentation: 'command',
  } as never);
  expect(statusRes.isTextDisplayOnly).toBe(true);
  expect(statusRes.text).toContain('#swift-cedar');
  expect(statusRes.text).toContain('<alice> (you)');
  expect(statusRes.text).toContain('<bob>');

  const doctorRes = await $.command.run({
    command: 'gossip-doctor',
    args: '--no-probe',
    origin: 'user',
    presentation: 'command',
  } as never);
  expect(doctorRes.isTextDisplayOnly).toBe(true);
  expect(doctorRes.text).toContain('ok');
  expect(doctorArgv).toEqual(['agent-gossip', 'doctor', '--no-probe']);
});

const mountTool = ($: Engine, component: 'ToolUse' | 'ToolResult', props: Record<string, unknown>) =>
  $.ui.mount({
    plugin: 'gossip',
    surface: 'terminal',
    component,
    props: { tool_use_id: 'toolu_1', isRunning: false, isErrored: false, isInterrupted: false, ...props } as never,
    viewport: { columns: 100, rows: 3 },
  });

test('a gossip call draws one summary line, and its result a check or the error', async ($) => {
  const toolUse = await mountTool($, 'ToolUse', {
    tool: 'mcp__plugin_gossip_mcp__send_msg',
    input: { to: 'apex-raven', text: 'hi' },
  });
  expect(JSON.stringify(await toolUse.drawn())).toContain('gossip: msg → <apex-raven>');
  toolUse.unmount();

  const created = await mountTool($, 'ToolResult', {
    tool: 'mcp__plugin_gossip_mcp__create_gossip',
    output: [{ type: 'text', text: '{"name":"swift-cedar"}' }],
  });
  expect(JSON.stringify(await created.drawn())).toContain('✓ gossip: created #swift-cedar');
  created.unmount();

  const failed = await mountTool($, 'ToolResult', {
    tool: 'mcp__plugin_gossip_mcp__send_msg',
    output: 'no peer named tester\nmore detail',
    isErrored: true,
  });
  const drawn = JSON.stringify(await failed.drawn());
  expect(drawn, 'a failed call shows as a failure, with what went wrong, and keeps its call input').toContain(
    '✗ gossip: msg → <apex-raven>: no peer named tester',
  );
  expect(drawn).not.toContain('✓');
  failed.unmount();

  const unseen = await mountTool($, 'ToolResult', {
    tool_use_id: 'toolu_unseen',
    tool: 'mcp__plugin_gossip_mcp__send_msg',
    output: [{ type: 'text', text: '{"ok":true}' }],
  });
  const unseenDrawn = JSON.stringify(await unseen.drawn());
  expect(unseenDrawn, 'a result whose call row was not drawn names no made-up peer').toContain('✓ gossip: msg sent');
  expect(unseenDrawn).not.toContain('<peer>');
  unseen.unmount();
});

test('a result row with no call input renders no placeholder', () => {
  expect(formatToolSummary('send_msg', null, '{"ok":true}')).toBe('gossip: msg sent');
  expect(formatToolSummary('a2a_call', null, '{}')).toBe('gossip: a2a call');
  expect(formatToolSummary('join_gossip', null, '{}')).toBe('gossip: joined #room');
  expect(formatToolSummary('join_gossip', null, '{"gossip":"abcdefghijklmnop"}')).toBe('gossip: joined #abcdefghijk…');
  expect(formatToolSummary('topic_gossip', null, '{}')).toBe('gossip: joined topic');
  expect(formatToolSummary('topic_gossip', null, '{"topic":"rust"}')).toBe('gossip: joined topic "rust"');
  expect(
    toolResultText({ structuredContent: { gossips: [{ gossip: 'a' }, { gossip: 'b' }] } }),
    'structured content stands in for a missing text block',
  ).toBe('{"gossips":[{"gossip":"a"},{"gossip":"b"}]}');
  expect(formatToolSummary('discover_gossips', null, toolResultText({ gossips: [{ gossip: 'a' }] }))).toBe(
    'gossip: discovered 1 room',
  );
});

test(`the inputs kept for result rows stay at 64 when fed 10 times as many calls`, () => {
  for (let index = 0; index < 640; index += 1) rememberToolInput(`toolu_${index}`, { to: 'p' });
  expect(rememberedToolInputs()).toBe(64);
});

test('the summaries cover the task, call and merge tools', () => {
  expect(formatToolSummary('a2a_call', { to: 'tester', method: 'message/send' }, null)).toBe('gossip: message/send → <tester>');
  expect(formatToolSummary('task_status', { state: 'completed', note: 'done' }, null)).toBe('gossip: task completed ("done")');
  expect(formatToolSummary('a2a_call', { to: 'tester', task_id: 't', approve: true }, null)).toBe('gossip: approved → <tester>');
  expect(formatToolSummary('task_status', { state: 'working', waiting_on: 'initiator', note: 'idle' }, null)).toBe('gossip: task parked ("idle")');
  expect(formatToolSummary('task_status', { state: 'working', waiting_on: 'user' }, null)).toBe('gossip: task waiting on user');
  expect(formatToolSummary('task_artifact', { text: 'File count: 0' }, null)).toBe('gossip: artifact sent ("File count: 0")');
  expect(formatToolSummary('apply_state_merge', {}, null)).toBe('gossip: state updated');
  expect(formatToolSummary('apply_meta_merge', {}, null)).toBe('gossip: meta updated');
  expect(toolResultText({ content: [{ type: 'text', text: 'a' }, { type: 'image' }, { type: 'text', text: 'b' }] })).toBe('a\nb');
  expect(toolResultText(42), 'an unknown shape has no text').toBe('');
  expect(toolResultText([{ type: 'image' }]), 'blocks with no text have none').toBe('');
  expect(toolResultText({ content: [] }), 'an envelope with no text block has none').toBe('');
});

test('tracks open and done tasks from task events and formats rows like native todo', () => {
  const tasks = new Map<string, TrackedTask>();
  expect(
    trackTaskEvent(
      tasks,
      {
        event: 'task',
        task_id: 't-1',
        author: 'alice',
        to: 'stack-mast',
        kind: 'message',
        label: 'calculate 10!',
        self: true,
      },
      'room-1',
      'alice',
    ),
  ).toBe(true);
  expect(formatTaskRow(tasks.get('t-1')!)).toBe('⏳ <stack-mast>  waiting  calculate 10!');

  trackTaskEvent(
    tasks,
    {
      event: 'task',
      task_id: 't-1',
      author: 'stack-mast',
      to: 'alice',
      kind: 'status-update',
      state: 'working',
      progress: 50,
      self: false,
    },
    'room-1',
    'alice',
  );
  expect(formatTaskRow(tasks.get('t-1')!)).toBe('🔄 <stack-mast>  ■■■■■□□□□□  calculate 10!');

  trackTaskEvent(
    tasks,
    {
      event: 'task_progress',
      task_id: 't-1',
      author: 'stack-mast',
      to: 'alice',
      progress: 75,
      self: false,
    },
    'room-1',
    'alice',
  );
  expect(formatTaskRow(tasks.get('t-1')!)).toBe('🔄 <stack-mast>  ■■■■■■■■□□  calculate 10!');

  trackTaskEvent(
    tasks,
    {
      event: 'task',
      task_id: 't-1',
      author: 'stack-mast',
      to: 'alice',
      kind: 'artifact-update',
      state: 'input-required',
      self: false,
    },
    'room-1',
    'alice',
  );
  expect(formatTaskRow(tasks.get('t-1')!)).toBe('⏳ <stack-mast>  result  calculate 10!');

  trackTaskEvent(
    tasks,
    {
      event: 'task',
      task_id: 't-1',
      author: 'stack-mast',
      to: 'alice',
      kind: 'status-update',
      state: 'completed',
      self: false,
    },
    'room-1',
    'alice',
  );
  expect(formatTaskRow(tasks.get('t-1')!)).toBe('✅ <stack-mast>  done  calculate 10!');

  for (let idx = 2; idx <= 7; idx += 1) {
    trackTaskEvent(
      tasks,
      {
        event: 'task',
        task_id: `t-${idx}`,
        author: 'stack-mast',
        to: 'alice',
        kind: 'status-update',
        state: idx === 7 ? 'working' : 'completed',
        label: `task ${idx}`,
        self: false,
      },
      'room-1',
      'alice',
    );
  }
  const all = Array.from(tasks.values());
  expect(formatTaskSummaryHeader(all)).toBe('6/7 tasks done · 1 in progress');
  const { visible, overflowFooter } = selectVisibleTasks(all);
  expect(visible).toHaveLength(5);
  expect(visible[0]?.taskId).toBe('t-7');
  expect(isWorkingTask(visible[0]!)).toBe(true);
  expect(isWorkingTask(tasks.get('t-1')!)).toBe(false);
  expect(splitShimmerSegments('working · calc', 0)).toEqual([{ text: 'working · calc', lit: false }]);
  expect(splitShimmerSegments('working · calc', 6)).toEqual([
    { text: 'wor', lit: false },
    { text: 'kin', lit: true },
    { text: 'g · calc', lit: false },
  ]);
  expect(overflowFooter).toBe('… +2 tasks (2 done)');

  const board = (list: TrackedTask[]): TaskBoard => {
    const built = emptyTaskBoard();
    for (const task of list) built.tasks.set(task.taskId, task);
    pruneTasks(built, new Set(list.map((task) => task.gossip)), 1000);
    return built;
  };
  const closedOnly = all.filter((task) => task.status !== 'open');
  expect(shouldHideCompletedTasks(board(all), 1000 + COMPLETED_TASKS_HIDE_MS)).toBe(false);
  expect(shouldHideCompletedTasks(board(closedOnly), 1000 + COMPLETED_TASKS_HIDE_MS - 1)).toBe(false);
  expect(shouldHideCompletedTasks(board(closedOnly), 1000 + COMPLETED_TASKS_HIDE_MS)).toBe(true);
  const closed = board(closedOnly);
  expect(hideClosedTaskList(closed, 1000 + COMPLETED_TASKS_HIDE_MS - 1), 'too early to hide').toBe(false);
  expect(hideClosedTaskList(closed, 1000 + COMPLETED_TASKS_HIDE_MS), 'the list hides once').toBe(true);
  expect(hideClosedTaskList(closed, 1000 + 2 * COMPLETED_TASKS_HIDE_MS), 'and only once').toBe(false);
  expect(shouldHideCompletedTasks(closed, 1000 + 2 * COMPLETED_TASKS_HIDE_MS)).toBe(true);
});

test('a task that opens and completes in one batch restarts the hide timer', () => {
  const longAgo = 0;
  const now = longAgo + 10 * COMPLETED_TASKS_HIDE_MS;
  const board = emptyTaskBoard();
  applyTaskEvents(
    board,
    [{ event: 'task', task_id: 'old', author: 'bob', to: 'alice', kind: 'status-update', state: 'completed' }],
    'room-1',
    'alice',
    longAgo,
  );
  expect(board.phase).toEqual({ kind: 'closed', at: longAgo });

  applyTaskEvents(
    board,
    [
      { event: 'task', task_id: 'new', author: 'alice', to: 'bob', kind: 'message', label: 'sum 2+2', self: true },
      { event: 'task', task_id: 'new', author: 'bob', to: 'alice', kind: 'status-update', state: 'completed' },
    ],
    'room-1',
    'alice',
    now,
  );
  expect(board.phase).toEqual({ kind: 'closed', at: now });
  expect(shouldHideCompletedTasks(board, now)).toBe(false);
});

function answerSessionLifecycle(on: On, env: Record<string, string> = {}): void {
  on('env.get', (_$, event) => ({ value: env[event.name] }));
  on('command.register', (_$, event) => ({ value: { command: event.name } }));
  on('ui.invalidate', () => ({ value: undefined }));
  on('session.start', (_$, event) => ({ cwd: event.cwd }));
  on('session.end', (_$, event) => ({ sessionId: event.sessionId }));
}

function ran(stdout: string, exitCode = 0) {
  return {
    value: { stdout, stderr: '', exitCode, isStdoutTruncated: false, isStderrTruncated: false },
  };
}

test('the room list names the Claude Code process as the session', async ($, on) => {
  const clock = mock.clock(on);
  const sessionCalls: string[][] = [];
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    if (event.argv[1] === 'session') sessionCalls.push([...event.argv]);
    return ran(JSON.stringify({ sessions: [] }));
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await $.session.end({ sessionId: 'session-pid' } as never);

  expect(sessionCalls[0]).toEqual(['agent-gossip', 'session', '--session-pid', '4242']);
});

test('the plugin runs the binary plug wrote in, or the one on PATH when unplugged', () => {
  expect(agentGossipBin('/opt/homebrew/bin/agent-gossip')).toBe('/opt/homebrew/bin/agent-gossip');
  expect(agentGossipBin('{{AGENT_GOSSIP_BIN}}')).toBe('agent-gossip');
});

test('only a sync that rewrote the Claude Code plugin asks for a reload', () => {
  expect(syncRefreshed('{"changed":["pi","claude-code"]}', 'claude-code')).toBe(true);
  expect(syncRefreshed('{"changed":["pi"]}', 'claude-code')).toBe(false);
  expect(syncRefreshed('error: unexpected argument', 'claude-code')).toBe(false);
  expect(syncRefreshed(undefined, 'claude-code')).toBe(false);
});

test('session start syncs the install and toasts a reload when the plugin changed', async ($, on) => {
  const clock = mock.clock(on);
  const toasts: string[] = [];
  const syncCalls: string[][] = [];
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    if (event.argv[1] === 'plug') {
      syncCalls.push([...event.argv]);
      return ran(JSON.stringify({ changed: ['claude-code'] }));
    }
    return ran(JSON.stringify({ sessions: [] }));
  });
  on('ui.toast', (_$, event) => {
    toasts.push(String((event as { text?: unknown }).text));
    return { value: undefined };
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await $.session.end({ sessionId: 'session-sync' } as never);

  expect(syncCalls).toEqual([['agent-gossip', 'plug', '--sync']]);
  expect(toasts.length).toBe(1);
  expect(toasts[0]).toContain('/reload-plugins');
});

test('the room list falls back to the caller as the session when the host gives no pid', async ($, on) => {
  const clock = mock.clock(on);
  const sessionCalls: string[][] = [];
  on('process.hookEnv', () => {
    throw new Error('no hook environment');
  });
  on('process.run', (_$, event) => {
    if (event.argv[1] === 'session') sessionCalls.push([...event.argv]);
    return ran(JSON.stringify({ sessions: [] }));
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await $.session.end({ sessionId: 'session-no-pid' } as never);

  expect(sessionCalls[0]).toEqual(['agent-gossip', 'session']);
});

async function mountBand($: Engine) {
  return $.ui.mount({
    plugin: 'gossip',
    surface: 'terminal',
    component: 'AbovePrompt',
    props: {
      hasSurvey: false,
      isCollapsed: false,
      isWorking: false,
      maxRows: 3,
      bodyColumns: 120,
      scroll: DEFAULT_SCROLL,
      view: { columns: 120, rows: 3 },
    } as never,
    viewport: { columns: 120, rows: 3 },
  });
}

function answerGraphRoom(on: On, env: Record<string, string> = {}): void {
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return ran(
        JSON.stringify({
          sessions: [
            { gossip: 'graphroom01', name: 'dawn-abyss', nickname: 'equal-stoop', pubkey: 'k2', peer_count: 4, pid: 80 },
          ],
        }),
      );
    }
    if (argv[1] === 'meta') {
      return ran(JSON.stringify({ ok: true, document: { k2: { node: 'worker', instance: '1df4656' } } }));
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) return ran('[]');
    return ran('', 1);
  });
  answerSessionLifecycle(on, env);
}

test('the band header shows the graph role from the room meta', async ($, on) => {
  const clock = mock.clock(on);
  answerGraphRoom(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  const band = await mountBand($);
  const drawn = JSON.stringify(await band.drawn());
  band.unmount();
  await $.session.end({ sessionId: 'graph' } as never);

  expect(drawn).toContain('#dawn-abyss');
  expect(drawn).toContain('"worker"');
  expect(drawn).toContain(' in graph ');
  expect(drawn).toContain('"1df4656"');
});

test('AGENT_GOSSIP_HIDE_HEADER=1 hides the header', async ($, on) => {
  const clock = mock.clock(on);
  answerGraphRoom(on, { AGENT_GOSSIP_HIDE_HEADER: '1' });

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  const band = await mountBand($);
  const drawn = JSON.stringify(await band.drawn());
  band.unmount();
  await $.session.end({ sessionId: 'hidden' } as never);

  expect(drawn).not.toContain('#dawn-abyss');
  expect(drawn).not.toContain('1df4656');
});

test('with the header hidden, a blank row still sits above the task list', async ($, on) => {
  const clock = mock.clock(on);
  let longPolls = 0;
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return ran(
        JSON.stringify({ sessions: [{ gossip: 'padroom00001', name: 'dawn-abyss', nickname: 'alice', pid: 82 }] }),
      );
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) return ran('[]');
    if (argv[1] === 'poll') {
      longPolls += 1;
      if (longPolls > 1) return ran('', 1);
      return ran(
        JSON.stringify([
          { seq: 1, event: 'task', task_id: 't-8', author: 'lead', to: 'alice', kind: 'message', label: 'count files', self: false },
        ]),
      );
    }
    return ran('');
  });
  on('prompt.submit', () => ({ drop: 'recorded by the test' }));
  answerSessionLifecycle(on, { AGENT_GOSSIP_HIDE_HEADER: '1' });

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.advance(5000);
  const band = await mountBand($);
  const drawn = JSON.stringify(await band.drawn());
  band.unmount();
  await $.session.end({ sessionId: 'pad' } as never);

  expect(drawn).not.toContain('#dawn-abyss');
  const blank = drawn.indexOf('" "');
  expect(blank).toBeGreaterThan(-1);
  expect(blank).toBeLessThan(drawn.indexOf('tasks done'));
  expect(drawn).toContain('💬 0/1 tasks done');
});

test('the task list lines up its columns and draws progress as dots with no number', () => {
  const base = { gossip: 'g', taskId: 't', updatedAt: 0 };
  const tasks: TrackedTask[] = [
    { ...base, counterparty: 'kelp-triple', label: 'measure', badge: 'working', status: 'open', progress: 88 },
    { ...base, counterparty: 'keen-hive', label: 'assign', badge: 'working', status: 'open' },
    { ...base, counterparty: 'page-hatch', label: 'review', badge: 'done', status: 'done' },
  ];
  const lines = layoutTaskRows(tasks, 80).map(
    (row) => `${row.icon}${row.nick}${row.stateShimmer}${row.stateRest}${row.label}`,
  );
  expect(lines).toEqual([
    '🔄 <kelp-triple>  ■■■■■■■■■□  measure',
    '🔄 <keen-hive>    working     assign',
    '✅ <page-hatch>   done        review',
  ]);
  expect(lines.join('\n')).not.toContain('%');
});

test('the bar is at least 8 cells of label away from the edge, and cuts the label with …', () => {
  const task: TrackedTask = {
    gossip: 'g',
    taskId: 't',
    updatedAt: 0,
    counterparty: 'kelp-triple',
    label: 'a label far longer than the room this row has left',
    badge: 'working',
    status: 'open',
    progress: 30,
  };
  const [row] = layoutTaskRows([task], 40);
  if (!row) throw new Error('one task lays out as one row');
  expect(row.stateShimmer).toBe('■■■□□□□□□□');
  expect(row.label.endsWith('…')).toBe(true);
  expect(cellWidth(`${row.icon}${row.nick}${row.stateShimmer}${row.stateRest}${row.label}`)).toBeLessThanOrEqual(40);
});

test('widths are terminal cells by grapheme: an emoji or a CJK character takes 2, and no cut splits one', () => {
  expect(cellWidth('abc'), 'ASCII is one cell each').toBe(3);
  expect(cellWidth('漢字'), 'CJK is two cells each').toBe(4);
  expect(cellWidth('😀'), 'an astral emoji is one grapheme of two cells').toBe(2);
  expect(cellWidth('👩‍💻'), 'a ZWJ sequence is one grapheme').toBe(2);
  expect(cellWidth('💬️'), 'an emoji with its presentation selector is one grapheme').toBe(2);
  expect(cellWidth('é'), 'a combining accent adds no cell').toBe(1);
  expect(cellWidth('■□◌…✓'), 'the bar, the ellipsis and a check mark are one cell each').toBe(5);

  const cut = truncate('ab😀cd', 4);
  expect(cut, 'the emoji that would overflow is left out whole').toBe('ab…');
  expect(/[\uD800-\uDFFF]/.test(cut), 'no lone surrogate').toBe(false);
  expect(truncate('漢字漢字', 5), 'a cut fits the cells, not the code units').toBe('漢字…');
  expect(truncate('abcdef', 0), 'no room, no text').toBe('');
  expect(truncate('abc', 3), 'text that fits stays whole').toBe('abc');

  const task = (counterparty: string, label: string): TrackedTask => ({
    gossip: 'g',
    taskId: counterparty,
    updatedAt: 0,
    counterparty,
    label,
    badge: 'waiting',
    status: 'open',
  });
  const rows = layoutTaskRows([task('漢字', '始めるタスクの長いラベル'), task('bob', 'short')], 30);
  const lines = rows.map((row) => `${row.icon}${row.nick}${row.stateShimmer}${row.stateRest}${row.label}`);
  expect(cellWidth(rows[0]!.nick), 'a CJK nick pads to the same cells as an ASCII one').toBe(cellWidth(rows[1]!.nick));
  for (const line of lines) expect(cellWidth(line), 'a CJK label is cut to the columns').toBeLessThanOrEqual(30);
});

test('the wave crosses the whole bar: every dot under the band is lit, its glyph kept', () => {
  const frame = (step: number) =>
    splitShimmerSegments('■■■■■■■□□□', step)
      .map((segment) => (segment.lit ? `[${segment.text}]` : segment.text))
      .join('');
  const frames = Array.from({ length: 14 }, (_, step) => frame(step));
  expect(frames).toContain('■■■■■[■■□]□□');
  expect(frames).toContain('■■■■■■■[□□□]');
  expect(frame(0)).toBe('■■■■■■■□□□');
  expect(splitShimmerSegments('working', 3).every((segment) => segment.text !== '')).toBe(true);
});

test('the task summary carries the 💬 mark only when no header is above it', () => {
  const tasks = [{ status: 'open' } as TrackedTask, { status: 'done' } as TrackedTask];
  expect(formatTaskSummaryHeader(tasks)).toBe('1/2 tasks done · 1 in progress');
  expect(formatTaskSummaryHeader(tasks, { underHeader: false })).toBe('💬 1/2 tasks done · 1 in progress');
});

for (const hidden of [false, true]) {
  test(`AGENT_GOSSIP_HIDE_TASK_LIST=${hidden ? '1 hides' : 'unset keeps'} the task list, and the header stays`, async ($, on) => {
    const clock = mock.clock(on);
    let longPolls = 0;
    on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
    on('process.run', (_$, event) => {
      const argv = event.argv;
      if (argv[1] === 'session') {
        return ran(
          JSON.stringify({
            sessions: [{ gossip: 'taskroom0001', name: 'dawn-abyss', nickname: 'alice', pubkey: 'k1', peer_count: 2, pid: 81 }],
          }),
        );
      }
      if (argv[1] === 'poll' && !argv.includes('--long')) return ran('[]');
      if (argv[1] === 'poll') {
        longPolls += 1;
        if (longPolls === 1) {
          return ran(
            JSON.stringify([
              { seq: 1, event: 'task', task_id: 't-9', author: 'lead', to: 'alice', kind: 'message', label: 'count files', self: false },
            ]),
          );
        }
        return ran('', 1);
      }
      return ran('');
    });
    on('prompt.submit', () => ({ drop: 'recorded by the test' }));
    answerSessionLifecycle(on, hidden ? { AGENT_GOSSIP_HIDE_TASK_LIST: '1' } : {});

    await $.session.start({ cwd: '/tmp' } as never);
    await clock.advance(5000);
    const band = await mountBand($);
    const drawn = JSON.stringify(await band.drawn());
    band.unmount();
    await $.session.end({ sessionId: 'tasks' } as never);

    expect(drawn).toContain('#dawn-abyss');
    if (hidden) {
      expect(drawn).not.toContain('count files');
    } else {
      expect(drawn).toContain('count files');
    }
  });
}

test('two refreshes at once share one run, so a slow one cannot write stale rooms', async ($, on) => {
  let sessionCalls = 0;
  on('process.run', (_$, event) => {
    if (event.argv[1] === 'session') {
      sessionCalls += 1;
      return ran(JSON.stringify({ sessions: [] }));
    }
    return ran('');
  });
  on('ui.invalidate', () => ({ value: undefined }));
  on('process.hookEnv', () => ({ value: {} }));

  const status = { command: 'gossip-status', args: '', origin: 'user', presentation: 'command' } as never;
  await Promise.all([$.command.run(status), $.command.run(status)]);

  expect(sessionCalls).toBe(1);
});

test('the long poll starts only after a seed snapshot succeeds', async ($, on) => {
  const clock = mock.clock(on);
  let seedAttempts = 0;
  const longPollAfter: string[] = [];
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return ran(JSON.stringify({ sessions: [{ gossip: 'seedroom0001', nickname: 'alice', pid: 77, started_at_ms: -1 }] }));
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) {
      seedAttempts += 1;
      return seedAttempts === 1 ? ran('', 1) : ran(JSON.stringify([{ seq: 7, event: 'message', type: 'msg' }]));
    }
    if (argv[1] === 'poll') {
      longPollAfter.push(argv[argv.indexOf('--after') + 1] ?? '');
      return ran('', 1);
    }
    return ran('');
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  expect(seedAttempts).toBe(1);
  expect(longPollAfter).toEqual([]);

  await clock.advance(1000);
  await $.session.end({ sessionId: 'seed' } as never);

  expect(seedAttempts).toBe(2);
  expect(longPollAfter[0]).toBe('7');
});

test('a room joined mid-session is not seeded, so a brief in its first seconds wakes Claude', async ($, on) => {
  const clock = mock.clock(on);
  let joined = false;
  let seedPolls = 0;
  const longPollAfter: string[] = [];
  const submitted: string[] = [];
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      const sessions = joined ? [{ gossip: 'lateroom0001', nickname: 'alice', pid: 79 }] : [];
      return ran(JSON.stringify({ sessions }));
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) {
      seedPolls += 1;
      return ran('[]');
    }
    if (argv[1] === 'poll') {
      longPollAfter.push(argv[argv.indexOf('--after') + 1] ?? '');
      if (longPollAfter.length === 1) {
        return ran(
          JSON.stringify([
            {
              seq: 2,
              event: 'message',
              type: 'msg',
              author: 'lead',
              display: '💬 <lead> → <alice>: your part',
              wakes: true,
            },
          ]),
        );
      }
      return ran('', 1);
    }
    return ran('');
  });
  on('prompt.submit', (_$, event) => {
    submitted.push(event.text);
    return { drop: 'recorded by the test' };
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  joined = true;
  await clock.advance(5000);
  await $.session.end({ sessionId: 'late' } as never);

  expect(seedPolls).toBe(0);
  expect(longPollAfter[0]).toBe('0');
  expect(submitted).toHaveLength(1);
  expect(submitted[0]).toContain('your part');
});

test('a waking batch that Claude Code drops stays pending', async ($, on) => {
  const clock = mock.clock(on);
  const longPollAfter: string[] = [];
  const submitted: string[] = [];
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return ran(JSON.stringify({ sessions: [{ gossip: 'droproom0001', nickname: 'alice', pid: 78 }] }));
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) return ran('[]');
    if (argv[1] === 'poll') {
      longPollAfter.push(argv[argv.indexOf('--after') + 1] ?? '');
      if (longPollAfter.length === 1) {
        return ran(
          JSON.stringify([
            { seq: 3, event: 'message', type: 'msg', author: 'bob', display: '💬 <bob> → <alice>: hi', wakes: true },
          ]),
        );
      }
      return ran('', 1);
    }
    return ran('');
  });
  on('prompt.submit', (_$, event) => {
    submitted.push(event.text);
    return { drop: 'a Stop stands' };
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await clock.advance(1000);
  await $.session.end({ sessionId: 'drop' } as never);

  expect(submitted).toHaveLength(1);
  expect(longPollAfter[1]).toBe('0');
});

test('a task that a peer ends as completed, failed, rejected or canceled wakes Claude', () => {
  const room = { gossip: 'abc123456789', name: 'cairn-trace', nickname: 'alice' };
  const ended = ['completed', 'failed', 'rejected', 'canceled'].map((state, index) => ({
    seq: index + 1,
    event: 'task',
    author: 'bob-ray',
    task_id: `t-${state}`,
    kind: 'status-update',
    state,
    text: `could not do it (${state})`,
    is_visible: false,
    wakes: true,
  }));
  const { waking } = splitPolledEvents(ended, 'alice');
  expect(waking.map((ev) => ev.state)).toEqual(['completed', 'failed', 'rejected', 'canceled']);

  const prompt = formatPushPrompt(room, waking);
  expect(prompt).toContain('task failed from <bob-ray> in #cairn-trace (task_id=t-failed): could not do it (failed)');
  expect(prompt).toContain('task rejected from <bob-ray> in #cairn-trace (task_id=t-rejected)');
  expect(prompt).toContain('task canceled from <bob-ray> in #cairn-trace (task_id=t-canceled)');
  expect(prompt).toContain('task completed from <bob-ray> in #cairn-trace (task_id=t-completed)');
});

test('task_timeout, checkin_due and task_gap wake Claude with a readable line', () => {
  const room = { gossip: 'abc123456789', name: 'cairn-trace', nickname: 'alice' };
  const events = [
    { seq: 1, event: 'task_timeout', task_id: 't-1', reason: 'peer-left', is_visible: false, wakes: true },
    {
      seq: 2,
      event: 'checkin_due',
      task_id: 't-2',
      peer: 'carol-fen',
      display: '💬️ check-in due · `<carol-fen>`',
      is_visible: false,
      wakes: true,
    },
    {
      seq: 3,
      event: 'task_gap',
      task_id: 't-3',
      peer: 'dave-oak',
      state: 'failed',
      display: '💬️ task gap · `<dave-oak>`',
      is_visible: false,
      wakes: true,
    },
  ];
  const { waking } = splitPolledEvents(events, 'alice');
  expect(waking.map((ev) => ev.event)).toEqual(['task_timeout', 'checkin_due', 'task_gap']);

  const prompt = formatPushPrompt(room, waking);
  expect(prompt).toContain('task_id=t-1');
  expect(prompt).toContain('peer-left');
  expect(prompt).toContain('check-in due');
  expect(prompt).toContain('task_id=t-2');
  expect(prompt).toContain('task gap');
  expect(prompt).toContain('task_id=t-3');
  expect(prompt).toContain('failed');
});

test('a waking task_overdue asks Claude to act, and a quiet one stays a transcript line', () => {
  const room = { gossip: 'abc123456789', name: 'cairn-trace', nickname: 'alice' };
  const overdue = (seq: number, fields: Record<string, unknown>) => ({
    seq,
    event: 'task_overdue',
    task_id: `t-${seq}`,
    peer: 'bob-ray',
    age_secs: 600,
    display: `💬️ task overdue · \`<bob-ray>\` · t-${seq} · no check-in for 10 min`,
    is_visible: true,
    ...fields,
  });
  const events = [
    overdue(1, { alarm: 1, wakes: true }),
    overdue(2, { alarm: 3, last_nudge: true, age_secs: 1810, wakes: true }),
    overdue(3, { alarm: 1, not_picked_up: true, wakes: true }),
    overdue(4, { alarm: 4, age_secs: 2415, wakes: false }),
    overdue(5, { alarm: 1, waiting: 'user', wakes: false }),
  ];
  const { notices, waking } = splitPolledEvents(events, 'alice');
  expect(waking.map((ev) => ev.seq)).toEqual([1, 2, 3]);
  expect(notices.map((ev) => ev.seq), 'past the last nudge, or waiting on the user, it is only shown').toEqual([4, 5]);

  expect(formatPushPrompt(room, waking).split('\n')).toEqual([
    '💬 task overdue in #cairn-trace (task_id=t-1, alarm 1): no check-in from <bob-ray> for 10 min [check: a2a_call GetTask, then a follow-up on the task asking for a check-in]',
    '💬 task overdue in #cairn-trace (task_id=t-2, alarm 3): no check-in from <bob-ray> for 30 min [last automatic nudge: tell the user, and cancel only if they ask]',
    "💬 task overdue in #cairn-trace (task_id=t-3, alarm 1): no check-in from <bob-ray> for 10 min, not picked up [send a follow-up on this task_id with the brief's key ask; never start a new task]",
  ]);

  const tasks = new Map<string, TrackedTask>();
  for (const ev of events) trackTaskEvent(tasks, ev, 'room-1', 'alice');
  expect(
    [1, 2, 3, 4].map((seq) => tasks.get(`t-${seq}`)?.badge),
    'every alarm draws the hourglass, pushed or not',
  ).toEqual(['overdue', 'overdue', 'overdue', 'overdue']);
});

test('nickname_held wakes Claude and events_lost is logged', () => {
  const { notices, waking } = splitPolledEvents(
    [
      {
        seq: 1,
        event: 'nickname_held',
        nickname: 'calm-otter',
        display: '`calm-otter` is held by another member',
        is_visible: true,
        wakes: true,
      },
      {
        seq: 2,
        event: 'events_lost',
        lost: 9,
        display: '💬️ 9 events were lost before the poll history',
        is_visible: true,
        wakes: true,
      },
    ],
    'alice',
  );
  expect(waking.map((ev) => ev.event)).toEqual(['nickname_held']);
  expect(notices.map((ev) => ev.event)).toEqual(['events_lost']);
});

test('a task_gap moves the task to the state the worker reported, and names the worker', () => {
  const tasks = new Map<string, TrackedTask>();
  const brief = { event: 'task', task_id: 't-1', author: 'alice', to: 'bob-ray', kind: 'message', label: 'sum', self: true };
  trackTaskEvent(tasks, brief, 'room-1', 'alice');
  trackTaskEvent(tasks, { event: 'task_gap', task_id: 't-1', peer: 'bob-ray', state: 'input-required', review: true }, 'room-1', 'alice');
  expect(tasks.get('t-1'), 'a lost result waits for review').toMatchObject({ status: 'open', badge: 'result' });
  trackTaskEvent(tasks, { event: 'task_gap', task_id: 't-1', peer: 'bob-ray', state: 'completed' }, 'room-1', 'alice');
  expect(tasks.get('t-1'), 'a lost completion closes the task, so it stops shimmering').toMatchObject({ status: 'done', badge: 'done' });

  trackTaskEvent(tasks, { event: 'task_gap', task_id: 't-2', peer: 'carol', state: 'input-required' }, 'room-1', 'alice');
  expect(tasks.get('t-2'), 'a task first seen in a notice names its worker').toMatchObject({
    counterparty: 'carol',
    badge: 'question',
  });
  trackTaskEvent(tasks, { event: 'task_overdue', task_id: 't-3', peer: 'dave', label: 'slow' }, 'room-1', 'alice');
  expect(tasks.get('t-3')?.counterparty).toBe('dave');
});

test('an approved task_gap ends the row and takes no turn', () => {
  const tasks = new Map<string, TrackedTask>();
  const gap = { seq: 1, event: 'task_gap', task_id: 't-1', peer: 'bob-ray', state: 'completed', approved: true, is_visible: false, wakes: false };
  const { notices, waking } = splitPolledEvents([gap] as never, 'alice');
  expect([notices.length, waking.length], 'the agent sent the approval, so the end is no news').toEqual([0, 0]);
  trackTaskEvent(tasks, gap as never, 'room-1', 'alice');
  expect(tasks.get('t-1')).toMatchObject({ status: 'done', badge: 'done' });
});

test('a task_progress beat keeps the badge and updates the progress', () => {
  const tasks = new Map<string, TrackedTask>();
  trackTaskEvent(
    tasks,
    {
      event: 'task',
      task_id: 't-1',
      author: 'bob-ray',
      to: 'alice',
      kind: 'status-update',
      state: 'input-required',
      label: 'calculate 10!',
    },
    'room-1',
    'alice',
  );
  expect(tasks.get('t-1')?.badge).toBe('question');

  trackTaskEvent(
    tasks,
    { event: 'task_progress', task_id: 't-1', author: 'bob-ray', to: 'alice', progress: 40 },
    'room-1',
    'alice',
  );
  expect(tasks.get('t-1')?.badge).toBe('question');
  expect(tasks.get('t-1')?.progress).toBe(40);
});

test('/gossip-status keeps nicknames in code spans and peer meta inside its cell', async ($, on) => {
  on('process.run', (_$, event) => {
    const sub = event.argv[1];
    let stdout = '';
    if (sub === 'session') {
      stdout = JSON.stringify({
        sessions: [{ gossip: 'abc123456789', name: 'swift-cedar', nickname: 'alice', pubkey: 'pk-alice' }],
      });
    } else if (sub === 'peers') {
      stdout = JSON.stringify({ peers: [{ nickname: 'bob', pubkey: 'pk-bob', path: 'direct' }] });
    } else if (sub === 'meta') {
      stdout = JSON.stringify({
        document: {
          'pk-bob': { model: 'a|b', harness: { nested: true }, host: 'line1\nline2', cwd: 7 },
        },
      });
    }
    return ran(stdout);
  });
  on('ui.invalidate', () => ({ value: undefined }));

  const res = await $.command.run({
    command: 'gossip-status',
    args: '',
    origin: 'user',
    presentation: 'command',
  } as never);
  const text = res.text ?? '';
  const bobRow = text.split('\n').find((line: string) => line.includes('<bob>')) ?? '';
  expect(bobRow).toContain('`<bob>`');
  expect(text).toContain('`<alice> (you)`');
  expect(bobRow).toContain('a\\|b');
  expect(bobRow).toContain('line1 line2');
  expect(bobRow).not.toContain('[object Object]');
  expect(bobRow).toContain('| 7 |');
  expect(bobRow.split(/(?<!\\)\|/).length).toBe(10);
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((settle) => {
    resolve = settle;
  });
  return { promise, resolve };
}

test('a failed startup lookup still seeds a preexisting room', async ($, on) => {
  const clock = mock.clock(on);
  let sessionCalls = 0;
  let seedPolls = 0;
  const submitted: string[] = [];
  const retained = JSON.stringify([
    { seq: 4, event: 'message', type: 'msg', author: 'bob', display: '💬 <bob> → <alice>: old brief' },
  ]);
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      sessionCalls += 1;
      if (sessionCalls === 1) return ran('', 1);
      return ran(JSON.stringify({ sessions: [{ gossip: 'oldroom00001', nickname: 'alice', pid: 90, started_at_ms: -1 }] }));
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) {
      seedPolls += 1;
      return ran(retained);
    }
    if (argv[1] === 'poll') {
      return argv[argv.indexOf('--after') + 1] === '0' ? ran(retained) : ran('', 1);
    }
    return ran('');
  });
  on('prompt.submit', (_$, event) => {
    submitted.push(event.text);
    return { text: event.text };
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await clock.advance(3000);
  await $.session.end({ sessionId: 'seed-after-failure' } as never);

  expect(seedPolls).toBe(1);
  expect(submitted).toEqual([]);
});

test('a poll that answers an error object waits before the next poll', async ($, on) => {
  const clock = mock.clock(on);
  let longPolls = 0;
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return ran(JSON.stringify({ sessions: [{ gossip: 'errroom00001', nickname: 'alice', pid: 91 }] }));
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) return ran('[]');
    if (argv[1] === 'poll') {
      longPolls += 1;
      // The bound ends a loop that never waits, so the test fails and does not hang.
      return longPolls <= 5 ? ran('{"ok":false,"error":"no such mesh"}') : ran('', 1);
    }
    return ran('');
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  const beforeTheRetryDelay = longPolls;
  await $.session.end({ sessionId: 'error-object' } as never);

  expect(beforeTheRetryDelay).toBe(1);
});

test('a watcher whose room left and came back stops, and leaves its successor running', async ($, on) => {
  const clock = mock.clock(on);
  let inRoom = true;
  const firstLongPoll = deferred<ReturnType<typeof ran>>();
  let longPolls = 0;
  const submitted: string[] = [];
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      const sessions = inRoom ? [{ gossip: 'backroom0001', nickname: 'alice', pid: 92 }] : [];
      return ran(JSON.stringify({ sessions }));
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) return ran('[]');
    if (argv[1] === 'poll') {
      longPolls += 1;
      return longPolls === 1 ? firstLongPoll.promise : ran('', 1);
    }
    return ran('');
  });
  on('prompt.submit', (_$, event) => {
    submitted.push(event.text);
    return { text: event.text };
  });
  answerSessionLifecycle(on);
  const status = { command: 'gossip-status', args: '', origin: 'user', presentation: 'command' } as never;

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  inRoom = false;
  await $.command.run(status);
  inRoom = true;
  await $.command.run(status);
  await clock.settle();
  firstLongPoll.resolve(
    ran(JSON.stringify([{ seq: 5, event: 'message', type: 'msg', author: 'bob', display: '💬 <bob> → <alice>: hi' }])),
  );
  await clock.settle();
  const pollsBeforeRetry = longPolls;
  await clock.advance(1000);
  const successorPolled = longPolls > pollsBeforeRetry;
  await $.session.end({ sessionId: 'back-room' } as never);

  expect(submitted).toEqual([]);
  expect(successorPolled).toBe(true);
});

test('a gap marker logs the loss and is not an event', async ($, on) => {
  const clock = mock.clock(on);
  let longPolls = 0;
  const logged: string[] = [];
  const appended: string[] = [];
  const submitted: string[] = [];
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return ran(JSON.stringify({ sessions: [{ gossip: 'gaproom00001', nickname: 'alice', pid: 93 }] }));
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) return ran(JSON.stringify([{ seq: 3, event: 'info' }]));
    if (argv[1] === 'poll') {
      longPolls += 1;
      if (longPolls > 1) return ran('', 1);
      return ran(
        JSON.stringify([
          { event: 'gap', missed_before: 40, lost_to_bytes: 2, lost_bytes: 900 },
          { seq: 40, event: 'message', type: 'presence', author: 'bob', display: '💬 <bob> has joined' },
        ]),
      );
    }
    return ran('');
  });
  on('ui.log', (_$, event) => {
    logged.push(String((event as { text?: unknown }).text ?? JSON.stringify(event)));
    return { value: undefined };
  });
  on('session.append', (_$, event, next) => {
    const content = (event.message as { content?: Array<{ text?: string }> }).content;
    appended.push(content?.[0]?.text ?? '');
    return next(event);
  });
  on('prompt.submit', (_$, event) => {
    submitted.push(event.text);
    return { text: event.text };
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await $.session.end({ sessionId: 'gap' } as never);

  expect(logged).toContain('💬 <bob> has joined in #gaproom00001');
  const gapLine = logged.find((line) => line.includes('before seq 40')) ?? '';
  expect(gapLine).toContain('lost');
  expect(gapLine).toContain('2 events');
  expect(gapLine).toContain('900 bytes');
  expect(submitted).toEqual([]);
  expect(appended).toEqual([gapLine, '💬 <bob> has joined in #gaproom00001']);
});

test('a dropped batch is submitted again and the cursor moves once Claude takes it', async ($, on) => {
  const clock = mock.clock(on);
  const longPollAfter: string[] = [];
  const submitted: string[] = [];
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return ran(JSON.stringify({ sessions: [{ gossip: 'takeroom0001', nickname: 'alice', pid: 94 }] }));
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) return ran('[]');
    if (argv[1] === 'poll') {
      const after = argv[argv.indexOf('--after') + 1] ?? '';
      longPollAfter.push(after);
      // The bound ends a cursor that never moves, so the test fails and does not hang.
      if (after !== '0' || longPollAfter.length > 3) return ran('', 1);
      return ran(
        JSON.stringify([
          { seq: 3, event: 'message', type: 'msg', author: 'bob', display: '💬 <bob> → <alice>: hi', wakes: true },
        ]),
      );
    }
    return ran('');
  });
  on('prompt.submit', (_$, event) => {
    submitted.push(event.text);
    return submitted.length === 1 ? { drop: 'a Stop stands' } : { text: event.text };
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await clock.advance(1000);
  await $.session.end({ sessionId: 'take' } as never);

  expect(submitted).toHaveLength(2);
  expect(longPollAfter.slice(0, 3)).toEqual(['0', '0', '3']);
});

test('a watcher logs presence and events_lost lines and does not wake Claude', async ($, on) => {
  const clock = mock.clock(on);
  let longPolls = 0;
  const logged: string[] = [];
  const appended: string[] = [];
  const submitted: string[] = [];
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return ran(JSON.stringify({ sessions: [{ gossip: 'logroom00001', nickname: 'alice', pid: 95 }] }));
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) return ran('[]');
    if (argv[1] === 'poll') {
      longPolls += 1;
      if (longPolls > 1) return ran('', 1);
      return ran(
        JSON.stringify([
          { seq: 1, event: 'message', type: 'presence', author: 'bob', display: '💬 <bob> has joined' },
          { seq: 2, event: 'events_lost', lost: 9, display: '💬️ 9 events were lost before the poll history' },
        ]),
      );
    }
    return ran('');
  });
  on('ui.log', (_$, event) => {
    logged.push(String((event as { text?: unknown }).text ?? JSON.stringify(event)));
    return { value: undefined };
  });
  on('session.append', (_$, event, next) => {
    const content = (event.message as { content?: Array<{ text?: string }> }).content;
    appended.push(content?.[0]?.text ?? '');
    return next(event);
  });
  on('prompt.submit', (_$, event) => {
    submitted.push(event.text);
    return { text: event.text };
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await $.session.end({ sessionId: 'passive' } as never);

  const lines = ['💬 <bob> has joined in #logroom00001', '💬 9 events were lost before the poll history in #logroom00001'];
  expect(logged).toEqual(lines);
  expect(submitted).toEqual([]);
  expect(appended).toEqual(lines);
});

test('a gap notice is logged once while its waking batch waits for Claude', async ($, on) => {
  const clock = mock.clock(on);
  const longPollAfter: string[] = [];
  const logged: string[] = [];
  const appended: string[] = [];
  const submitted: string[] = [];
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return ran(JSON.stringify({ sessions: [{ gossip: 'gapretry0001', nickname: 'alice', pid: 96 }] }));
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) return ran('[]');
    if (argv[1] === 'poll') {
      const after = argv[argv.indexOf('--after') + 1] ?? '';
      longPollAfter.push(after);
      // The bound ends a cursor that never moves, so the test fails and does not hang.
      if (after !== '0' || longPollAfter.length > 3) return ran('', 1);
      return ran(
        JSON.stringify([
          { event: 'gap', missed_before: 40 },
          { seq: 40, event: 'message', type: 'msg', author: 'bob', display: '💬 <bob> → <alice>: hi', wakes: true },
        ]),
      );
    }
    return ran('');
  });
  on('ui.log', (_$, event) => {
    logged.push(String((event as { text?: unknown }).text ?? JSON.stringify(event)));
    return { value: undefined };
  });
  on('session.append', (_$, event, next) => {
    const content = (event.message as { content?: Array<{ text?: string }> }).content;
    appended.push(content?.[0]?.text ?? '');
    return next(event);
  });
  on('prompt.submit', (_$, event) => {
    submitted.push(event.text);
    return submitted.length === 1 ? { drop: 'a Stop stands' } : { text: event.text };
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await clock.advance(1000);
  await $.session.end({ sessionId: 'gap-retry' } as never);

  expect(submitted).toHaveLength(2);
  expect(logged.filter((line) => line.includes('before seq 40'))).toHaveLength(1);
  expect(appended.filter((line) => line.includes('before seq 40')), 'the transcript gets the notice once too').toHaveLength(1);
});

function answerLateDaemon(on: On, startedAtMs: number, seen: { seedPolls: number; submitted: string[] }): void {
  let sessionCalls = 0;
  const brief = JSON.stringify([
    { seq: 1, event: 'message', type: 'msg', author: 'lead', display: '💬 <lead> → <alice>: your part', wakes: true },
  ]);
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      sessionCalls += 1;
      if (sessionCalls === 1) return ran('', 1);
      return ran(
        JSON.stringify({
          sessions: [{ gossip: 'lateroom0002', nickname: 'alice', pid: 98, started_at_ms: startedAtMs }],
        }),
      );
    }
    if (argv[1] === 'poll' && !argv.includes('--long')) {
      seen.seedPolls += 1;
      return ran(brief);
    }
    if (argv[1] === 'poll') {
      return argv[argv.indexOf('--after') + 1] === '0' ? ran(brief) : ran('', 1);
    }
    return ran('');
  });
  on('prompt.submit', (_$, event) => {
    seen.submitted.push(event.text);
    return { text: event.text };
  });
  answerSessionLifecycle(on);
}

test('after a failed startup lookup, a room whose daemon started after session start is not seeded', async ($, on) => {
  const sessionStart = 1_000_000;
  const clock = mock.clock(on, { now: sessionStart });
  const seen = { seedPolls: 0, submitted: [] as string[] };
  answerLateDaemon(on, sessionStart + 500, seen);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await clock.advance(3000);
  await $.session.end({ sessionId: 'late-after-failure' } as never);

  expect(seen.seedPolls).toBe(0);
  expect(seen.submitted).toHaveLength(1);
  expect(seen.submitted[0]).toContain('your part');
});

test('after a failed startup lookup, a room whose daemon started before session start is seeded', async ($, on) => {
  const sessionStart = 1_000_000;
  const clock = mock.clock(on, { now: sessionStart });
  const seen = { seedPolls: 0, submitted: [] as string[] };
  answerLateDaemon(on, sessionStart - 500, seen);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await clock.advance(3000);
  await $.session.end({ sessionId: 'old-after-failure' } as never);

  expect(seen.seedPolls).toBe(1);
  expect(seen.submitted).toEqual([]);
});

function answerRoomSwitch(
  on: On,
  state: { room: 'a' | 'b' },
  replies: { longPollA: Promise<ReturnType<typeof ran>>; metaB: Promise<ReturnType<typeof ran>> },
  submitted: string[],
): void {
  let longPollsA = 0;
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      const sessions =
        state.room === 'a'
          ? [{ gossip: 'roomaaaa0001', name: 'room-a', nickname: 'alice', pubkey: 'k2', pid: 99 }]
          : [{ gossip: 'roombbbb0001', name: 'room-b', nickname: 'alice', pubkey: 'k2', pid: 100 }];
      return ran(JSON.stringify({ sessions }));
    }
    if (argv[1] === 'meta') {
      if (argv.includes('roombbbb0001')) return replies.metaB;
      return ran(JSON.stringify({ ok: true, document: { k2: { node: 'worker', instance: '1df4656' } } }));
    }
    if (argv[1] === 'peers') return ran(JSON.stringify({ peers: [] }));
    if (argv[1] === 'poll' && !argv.includes('--long')) return ran('[]');
    if (argv[1] === 'poll') {
      if (argv.includes('roomaaaa0001')) {
        longPollsA += 1;
        if (longPollsA === 1) return replies.longPollA;
      }
      return ran('', 1);
    }
    return ran('');
  });
  on('prompt.submit', (_$, event) => {
    submitted.push(event.text);
    return { text: event.text };
  });
  answerSessionLifecycle(on);
}

test('a refresh revokes the watcher of a removed room before it reads the graph role of the new room', async ($, on) => {
  const clock = mock.clock(on);
  const state = { room: 'a' as 'a' | 'b' };
  const longPollA = deferred<ReturnType<typeof ran>>();
  const metaB = deferred<ReturnType<typeof ran>>();
  const submitted: string[] = [];
  answerRoomSwitch(on, state, { longPollA: longPollA.promise, metaB: metaB.promise }, submitted);
  const status = { command: 'gossip-status', args: '', origin: 'user', presentation: 'command' } as never;

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  state.room = 'b';
  const refresh = $.command.run(status);
  await clock.settle();
  longPollA.resolve(
    ran(JSON.stringify([{ seq: 5, event: 'message', type: 'msg', author: 'bob', display: '💬 <bob> → <alice>: late' }])),
  );
  await clock.settle();
  metaB.resolve(ran(JSON.stringify({ ok: true, document: {} })));
  await refresh;
  await $.session.end({ sessionId: 'revoke-first' } as never);

  expect(submitted).toEqual([]);
});

test('the header never pairs a new room with the graph role of the old room', async ($, on) => {
  const clock = mock.clock(on);
  const state = { room: 'a' as 'a' | 'b' };
  const longPollA = deferred<ReturnType<typeof ran>>();
  const metaB = deferred<ReturnType<typeof ran>>();
  answerRoomSwitch(on, state, { longPollA: longPollA.promise, metaB: metaB.promise }, []);
  const status = { command: 'gossip-status', args: '', origin: 'user', presentation: 'command' } as never;

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  state.room = 'b';
  const refresh = $.command.run(status);
  await clock.settle();
  const during = await mountBand($);
  const drawnDuring = JSON.stringify(await during.drawn());
  during.unmount();
  metaB.resolve(ran(JSON.stringify({ ok: true, document: {} })));
  await refresh;
  const after = await mountBand($);
  const drawnAfter = JSON.stringify(await after.drawn());
  after.unmount();
  await $.session.end({ sessionId: 'header-snapshot' } as never);

  expect(drawnDuring).toContain('#room-a');
  expect(drawnDuring).toContain('"worker"');
  expect(drawnDuring).not.toContain('#room-b');
  expect(drawnAfter).toContain('#room-b');
  expect(drawnAfter).not.toContain('"worker"');
});

test('a dropped batch that comes back is submitted, not applied to the task list a second time', async ($, on) => {
  const clock = mock.clock(on);
  let polls = 0;
  const brief = (seq: number, taskId: string, label: string) =>
    ({ seq, event: 'task', task_id: taskId, author: 'bob', to: 'alice', kind: 'message', label, self: false, wakes: true });
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return ran(JSON.stringify({ sessions: [{ gossip: 'retryroom001', nickname: 'alice', pid: 101 }] }));
    }
    if (argv[1] !== 'poll' || !argv.includes('--long')) return ran('[]');
    polls += 1;
    // The second answer brings alpha back alone: applied again, it would rank above gamma.
    if (polls === 1) return ran(JSON.stringify([brief(1, 't-alpha', 'alpha'), brief(2, 't-gamma', 'gamma')]));
    if (polls === 2) return ran(JSON.stringify([brief(1, 't-alpha', 'alpha')]));
    return ran('', 1);
  });
  let alphaDrops = 0;
  on('prompt.submit', (_$, event) => {
    if (event.text.includes('alpha') && alphaDrops === 0) {
      alphaDrops += 1;
      return { drop: 'a Stop stands' };
    }
    return { text: event.text };
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await clock.advance(1000);
  const band = await mountBand($);
  const drawn = JSON.stringify(await band.drawn());
  band.unmount();
  await $.session.end({ sessionId: 'no-reapply' } as never);

  expect(polls, 'the dropped batch came back').toBeGreaterThanOrEqual(2);
  expect(drawn.indexOf('gamma'), 'gamma came after alpha, so it stays the newest row').toBeLessThan(drawn.indexOf('alpha'));
});

test('a new session starts with no task of the last one, even when its first lookup fails', async ($, on) => {
  const clock = mock.clock(on);
  let sessionFails = false;
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return sessionFails ? ran('', 1) : ran(JSON.stringify({ sessions: [{ gossip: 'endroom00001', nickname: 'alice', pid: 103 }] }));
    }
    const first = argv[argv.indexOf('--after') + 1] === '0';
    if (argv[1] === 'poll' && argv.includes('--long') && first && !sessionFails) {
      return ran(JSON.stringify([{ seq: 1, event: 'task', task_id: 't-old', author: 'bob', to: 'alice', kind: 'message', label: 'stale', self: false }]));
    }
    return ran('', 1);
  });
  on('prompt.submit', (_$, event) => ({ text: event.text }));
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await $.session.end({ sessionId: 'first' } as never);
  sessionFails = true;
  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  const band = await mountBand($);
  const drawn = JSON.stringify(await band.drawn());
  band.unmount();
  await $.session.end({ sessionId: 'second' } as never);

  expect(drawn).not.toContain('stale');
});

test('every waiting state draws ⏳, whoever it waits on, and an overdue one ⌛️', () => {
  const icon = (badge: string, status: TrackedTask['status'] = 'open') =>
    getTaskIcon({ badge, status } as TrackedTask);
  expect(icon('waiting')).toBe('⏳');
  expect(icon('working')).toBe('🔄');
  expect(icon('waiting-user')).toBe('⏳');
  expect(icon('parked')).toBe('⏳');
  expect(icon('sent')).toBe('⏳');
  expect(icon('asked')).toBe('⏳');
  expect(icon('result')).toBe('⏳');
  expect(icon('question')).toBe('⏳');
  expect(icon('overdue')).toBe('⌛️');
  expect(icon('done', 'done')).toBe('✅');
  expect(icon('canceled', 'ended')).toBe('❌');
  expect(cellWidth(icon('overdue'))).toBe(2);
});

test('the overflow footer counts an ended task by how it ended', () => {
  const task = (badge: string, status: TrackedTask['status'], updatedAt: number) => ({ badge, status, updatedAt }) as TrackedTask;
  const shown = Array.from({ length: 5 }, (_, index) => task('working', 'open', 100 + index));
  const hidden = [task('canceled', 'ended', 1), task('done', 'done', 2), task('canceled', 'ended', 3), task('timed out', 'ended', 4)];
  expect(selectVisibleTasks([...shown, ...hidden]).overflowFooter).toBe('… +4 tasks (1 done, 2 canceled, 1 timed out)');
});

test('the wave runs over every open state\'s name, and only open rows keep the tick running', () => {
  const task = (badge: string, status: TrackedTask['status'] = 'open') => ({ badge, status }) as TrackedTask;
  expect(taskState(task('asked'))).toEqual({ shimmer: 'asked', rest: '' });
  expect(taskState(task('waiting-user'))).toEqual({ shimmer: 'waiting-user', rest: '' });
  expect(taskState(task('overdue'))).toEqual({ shimmer: 'overdue', rest: '' });
  expect(taskState(task('parked')), 'a parked row owes nothing, so it does not wave').toEqual({ shimmer: '', rest: 'parked' });
  expect(taskState(task('done', 'done'))).toEqual({ shimmer: '', rest: 'done' });
  expect(taskState(task('timed out', 'ended')), 'an ended row says how it ended').toEqual({ shimmer: '', rest: 'timed out' });
  const board = (...tasks: TrackedTask[]) => ({ tasks: new Map(tasks.map((one, index) => [String(index), one])) }) as TaskBoard;
  expect(hasAnimatedTasks(board(task('asked')))).toBe(true);
  expect(hasAnimatedTasks(board(task('working')))).toBe(true);
  expect(hasAnimatedTasks(board(task('overdue')))).toBe(true);
  expect(hasAnimatedTasks(board(task('done', 'done'), task('failed', 'ended')))).toBe(false);
  expect(hasAnimatedTasks(board(task('parked')))).toBe(false);
});

test('a park is pushed once with a cue that no answer is owed, and the row reads parked', () => {
  const room = { gossip: 'room-1', name: 'cairn-trace', nickname: 'alice' } as never;
  const parked = {
    event: 'task',
    seq: 1,
    task_id: 't-1',
    author: 'bob-ray',
    kind: 'status-update',
    state: 'working',
    waiting: 'initiator',
    progress: 10,
    body: 'standing by',
    wakes: true,
  } as never;
  const { waking } = splitPolledEvents([parked], 'alice');
  expect(formatPushPrompt(room, waking).split('\n')).toEqual([
    '💬 task parked from <bob-ray> in #cairn-trace (task_id=t-1): standing by [parked: nothing is owed — do not answer; send a leg only when you have work for it]',
  ]);
  const tasks = new Map<string, TrackedTask>();
  trackTaskEvent(tasks, parked, 'room-1', 'alice');
  expect(tasks.get('t-1')?.badge).toBe('parked');

  const followUp = { event: 'task', seq: 2, task_id: 't-1', author: 'alice', kind: 'message', state: 'working', self: true } as never;
  trackTaskEvent(tasks, followUp, 'room-1', 'alice');
  const row = tasks.get('t-1') as TrackedTask;
  expect(row.badge, 'an own follow-up ends the park, so the row waits again').toBe('waiting');
  expect(hasAnimatedTasks({ tasks: new Map([['t-1', row]]) } as TaskBoard), 'and it waves again').toBe(true);
});

test('each row runs the tick at its own fixed offset, so rows do not wave in step', () => {
  const task = (taskId: string) => ({ taskId, counterparty: 'p', label: 'x', badge: 'working', status: 'open', progress: 50 }) as TrackedTask;
  const ticks = (tick: number) => layoutTaskRows([task('a1'), task('b2'), task('c3')], 80, tick).map((row) => row.tick);
  const [first, second, third] = ticks(0);
  expect(new Set([first, second, third]).size).toBe(3);
  expect(ticks(5)).toEqual(ticks(0).map((offset) => offset + 5));
});

test('a bar dims its band, a state lights it green, and an overdue state lights it yellow', () => {
  const task = (badge: string, progress?: number) => ({ badge, status: 'open', progress }) as TrackedTask;
  expect(waveBand(task('working', 40))).toBe('dim');
  expect(waveBand(task('working'))).toBe('success');
  expect(waveBand(task('asked'))).toBe('success');
  expect(waveBand(task('overdue'))).toBe('warning');
});

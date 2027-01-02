import type { On } from 'claude-code';
import { type Engine, expect, mock, test } from 'claude-code/testing';
import {
  agentGossipBin,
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
  PARKED_CUE,
  formatTaskRow,
  layoutTaskRows,
  formatTaskSummaryHeader,
  formatToolSummary,
  readWatchAnswer,
  isHiddenByEnv,
  isWorkingTask,
  parseSessionRoom,
  selectVisibleTasks,
  shouldHideCompletedTasks,
  splitPolledEvents,
  splitShimmerSegments,
  syncRefreshed,
  syncTaskBoard,
  trackedTaskOf,
  truncate,
  type TaskBoard,
  type TaskRow,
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
  // Room and nickname refs are the blue of the terminal's palette.
  expect(barJson).toContain('{"color":"ansi256(4)"},"children":["#swift-cedar"]');
  expect(barJson).toContain('{"color":"ansi256(4)"},"children":["<alice>"]');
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

test('the header shows the role of the session as it is', () => {
  const room = { gossip: 'abc123', name: 'dawn-abyss', nickname: 'equal-stoop', peer_count: 4 };
  expect(formatAbovePromptText({ ...room, role: 'reviewer of the docs' })).toBe(
    '💬 on #dawn-abyss as <equal-stoop> with 4 peers · reviewer of the docs',
  );
  expect(formatAbovePromptText(room)).toBe('💬 on #dawn-abyss as <equal-stoop> with 4 peers');
});

test('a watch answer is read once for every harness: repeats, gaps, notices and the seq to ack', () => {
  const watched = (events: unknown[], tasks?: unknown[]) => JSON.stringify({ events, ...(tasks ? { tasks } : {}) });
  const row = { id: 't-1', peer: 'bob', direction: 'sent', state: 'working', label: 'build it' };
  const answer = watched(
    [
      { event: 'gap', missed_before: 10 },
      { seq: 11, event: 'message', type: 'presence', subtype: 'joined', author: 'bob', display: '💬 <bob> has joined' },
      { seq: 12, event: 'message', type: 'msg', author: 'bob', to: 'alice', display: '💬 <bob> → <alice>: hi', wakes: true, repeat: true },
    ],
    [row],
  );
  const batch = readWatchAnswer(answer, 'alice');
  expect(batch?.tasks, "the daemon's task list comes with the events").toEqual([row]);
  expect(batch?.gap?.missed_before, 'a gap reported for the first time is logged').toBe(10);
  expect(batch?.fresh.map((ev) => ev.seq), 'a repeat is not applied or logged again').toEqual([11]);
  expect(batch?.waking.map((ev) => ev.seq), 'a turn still to deliver stays in the turn').toEqual([12]);
  expect(batch?.through, 'the ack covers the batch').toBe(12);
  expect(batch?.roomChanged, 'a join changes the header').toBe(true);

  const gapOnly = readWatchAnswer(watched([{ event: 'gap', missed_before: 40 }]), 'alice');
  expect(gapOnly?.tasks, 'an answer with no list leaves the task list as it is').toBeNull();
  expect(gapOnly?.through, 'a gap alone is confirmed up to the seq before it').toBe(39);
  expect(gapOnly?.ackWithoutTurn, 'a gap is confirmed with no turn').toBe(true);
  const repeatedGap = readWatchAnswer(watched([{ event: 'gap', missed_before: 40, repeat: true }]), 'alice');
  expect(repeatedGap?.gap, 'a gap reported before is not logged again').toBeNull();
  expect(repeatedGap?.anyGap?.missed_before, 'a harness that posts the gap in its turn still sees it').toBe(40);

  expect(readWatchAnswer('{"shutdown":true}', 'alice')?.shutdown, 'a stopped daemon ends the watch').toBe(true);
  expect(readWatchAnswer('{"ok":false,"error":"x"}', 'alice'), 'an error is no batch: the loop retries').toBeNull();
  expect(readWatchAnswer('[]', 'alice'), 'a bare event array is no answer of this binary').toBeNull();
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

test("draws the daemon's rows like native todo", () => {
  const live = emptyTaskBoard();
  const brief = { id: 't-1', peer: 'stack-mast', direction: 'sent', label: 'calculate 10!' } as const;
  const drawn = (row: Partial<TaskRow>) => {
    syncTaskBoard(live, [{ ...brief, state: 'working', ...row }], 'room-1');
    return formatTaskRow(live.tasks.get('t-1')!);
  };
  expect(drawn({ state: 'submitted' })).toBe('⏳ <stack-mast>  waiting  calculate 10!');
  expect(drawn({ progress: 50 })).toBe('🔄 <stack-mast>  ●●●●●○○○○○  calculate 10!');
  expect(drawn({ state: 'input-required', review: true, progress: 75 })).toBe('⏳ <stack-mast>  result  calculate 10!');
  expect(drawn({ state: 'completed' })).toBe('✅ <stack-mast>  done  calculate 10!');

  const rows: TaskRow[] = [{ id: 't-7', peer: 'stack-mast', direction: 'sent', state: 'working', label: 'task 7' }];
  for (let idx = 6; idx >= 2; idx -= 1) {
    rows.push({ id: `t-${idx}`, peer: 'stack-mast', direction: 'sent', state: 'completed', label: `task ${idx}` });
  }
  rows.push({ ...brief, state: 'completed' });
  syncTaskBoard(live, rows, 'room-1');
  const tasks = live.tasks;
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

test('a task that opens and completes between two lists restarts the hide timer', () => {
  const longAgo = 0;
  const now = longAgo + 10 * COMPLETED_TASKS_HIDE_MS;
  const board = emptyTaskBoard();
  const old: TaskRow = { id: 'old', peer: 'bob', direction: 'sent', state: 'completed', label: 'old one' };
  syncTaskBoard(board, [old], 'room-1', longAgo);
  expect(board.phase).toEqual({ kind: 'closed', at: longAgo });

  syncTaskBoard(board, [old], 'room-1', now);
  expect(board.phase, 'the same list keeps the timer').toEqual({ kind: 'closed', at: longAgo });

  syncTaskBoard(board, [{ id: 'new', peer: 'bob', direction: 'sent', state: 'completed', label: 'sum 2+2' }, old], 'room-1', now);
  expect(board.phase).toEqual({ kind: 'closed', at: now });
  expect(shouldHideCompletedTasks(board, now)).toBe(false);
});

/** With `redraws`, `ui.invalidate` stays the engine's own, so a mounted band draws again as it would. */
function answerSessionLifecycle(
  on: On,
  env: Record<string, string> = {},
  { redraws = false }: { redraws?: boolean } = {},
): void {
  on('env.get', (_$, event) => ({ value: env[event.name] }));
  on('command.register', (_$, event) => ({ value: { command: event.name } }));
  if (!redraws) on('ui.invalidate', () => ({ value: undefined }));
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

test('the plugin runs the binary plug wrote in, or the one on PATH when not installed', () => {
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

function answerRoleRoom(
  on: On,
  role: () => string | undefined,
  env: Record<string, string> = {},
  lifecycle: { redraws?: boolean } = {},
): void {
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    if (event.argv[1] !== 'session') return ran('', 1);
    return ran(
      JSON.stringify({
        sessions: [
          {
            gossip: 'roleroom0001',
            name: 'dawn-abyss',
            nickname: 'equal-stoop',
            pubkey: 'k2',
            peer_count: 4,
            pid: 80,
            role: role(),
          },
        ],
      }),
    );
  });
  answerSessionLifecycle(on, env, lifecycle);
}

test('the band header shows the role, its change, and its end', async ($, on) => {
  const clock = mock.clock(on);
  let role: string | undefined = 'reviewer of the docs';
  answerRoleRoom(on, () => role);
  const drawnBand = async () => {
    const band = await mountBand($);
    const drawn = JSON.stringify(await band.drawn());
    band.unmount();
    return drawn;
  };
  const after = async (next: string | undefined) => {
    role = next;
    await clock.advance(15000);
    await clock.settle();
    return drawnBand();
  };

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  const first = await drawnBand();
  const changed = await after('release captain');
  const gone = await after(undefined);
  await $.session.end({ sessionId: 'role' } as never);

  expect(first).toContain('"reviewer of the docs"');
  expect(changed).toContain('"release captain"');
  expect(changed).not.toContain('reviewer of the docs');
  expect(gone).toContain('#dawn-abyss');
  expect(gone).not.toContain('release captain');
  expect(gone).not.toContain(' · ');
});

test('a role change alone makes the mounted header draw again', async ($, on) => {
  const clock = mock.clock(on);
  let role = 'reviewer of the docs';
  answerRoleRoom(on, () => role, {}, { redraws: true });

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  const band = await mountBand($);
  const before = JSON.stringify(await band.drawn());
  role = 'release captain';
  await clock.advance(15000);
  await clock.settle();
  const after = JSON.stringify(await band.drawn());
  band.unmount();
  await $.session.end({ sessionId: 'redraw' } as never);

  expect(before).toContain('"reviewer of the docs"');
  expect(after).toContain('"release captain"');
});

test('AGENT_GOSSIP_HIDE_HEADER=1 hides the header', async ($, on) => {
  const clock = mock.clock(on);
  answerRoleRoom(on, () => 'reviewer of the docs', { AGENT_GOSSIP_HIDE_HEADER: '1' });

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  const band = await mountBand($);
  const drawn = JSON.stringify(await band.drawn());
  band.unmount();
  await $.session.end({ sessionId: 'hidden' } as never);

  expect(drawn).not.toContain('#dawn-abyss');
  expect(drawn).not.toContain('reviewer of the docs');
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
    if (argv[1] === 'poll') {
      longPolls += 1;
      if (longPolls > 1) return ran('', 1);
      return ran(
        JSON.stringify({
          events: [{ seq: 1, event: 'task', task_id: 't-8', author: 'lead', to: 'alice', kind: 'message', label: 'count files', self: false }],
          tasks: [{ id: 't-8', peer: 'lead', direction: 'received', state: 'submitted', label: 'count files' }],
        }),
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

test('every color of the band and the tool rows is one of the terminal palette, with no theme key', async ($, on) => {
  const clock = mock.clock(on);
  const task = (id: string, state: string, more: Record<string, unknown> = {}) => ({
    id,
    peer: 'lead',
    direction: 'received',
    state,
    label: id,
    ...more,
  });
  let longPolls = 0;
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    if (event.argv[1] === 'session') {
      return ran(
        JSON.stringify({ sessions: [{ gossip: 'colorroom001', name: 'dawn-abyss', nickname: 'alice', pid: 82, role: 'worker' }] }),
      );
    }
    if (event.argv[1] === 'poll') {
      longPolls += 1;
      if (longPolls > 1) return ran('', 1);
      return ran(
        JSON.stringify({
          events: [],
          tasks: [task('done', 'completed'), task('gone', 'canceled'), task('busy', 'working', { progress: 50 })],
        }),
      );
    }
    return ran('');
  });
  on('prompt.submit', () => ({ drop: 'recorded by the test' }));
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.advance(5000);
  const band = await mountBand($);
  const drawn = [JSON.stringify(await band.drawn())];
  band.unmount();
  for (const isErrored of [false, true]) {
    const row = await mountTool($, 'ToolResult', { tool: 'mcp__plugin_gossip_mcp__send_msg', output: 'ok', isErrored });
    drawn.push(JSON.stringify(await row.drawn()));
    row.unmount();
  }
  await $.session.end({ sessionId: 'colors' } as never);

  const colors = drawn.join('').matchAll(/"(?:color|backgroundColor)":"([^"]*)"/g);
  expect([...new Set([...colors].map((match) => match[1]))].sort()).toEqual(
    [1, 2, 4, 6].map((index) => `ansi256(${index})`),
  );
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
    '🔄 <kelp-triple>  ●●●●●●●●●○  measure',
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
  expect(row.stateShimmer).toBe('●●●○○○○○○○');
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
  expect(cellWidth('●○◌…✓'), 'the bar, the ellipsis and a check mark are one cell each').toBe(5);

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
    splitShimmerSegments('●●●●●●●○○○', step)
      .map((segment) => (segment.lit ? `[${segment.text}]` : segment.text))
      .join('');
  const frames = Array.from({ length: 14 }, (_, step) => frame(step));
  expect(frames).toContain('●●●●●[●●○]○○');
  expect(frames).toContain('●●●●●●●[○○○]');
  expect(frame(0)).toBe('●●●●●●●○○○');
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
      if (argv[1] === 'poll') {
        longPolls += 1;
        if (longPolls === 1) {
          return ran(
            JSON.stringify({
              events: [{ seq: 1, event: 'task', task_id: 't-9', author: 'lead', to: 'alice', kind: 'message', label: 'count files', self: false }],
              tasks: [{ id: 't-9', peer: 'lead', direction: 'received', state: 'submitted', label: 'count files' }],
            }),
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

test('a refresh asked during a run gets one more run after it, shared by every call made meanwhile', async ($, on) => {
  let sessionCalls = 0;
  const firstRun = deferred<ReturnType<typeof ran>>();
  on('process.run', (_$, event) => {
    if (event.argv[1] === 'session') {
      sessionCalls += 1;
      return sessionCalls === 1 ? firstRun.promise : ran(JSON.stringify({ sessions: [] }));
    }
    return ran('');
  });
  on('ui.invalidate', () => ({ value: undefined }));
  on('process.hookEnv', () => ({ value: {} }));

  const status = { command: 'gossip-status', args: '', origin: 'user', presentation: 'command' } as never;
  const first = $.command.run(status);
  await Promise.resolve();
  const later = [$.command.run(status), $.command.run(status)];
  firstRun.resolve(ran(JSON.stringify({ sessions: [] })));
  await Promise.all([first, ...later]);

  expect(sessionCalls, 'the run in flight, then one run for both calls that came during it').toBe(2);
});

/**
 * A daemon for the watch loop: each `poll --watch` gets the next answer of `answers` (a batch, or a
 * promise to settle later), then the empty answer of a quiet park; each `ack` is recorded.
 */
function answerWatch(
  on: On,
  room: Record<string, unknown> | (() => Record<string, unknown> | null),
  answers: Array<unknown[] | { events: unknown[]; tasks?: TaskRow[] } | Promise<ReturnType<typeof ran>>>,
  seen: { watches: number; acks: number[] },
): void {
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      const current = typeof room === 'function' ? room() : room;
      return ran(JSON.stringify({ sessions: current ? [current] : [] }));
    }
    if (argv[1] === 'poll' && argv.includes('--watch')) {
      const answer = answers[seen.watches];
      seen.watches += 1;
      if (answer instanceof Promise) return answer;
      return ran(JSON.stringify(Array.isArray(answer) ? { events: answer } : (answer ?? { events: [] })));
    }
    if (argv[1] === 'ack') {
      seen.acks.push(Number(argv[argv.indexOf('--through') + 1]));
      return ran('{"ok":true}');
    }
    return ran('');
  });
}

test('a room joined mid-session delivers its first brief, with no seed to swallow it', async ($, on) => {
  const clock = mock.clock(on);
  let joined = false;
  const seen = { watches: 0, acks: [] as number[] };
  const submitted: string[] = [];
  const brief = { seq: 2, event: 'message', type: 'msg', author: 'lead', display: '💬 <lead> → <alice>: your part', wakes: true };
  answerWatch(on, () => (joined ? { gossip: 'lateroom0001', nickname: 'alice', pid: 79 } : null), [[brief]], seen);
  on('prompt.submit', (_$, event) => {
    submitted.push(event.text);
    return { text: event.text };
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  joined = true;
  await clock.advance(15000);
  await $.session.end({ sessionId: 'late' } as never);

  expect(submitted).toHaveLength(1);
  expect(submitted[0]).toContain('your part');
  expect(seen.acks, 'the delivered turn is confirmed').toEqual([2]);
});

test('a waking batch that Claude Code drops is not confirmed', async ($, on) => {
  const clock = mock.clock(on);
  const seen = { watches: 0, acks: [] as number[] };
  const submitted: string[] = [];
  const hi = { seq: 3, event: 'message', type: 'msg', author: 'bob', display: '💬 <bob> → <alice>: hi', wakes: true };
  answerWatch(on, { gossip: 'droproom0001', nickname: 'alice', pid: 78 }, [[hi]], seen);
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
  expect(seen.acks, 'a turn that never entered stays pending in the daemon').toEqual([]);
  expect(seen.watches, 'the loop watches again for the pending turn').toBeGreaterThan(1);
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

test('a task_gap in review says that the result is missing, and a question does not', () => {
  const room = { gossip: 'abc123456789', name: 'cairn-trace', nickname: 'alice' };
  const gap = { seq: 1, event: 'task_gap', task_id: 't-1', peer: 'dave-oak', state: 'input-required', is_visible: false, wakes: true };
  expect(formatPushPrompt(room, [{ ...gap, review: true, missing_result: 1, after_result: 0 }]), 'the agent must not approve a result that it never got').toContain('do not approve');
  expect(formatPushPrompt(room, [{ ...gap, text: 'which port?' }]), 'a question has its own words').not.toContain('approve');
});

test('a missing result says what to ask for, and an older one asks for no approval', () => {
  const room = { gossip: 'abc123456789', name: 'cairn-trace', nickname: 'alice' };
  const gap = { seq: 1, event: 'task_gap', task_id: 't-1', peer: 'dave-oak', missing_result: 4, after_result: 2, is_visible: false, wakes: true };
  const open = formatPushPrompt(room, [{ ...gap, state: 'input-required', review: true }]);
  expect(open, 'the worker could answer with its last result alone').toContain('everything after the result with seq 2');
  expect(open, 'a result is missing').toContain('do not approve');
  const over = formatPushPrompt(room, [{ ...gap, state: 'completed' }]);
  expect(over, 'an ended task refuses a follow-up').toContain('takes no follow-up');
  const late = { seq: 2, event: 'task', kind: 'artifact-update', task_id: 't-1', author: 'dave-oak', body: 'part 1', older_result: 4, wakes: true };
  const shown = formatPushPrompt(room, [late]);
  expect(shown, 'the agent must not take it for the current result').toContain('an older result (seq 4)');
  expect(shown, 'it is not in review').not.toContain('approve: true');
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
    '💬 task overdue in #cairn-trace (task_id=t-1, alarm 1) [check: a2a_call GetTask, then a follow-up on the task asking for a check-in]: no check-in from <bob-ray> for 10 min',
    '💬 task overdue in #cairn-trace (task_id=t-2, alarm 3) [last automatic nudge: tell the user, and cancel only if they ask]: no check-in from <bob-ray> for 30 min',
    "💬 task overdue in #cairn-trace (task_id=t-3, alarm 1) [send a follow-up on this task_id with the brief's key ask; never start a new task]: no check-in from <bob-ray> for 10 min, not picked up",
  ]);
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

test('an approved task_gap takes no turn', () => {
  const gap = { seq: 1, event: 'task_gap', task_id: 't-1', peer: 'bob-ray', state: 'completed', approved: true, is_visible: false, wakes: false };
  const { notices, waking } = splitPolledEvents([gap] as never, 'alice');
  expect([notices.length, waking.length], 'the agent sent the approval, so the end is no news').toEqual([0, 0]);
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

test('a poll that answers an error object waits before the next poll', async ($, on) => {
  const clock = mock.clock(on);
  let longPolls = 0;
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return ran(JSON.stringify({ sessions: [{ gossip: 'errroom00001', nickname: 'alice', pid: 91 }] }));
    }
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

test('a daemon that dies with no shutdown answer frees the watcher for the next room', async ($, on) => {
  const clock = mock.clock(on);
  let sessions = [{ gossip: 'deadroom0001', nickname: 'alice', pid: 94 }];
  const polled: string[] = [];
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') return ran(JSON.stringify({ sessions }));
    if (argv[1] === 'poll') {
      polled.push(argv[argv.indexOf('--gossip') + 1] ?? '');
      return ran('', 1);
    }
    return ran('');
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  sessions = [];
  for (let second = 0; second < 5; second += 1) await clock.advance(1000);
  const pollsOnceGone = polled.length;
  for (let second = 0; second < 5; second += 1) await clock.advance(1000);
  const pollsLater = polled.length;
  sessions = [{ gossip: 'nextroom0001', nickname: 'alice', pid: 95 }];
  await clock.advance(15000);
  await clock.settle();
  await $.session.end({ sessionId: 'dead-room' } as never);

  expect(pollsLater, 'the dead room is polled no more').toBe(pollsOnceGone);
  expect(polled, 'the slow check finds the next room').toContain('nextroom0001');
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
    ran(JSON.stringify({ events: [{ seq: 5, event: 'message', type: 'msg', author: 'bob', display: '💬 <bob> → <alice>: hi', wakes: true }] })),
  );
  await clock.settle();
  const pollsBeforeRetry = longPolls;
  await clock.advance(1000);
  const successorPolled = longPolls > pollsBeforeRetry;
  await $.session.end({ sessionId: 'back-room' } as never);

  expect(submitted).toEqual([]);
  expect(successorPolled).toBe(true);
});

test('a gap marker logs the loss, is not an event, and is confirmed with no turn', async ($, on) => {
  const clock = mock.clock(on);
  const seen = { watches: 0, acks: [] as number[] };
  const logged: string[] = [];
  const appended: string[] = [];
  const submitted: string[] = [];
  answerWatch(
    on,
    { gossip: 'gaproom00001', nickname: 'alice', pid: 93 },
    [
      [
        { event: 'gap', missed_before: 40, lost_to_bytes: 2, lost_bytes: 900 },
        { seq: 40, event: 'message', type: 'presence', author: 'bob', display: '💬 <bob> has joined' },
      ],
    ],
    seen,
  );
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
  expect(seen.acks, 'the gap is confirmed through the batch, so the daemon stops reporting it').toEqual([40]);
});

test('a dropped batch is submitted again and confirmed once Claude takes it', async ($, on) => {
  const clock = mock.clock(on);
  const seen = { watches: 0, acks: [] as number[] };
  const submitted: string[] = [];
  const hi = (repeat: boolean) => ({
    seq: 3, event: 'message', type: 'msg', author: 'bob', display: '💬 <bob> → <alice>: hi', wakes: true, ...(repeat ? { repeat } : {}),
  });
  answerWatch(on, { gossip: 'takeroom0001', nickname: 'alice', pid: 94 }, [[hi(false)], [hi(true)]], seen);
  on('prompt.submit', (_$, event) => {
    submitted.push(event.text);
    return submitted.length === 1 ? { drop: 'a Stop stands' } : { text: event.text };
  });
  answerSessionLifecycle(on);

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  await clock.advance(1000);
  await $.session.end({ sessionId: 'take' } as never);

  expect(submitted, 'the repeat of the dropped turn is delivered').toHaveLength(2);
  expect(seen.acks, 'only the turn that entered is confirmed').toEqual([3]);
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
    if (argv[1] === 'poll') {
      longPolls += 1;
      if (longPolls > 1) return ran('', 1);
      return ran(
        JSON.stringify({
          events: [
            { seq: 1, event: 'message', type: 'presence', author: 'bob', display: '💬 <bob> has joined' },
            { seq: 2, event: 'events_lost', lost: 9, display: '💬️ 9 events were lost before the poll history' },
          ],
        }),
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
  const seen = { watches: 0, acks: [] as number[] };
  const logged: string[] = [];
  const appended: string[] = [];
  const submitted: string[] = [];
  const hi = (repeat: boolean) => ({
    seq: 40, event: 'message', type: 'msg', author: 'bob', display: '💬 <bob> → <alice>: hi', wakes: true, ...(repeat ? { repeat } : {}),
  });
  answerWatch(
    on,
    { gossip: 'gapretry0001', nickname: 'alice', pid: 96 },
    [
      [{ event: 'gap', missed_before: 40 }, hi(false)],
      [{ event: 'gap', missed_before: 40, repeat: true }, hi(true)],
    ],
    seen,
  );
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
  expect(seen.acks).toEqual([40]);
});

test('a watcher of a room that left delivers nothing when its watch answers late', async ($, on) => {
  const clock = mock.clock(on);
  let room: 'a' | 'b' = 'a';
  const lateA = deferred<ReturnType<typeof ran>>();
  const seen = { watches: 0, acks: [] as number[] };
  const submitted: string[] = [];
  answerWatch(
    on,
    () =>
      room === 'a'
        ? { gossip: 'roomaaaa0001', name: 'room-a', nickname: 'alice', pid: 99 }
        : { gossip: 'roombbbb0001', name: 'room-b', nickname: 'alice', pid: 100 },
    [lateA.promise],
    seen,
  );
  on('prompt.submit', (_$, event) => {
    submitted.push(event.text);
    return { text: event.text };
  });
  answerSessionLifecycle(on);
  const status = { command: 'gossip-status', args: '', origin: 'user', presentation: 'command' } as never;

  await $.session.start({ cwd: '/tmp' } as never);
  await clock.settle();
  room = 'b';
  await $.command.run(status);
  await clock.settle();
  lateA.resolve(
    ran(JSON.stringify({ events: [{ seq: 5, event: 'message', type: 'msg', author: 'bob', display: '💬 <bob> → <alice>: late', wakes: true }] })),
  );
  await clock.settle();
  await $.session.end({ sessionId: 'revoke-first' } as never);

  expect(submitted).toEqual([]);
  expect(seen.acks).toEqual([]);
});

test("a dropped batch that comes back as a repeat is submitted, and the task list keeps the daemon's order", async ($, on) => {
  const clock = mock.clock(on);
  const seen = { watches: 0, acks: [] as number[] };
  const brief = (seq: number, taskId: string, label: string, repeat = false) => ({
    seq, event: 'task', task_id: taskId, author: 'bob', to: 'alice', kind: 'message', label, self: false, wakes: true,
    ...(repeat ? { repeat } : {}),
  });
  // The second answer brings alpha back alone, as a repeat: the list still ranks gamma, the newer, first.
  const list: TaskRow[] = [
    { id: 't-gamma', peer: 'bob', direction: 'received', state: 'working', label: 'gamma' },
    { id: 't-alpha', peer: 'bob', direction: 'received', state: 'working', label: 'alpha' },
  ];
  answerWatch(
    on,
    { gossip: 'retryroom001', nickname: 'alice', pid: 101 },
    [
      { events: [brief(1, 't-alpha', 'alpha'), brief(2, 't-gamma', 'gamma')], tasks: list },
      { events: [brief(1, 't-alpha', 'alpha', true)], tasks: list },
    ],
    seen,
  );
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

  expect(seen.watches, 'the dropped batch came back').toBeGreaterThanOrEqual(2);
  expect(drawn.indexOf('gamma'), 'gamma came after alpha, so it stays the newest row').toBeLessThan(drawn.indexOf('alpha'));
});

test('a new session starts with no task of the last one, even when its first lookup fails', async ($, on) => {
  const clock = mock.clock(on);
  let sessionFails = false;
  let staleServed = false;
  on('process.hookEnv', () => ({ value: { CLAUDE_PID: '4242' } }));
  on('process.run', (_$, event) => {
    const argv = event.argv;
    if (argv[1] === 'session') {
      return sessionFails ? ran('', 1) : ran(JSON.stringify({ sessions: [{ gossip: 'endroom00001', nickname: 'alice', pid: 103 }] }));
    }
    // The daemon serves the stale brief once: a watch never shows a quiet event twice.
    const first = !sessionFails && !staleServed;
    if (argv[1] === 'poll' && argv.includes('--watch') && first) {
      staleServed = true;
      const stale = { id: 't-old', peer: 'bob', direction: 'received', state: 'working', label: 'stale' };
      return ran(JSON.stringify({ events: [], tasks: [stale] }));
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
  const hidden = [task('canceled', 'ended', 1), task('done', 'done', 2), task('canceled', 'ended', 3), task('failed', 'ended', 4)];
  expect(selectVisibleTasks([...shown, ...hidden]).overflowFooter).toBe('… +4 tasks (1 done, 1 failed, 2 canceled)');
});

test('the wave runs over every open state\'s name, and only open rows keep the tick running', () => {
  const task = (badge: string, status: TrackedTask['status'] = 'open') => ({ badge, status }) as TrackedTask;
  expect(taskState(task('asked'))).toEqual({ shimmer: 'asked', rest: '' });
  expect(taskState(task('waiting-user'))).toEqual({ shimmer: 'waiting-user', rest: '' });
  expect(taskState(task('overdue'))).toEqual({ shimmer: 'overdue', rest: '' });
  expect(taskState(task('parked'))).toEqual({ shimmer: 'parked', rest: '' });
  expect(taskState(task('done', 'done'))).toEqual({ shimmer: '', rest: 'done' });
  expect(taskState(task('rejected', 'ended')), 'an ended row says how it ended').toEqual({ shimmer: '', rest: 'rejected' });
  const board = (...tasks: TrackedTask[]) => ({ tasks: new Map(tasks.map((one, index) => [String(index), one])) }) as TaskBoard;
  expect(hasAnimatedTasks(board(task('asked')))).toBe(true);
  expect(hasAnimatedTasks(board(task('working')))).toBe(true);
  expect(hasAnimatedTasks(board(task('overdue')))).toBe(true);
  expect(hasAnimatedTasks(board(task('done', 'done'), task('failed', 'ended')))).toBe(false);
  expect(hasAnimatedTasks(board(task('parked')))).toBe(true);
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
    '💬 task parked from <bob-ray> in #cairn-trace (task_id=t-1) [parked: nothing is owed — do not answer; send a leg only when you have work for it]: standing by',
  ]);
  const row = trackedTaskOf({ id: 't-1', peer: 'bob-ray', direction: 'sent', state: 'working', label: 'build it', waiting: 'initiator' }, 'room-1', 1);
  expect(row.badge).toBe('parked');
  expect(waveBand(row), 'a parked row waits, so it waves dim').toBe('dim');
});

test('a park that only a reply showed is pushed once as a park, with nothing owed', () => {
  const room = { gossip: 'room-1', name: 'cairn-trace', nickname: 'alice' } as never;
  const gap = {
    event: 'task_gap',
    seq: 3,
    task_id: 't-2',
    peer: 'bob-ray',
    state: 'working',
    waiting: 'initiator',
    text: 'standing by',
    wakes: true,
  } as never;
  expect(formatPushPrompt(room, [gap])).toBe(
    `💬 task parked from <bob-ray> in #cairn-trace (task_id=t-2) ${PARKED_CUE}: standing by`,
  );
});

test('each row runs the tick at its own fixed offset, so rows do not wave in step', () => {
  const task = (taskId: string) => ({ taskId, counterparty: 'p', label: 'x', badge: 'working', status: 'open', progress: 50 }) as TrackedTask;
  const ticks = (tick: number) => layoutTaskRows([task('a1'), task('b2'), task('c3')], 80, tick).map((row) => row.tick);
  const [first, second, third] = ticks(0);
  expect(new Set([first, second, third]).size).toBe(3);
  expect(ticks(5)).toEqual(ticks(0).map((offset) => offset + 5));
});

test('a bar lights its band green, attention yellow, and any other wait dim', () => {
  const task = (badge: string, progress?: number) => ({ badge, status: 'open', progress }) as TrackedTask;
  expect(waveBand(task('working', 40))).toBe('success');
  expect(waveBand(task('overdue'))).toBe('warning');
  for (const badge of ['waiting-user', 'question', 'result']) expect(waveBand(task(badge)), badge).toBe('warning');
  for (const badge of ['working', 'waiting', 'asked', 'sent', 'parked']) {
    expect(waveBand(task(badge)), badge).toBe('dim');
  }
});

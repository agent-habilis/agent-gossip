import { describe, expect, test } from 'bun:test';
import fs from 'node:fs';
import path from 'node:path';

import {
  codeSpans,
  commandTurn,
  formatToolSummary,
  hiddenParts,
  isGossipToolName,
  noticeSegments,
  paintSegments,
  resolveBin,
  roomEtiquette,
  skillCommand,
  widgetLines,
} from '../agent-gossip/core';
import {
  COMPLETED_TASKS_HIDE_MS,
  MAX_TRACKED_TASKS,
  type TaskBoard,
  applyTaskEvents,
  emptyTaskBoard,
  formatPushPrompt,
  INITIATOR_TASK_CUE,
  RESULT_CUE,
  WORKER_TASK_CUE,
  formatStatusSection,
  graphRoleOf,
  pruneTasks,
  splitPolledEvents,
  splitShimmerSegments,
  syncRefreshed,
  trackTaskEvent,
} from '../agent-gossip/gossip-core';

const room = { gossip: 'g1', name: 'dagger', nickname: 'me', pubkey: 'pk-me', peer_count: 3 };
const emptyBoard = (): TaskBoard => emptyTaskBoard();
const shown = { header: false, taskList: false };
const boardWithTask = (): TaskBoard => {
  const board = emptyBoard();
  applyTaskEvents(board, [{ event: 'task', task_id: 't', kind: 'message', author: 'p', label: 'fix' }], 'g1', 'me');
  return board;
};

describe('resolveBin', () => {
  test('the environment wins over the installed path', () => {
    expect(resolveBin({ AGENT_GOSSIP_BIN: '/x/agent-gossip' })).toBe('/x/agent-gossip');
  });
  test('an extension plug has not filled in falls back to PATH', () => {
    expect(resolveBin({})).toBe('agent-gossip');
  });
});

describe('syncRefreshed', () => {
  test('only a sync that rewrote this agent asks for a reload', () => {
    expect(syncRefreshed('{"changed":["claude-code","pi"]}', 'pi')).toBe(true);
    expect(syncRefreshed('{"changed":["claude-code"]}', 'pi')).toBe(false);
    expect(syncRefreshed('{"changed":[]}', 'pi')).toBe(false);
  });
  test('an old binary without --sync, or no output, asks for nothing', () => {
    expect(syncRefreshed(null, 'pi')).toBe(false);
    expect(syncRefreshed('error: unexpected argument', 'pi')).toBe(false);
  });
});

describe('hiddenParts', () => {
  test('only 1 and true hide a part', () => {
    expect(hiddenParts({ AGENT_GOSSIP_HIDE_HEADER: '1' })).toEqual({ header: true, taskList: false });
    expect(hiddenParts({ AGENT_GOSSIP_HIDE_TASK_LIST: ' TRUE ' })).toEqual({ header: false, taskList: true });
    expect(hiddenParts({ AGENT_GOSSIP_HIDE_HEADER: 'yes', AGENT_GOSSIP_HIDE_TASK_LIST: '' })).toEqual({
      header: false,
      taskList: false,
    });
    expect(hiddenParts({})).toEqual({ header: false, taskList: false });
  });
});

describe('formatToolSummary', () => {
  test('only the agent-gossip server tools are gossip tools', () => {
    expect(isGossipToolName('mcp__agent_gossip__send_broadcast')).toBe(true);
    expect(isGossipToolName('bash')).toBe(false);
    expect(isGossipToolName('mcp__other__send_broadcast')).toBe(false);
    expect(isGossipToolName(undefined)).toBe(false);
  });
  test('a call is one line that says what it did', () => {
    expect(formatToolSummary('send_broadcast', { text: 'hi all' }, null)).toBe(
      'gossip: broadcast sent ("hi all")',
    );
    expect(formatToolSummary('send_msg', { to: 'tester', text: 'x' }, null)).toBe('gossip: msg → <tester>');
    expect(formatToolSummary('task_status', { state: 'completed', note: 'done' }, null)).toBe(
      'gossip: task completed ("done")',
    );
    expect(formatToolSummary('task_artifact', { text: 'File count: 0' }, null)).toBe(
      'gossip: artifact sent ("File count: 0")',
    );
    expect(formatToolSummary('a2a_call', { to: 'tester', method: 'message/send' }, null)).toBe(
      'gossip: message/send → <tester>',
    );
  });
  test('the result fills in what the call could not know', () => {
    expect(formatToolSummary('join_gossip', { gossip: 'abc' }, '{"name":"e2e-push"}')).toBe(
      'gossip: joined #e2e-push',
    );
    expect(formatToolSummary('fetch_messages', {}, '{"messages":[{},{}]}')).toBe('gossip: 2 events');
    expect(formatToolSummary('fetch_messages', {}, 'not json')).toBe('gossip: 0 events');
  });
});

describe('splitPolledEvents', () => {
  test("the daemon's verdict decides what wakes the agent, and its own events never do", () => {
    const events = [
      { seq: 1, event: 'message', author: 'peer', body: 'hi', wakes: true },
      { seq: 2, event: 'message', author: 'me', body: 'echo', wakes: true },
      { seq: 3, event: 'task', task_id: 't', state: 'working', author: 'p', wakes: false },
      { seq: 4, event: 'checkin_due', task_id: 't', is_visible: false, wakes: true },
    ];
    expect(splitPolledEvents(events, 'me').waking.map((ev) => ev.seq)).toEqual([1, 4]);
  });
  test('a broadcast wakes the agent even when it names another peer, and presence is a notice', () => {
    const { notices, waking } = splitPolledEvents(
      [
        { event: 'message', type: 'broadcast', author: 'tester', body: '@agy-e2e hi', display: 'x', wakes: true },
        { event: 'message', type: 'presence', author: 'agy-e2e', display: 'joined', wakes: true },
      ],
      'pi-e2e',
    );
    expect(waking.map((ev) => ev.display)).toEqual(['x']);
    expect(notices.map((ev) => ev.display)).toEqual(['joined']);
  });
  test('an overdue alarm wakes the agent only while the daemon says so, else it is a notice', () => {
    const { notices, waking } = splitPolledEvents(
      [
        { seq: 1, event: 'task_overdue', task_id: 'o', peer: 'p', alarm: 1, display: 'a', wakes: true },
        { seq: 2, event: 'task_overdue', task_id: 'o', peer: 'p', alarm: 4, display: 'b', wakes: false },
      ],
      'me',
    );
    expect(waking.map((ev) => ev.seq)).toEqual([1]);
    expect(notices.map((ev) => ev.seq)).toEqual([2]);
  });
});

describe('formatPushPrompt', () => {
  test('an overdue alarm carries its number and the cue for what to do', () => {
    const alarm = (fields: Record<string, unknown>) =>
      formatPushPrompt(room, [{ event: 'task_overdue', task_id: 'T1', peer: 'p', age_secs: 600, alarm: 1, ...fields }]);
    expect(alarm({})).toBe(
      '💬 task overdue in #dagger (task_id=T1, alarm 1): no check-in from <p> for 10 min [check: a2a_call GetTask, then a follow-up on the task asking for a check-in]',
    );
    expect(alarm({ alarm: 3, last_nudge: true })).toContain('[last automatic nudge: tell the user, and cancel only if they ask]');
    expect(alarm({ not_picked_up: true })).toContain(
      "not picked up [send a follow-up on this task_id with the brief's key ask; never start a new task]",
    );
  });
  test('names the room and the author, as the Claude Code plugin does', () => {
    const text = formatPushPrompt(room, [{ event: 'message', author: 'peer', body: 'hello' }]);
    expect(text).toBe('💬 in #dagger, <peer>: hello');
  });
  test('a task carries its id so the model can answer it', () => {
    const text = formatPushPrompt(room, [{ event: 'task', kind: 'message', author: 'p', task_id: 'T1', body: 'do it' }]);
    expect(text).toContain('task_id=T1');
  });
  test('a brief names the worker tools, so a weak model answers with them and not with send_msg', () => {
    const text = formatPushPrompt(room, [{ event: 'task', kind: 'message', author: 'p', task_id: 'T1', body: 'do it' }]);
    expect(text.endsWith(WORKER_TASK_CUE)).toBe(true);
  });
  test('a result names the approval and a question the reply, so the task does not stall on review', () => {
    for (const [kind, cue] of [
      ['artifact-update', RESULT_CUE],
      ['status-update', INITIATOR_TASK_CUE],
    ]) {
      const text = formatPushPrompt(room, [
        { event: 'task', kind, state: 'input-required', author: 'w', task_id: 'T2', body: 'here' },
      ]);
      expect(text.endsWith(cue)).toBe(true);
    }
  });
});

describe('task board', () => {
  test(`keeps at most ${MAX_TRACKED_TASKS} tasks when fed 10 times as many`, () => {
    const tasks = new Map();
    for (let index = 0; index < MAX_TRACKED_TASKS * 10; index += 1) {
      trackTaskEvent(tasks, { event: 'task', task_id: `t${index}`, kind: 'message', author: 'p' }, 'g1', 'me');
    }
    expect(tasks.size).toBe(MAX_TRACKED_TASKS);
    expect(tasks.has(`t${MAX_TRACKED_TASKS * 10 - 1}`)).toBe(true);
  });
  test('a task that closes starts the hide timer, and the list hides after it', () => {
    const board = emptyBoard();
    applyTaskEvents(board, [{ event: 'task', task_id: 't', kind: 'message', author: 'p' }], 'g1', 'me', 0);
    applyTaskEvents(board, [{ event: 'task', task_id: 't', state: 'completed', author: 'p' }], 'g1', 'me', 10);
    expect(board.phase).toEqual({ kind: 'closed', at: 10 });
    expect(widgetLines(null, null, board, shown, 10)).toBeDefined();
    expect(widgetLines(null, null, board, shown, 10 + COMPLETED_TASKS_HIDE_MS)).toBeUndefined();
  });
  test('an own brief shows the task at once, waiting on the peer, and an own cancel ends it as canceled', () => {
    const tasks = new Map();
    const brief = { event: 'task', task_id: 't', kind: 'message', state: 'submitted', author: 'me', to: 'p', label: 'Compute 10!', self: true };
    expect(trackTaskEvent(tasks, brief, 'g1', 'me')).toBe(true);
    expect(tasks.get('t')).toMatchObject({ counterparty: 'p', badge: 'waiting', status: 'open', label: 'Compute 10!' });
    trackTaskEvent(tasks, { ...brief, state: 'canceled' }, 'g1', 'me');
    expect(tasks.get('t')).toMatchObject({ badge: 'canceled', status: 'ended' });
  });
  test('a park reads parked, and an own follow-up after it waits again', () => {
    const tasks = new Map();
    const park = { event: 'task', task_id: 't', kind: 'status-update', state: 'working', waiting: 'initiator', author: 'p', progress: 0 };
    trackTaskEvent(tasks, park, 'g1', 'me');
    expect(tasks.get('t')).toMatchObject({ badge: 'parked', status: 'open' });
    // A follow-up event carries the state the task has after it: working.
    const followUp = { event: 'task', task_id: 't', kind: 'message', state: 'working', author: 'me', self: true };
    trackTaskEvent(tasks, followUp, 'g1', 'me');
    expect(tasks.get('t')).toMatchObject({ badge: 'waiting', status: 'open' });
  });
  test('an own follow-up on a result waits, and one on a wait for the user keeps that wait', () => {
    const tasks = new Map();
    const followUp = { event: 'task', task_id: 't', kind: 'message', state: 'working', author: 'me', self: true };
    trackTaskEvent(tasks, { event: 'task', task_id: 't', kind: 'artifact-update', state: 'input-required', author: 'p' }, 'g1', 'me');
    expect(tasks.get('t')).toMatchObject({ badge: 'result' });
    trackTaskEvent(tasks, followUp, 'g1', 'me');
    expect(tasks.get('t')).toMatchObject({ badge: 'waiting' });
    trackTaskEvent(tasks, { event: 'task', task_id: 't', kind: 'status-update', state: 'working', waiting: 'user', author: 'p' }, 'g1', 'me');
    expect(tasks.get('t')).toMatchObject({ badge: 'waiting-user' });
    trackTaskEvent(tasks, followUp, 'g1', 'me');
    expect(tasks.get('t')).toMatchObject({ badge: 'waiting-user' });
  });
  test("a peer's follow-up keeps the worker's wait on its user, and otherwise sets the worker working", () => {
    const tasks = new Map();
    const inbound = { event: 'task', task_id: 't', kind: 'message', state: 'working', author: 'p' };
    trackTaskEvent(tasks, { event: 'task', task_id: 't', kind: 'status-update', state: 'working', waiting: 'user', author: 'me', self: true }, 'g1', 'me');
    expect(tasks.get('t')).toMatchObject({ badge: 'waiting-user' });
    trackTaskEvent(tasks, inbound, 'g1', 'me');
    expect(tasks.get('t')).toMatchObject({ badge: 'waiting-user' });
    trackTaskEvent(tasks, { event: 'task', task_id: 't', kind: 'artifact-update', state: 'input-required', author: 'me', self: true }, 'g1', 'me');
    expect(tasks.get('t')).toMatchObject({ badge: 'sent' });
    trackTaskEvent(tasks, inbound, 'g1', 'me');
    expect(tasks.get('t')).toMatchObject({ badge: 'working' });
  });
  test('leaving a room drops its tasks', () => {
    const board = emptyBoard();
    applyTaskEvents(board, [{ event: 'task', task_id: 't', kind: 'message', author: 'p' }], 'g1', 'me');
    pruneTasks(board, new Set());
    expect(board.tasks.size).toBe(0);
  });
});

describe('graphRoleOf', () => {
  test("the agent's own entry is the one under its pubkey", () => {
    const doc = { 'pk-me': { nickname: 'me', node: 'leader', instance: 'hive' }, other: { nickname: 'me', node: 'x' } };
    expect(graphRoleOf(doc, room)).toEqual({ node: 'leader', instance: 'hive' });
  });
  test('with a pubkey and no entry, a same-nickname entry is not ours', () => {
    expect(graphRoleOf({ other: { nickname: 'me', node: 'x' } }, room)).toBeNull();
  });
});

describe('widgetLines', () => {
  test('the header alone has no blank line under it', () => {
    expect(widgetLines(room, { node: 'leader', instance: 'hive' }, emptyBoard(), shown, 0)).toEqual([
      '💬 on #dagger as <me> with 3 peers · leader in graph hive',
    ]);
  });
  test('a blank line separates the header from the task list', () => {
    const board = emptyBoard();
    applyTaskEvents(board, [{ event: 'task', task_id: 't', kind: 'message', author: 'p', label: 'fix' }], 'g1', 'me');
    const lines = widgetLines(room, null, board, shown, 0) ?? [];
    expect(lines[1]).toBe('');
    expect(lines[2]).toBe('0/1 tasks done · 1 in progress');
    expect(lines[3]).toBe('🔄 <p>  working  fix');
  });
  test('AGENT_GOSSIP_HIDE_HEADER leaves only the tasks, with no blank line and the 💬 mark', () => {
    expect(widgetLines(room, null, emptyBoard(), { header: true, taskList: false }, 0)).toBeUndefined();
    expect(widgetLines(room, null, boardWithTask(), { header: true, taskList: false }, 0)?.[0]).toBe(
      '💬 0/1 tasks done · 1 in progress',
    );
  });
  test('AGENT_GOSSIP_HIDE_TASK_LIST leaves only the header, with no blank line', () => {
    expect(widgetLines(room, null, boardWithTask(), { header: false, taskList: true }, 0)).toEqual([
      '💬 on #dagger as <me> with 3 peers',
    ]);
  });
  test('a closed row is one dim run, with no accented nick that would reset the color inside it', () => {
    const board = emptyBoard();
    applyTaskEvents(board, [{ event: 'task', task_id: 'o', kind: 'message', author: 'p', label: 'open' }], 'g1', 'me');
    applyTaskEvents(board, [{ event: 'task', task_id: 'd', kind: 'message', author: 'q', label: 'done' }], 'g1', 'me');
    applyTaskEvents(board, [{ event: 'task', task_id: 'd', state: 'completed', author: 'q' }], 'g1', 'me');
    applyTaskEvents(board, [{ event: 'task', task_id: 'x', kind: 'message', author: 'r', label: 'gone' }], 'g1', 'me');
    applyTaskEvents(board, [{ event: 'task', task_id: 'x', state: 'canceled', author: 'r' }], 'g1', 'me');
    const paint = {
      accent: (text: string) => `<a>${text}</a>`,
      dim: (text: string) => `<d>${text}</d>`,
      success: (text: string) => `<s>${text}</s>`,
      warning: (text: string) => `<w>${text}</w>`,
      error: (text: string) => `<e>${text}</e>`,
    };
    const rows = (widgetLines(null, null, board, shown, 0, 80, paint) ?? []).slice(1);
    const closed = rows.find((line) => line.includes('✅'));
    expect(closed).toBe('<d>✅ <q>  </d><s>done      </s><d>done</d>');
    expect(rows.find((line) => line.includes('❌'))).toBe('<d>❌ <r>  </d><e>canceled  </e><d>gone</d>');
    expect(rows.find((line) => line.includes('🔄')), 'an open row keeps its accent').toContain('<a><p></a>');
  });
  test('both hidden clears the widget', () => {
    expect(widgetLines(room, null, boardWithTask(), { header: true, taskList: true }, 0)).toBeUndefined();
  });
});

describe('shimmer', () => {
  test('a lit band of three characters walks over a working task', () => {
    expect(splitShimmerSegments('abcdefgh', 6)).toEqual([
      { text: 'abc', lit: false },
      { text: 'def', lit: true },
      { text: 'gh', lit: false },
    ]);
    expect(splitShimmerSegments('abcdefgh', 0)).toEqual([{ text: 'abcdefgh', lit: false }]);
  });
  // A row's wave starts at its own offset, so each test reads the rows over a whole cycle of ticks.
  const paint = {
    accent: (text: string) => text,
    dim: (text: string) => text,
    success: (text: string) => `<s>${text}</s>`,
    warning: (text: string) => `<w>${text}</w>`,
    error: (text: string) => `<e>${text}</e>`,
  };
  const rowsOverACycle = (board: ReturnType<typeof emptyBoard>) =>
    Array.from({ length: 30 }, (_, tick) => (widgetLines(room, null, board, shown, 0, 80, paint, tick) ?? []).at(-1) ?? '');
  test('an open task waves a band of the success color', () => {
    const board = emptyBoard();
    applyTaskEvents(board, [{ event: 'task', task_id: 'w', kind: 'message', author: 'p', label: 'fix' }], 'g1', 'me');
    const rows = rowsOverACycle(board);
    expect(rows.some((row) => row.includes('<s>'))).toBe(true);
    expect(rows.some((row) => row.includes('<w>'))).toBe(false);
  });
  test('a working task with progress dims the band over its bar', () => {
    const board = emptyBoard();
    applyTaskEvents(board, [{ event: 'task', task_id: 'b', kind: 'message', author: 'p', label: 'fix' }], 'g1', 'me');
    applyTaskEvents(board, [{ event: 'task', task_id: 'b', state: 'working', author: 'p', progress: 50 }], 'g1', 'me');
    const dimmed = { ...paint, dim: (text: string) => `<d>${text}</d>` };
    const rows = Array.from({ length: 30 }, (_, tick) => (widgetLines(room, null, board, shown, 0, 80, dimmed, tick) ?? []).at(-1) ?? '');
    expect(rows.some((row) => row.includes('<d>■'))).toBe(true);
    expect(rows.some((row) => row.includes('<s>'))).toBe(false);
  });
  test('an overdue task, a wait and a warning, waves a band of the warning color', () => {
    const board = emptyBoard();
    applyTaskEvents(board, [{ event: 'task_overdue', task_id: 'o', peer: 'p', label: 'fix' }], 'g1', 'me');
    const rows = rowsOverACycle(board);
    expect(rows.some((row) => row.startsWith('⌛️ <p>  ') && row.includes('<w>'))).toBe(true);
    expect(rows.some((row) => row.includes('<s>'))).toBe(false);
  });
});

describe('/gossip-status', () => {
  test('prints the same table as Claude Code, with peer meta escaped', () => {
    const text = formatStatusSection(
      room,
      [{ nickname: 'agy', pubkey: 'pk-agy', path: 'direct', last_seen_secs_ago: 2 }],
      { 'pk-me': { model: 'qwen', harness: 'pi' }, 'pk-agy': { model: 'a|b', cwd: 'x\ny' } },
    );
    expect(text).toContain('💬 `#dagger` · 2 peers · join `g1`');
    expect(text).toContain('| `<me> (you)` | — | qwen | pi |');
    expect(text).toContain('a\\|b');
    expect(text).toContain('x y');
  });
});

describe('/gossip-* commands', () => {
  const skills = path.join(import.meta.dir, '../../claude-code/skills');
  const commands = fs
    .readdirSync(skills)
    .map((skill) => skillCommand(skill, fs.readFileSync(path.join(skills, skill, 'SKILL.md'), 'utf8')));

  test('a skill with CRLF line ends is still a command', () => {
    const command = skillCommand('ping', '---\r\nname: ping\r\ndescription: Ping the room\r\n---\r\nRun /gossip:ping.\r\n');
    expect(command?.description).toBe('Ping the room');
    expect(command?.brief).toBe('Run /gossip-ping.');
  });

  test("are the Claude Code plugin's /gossip:* skills, spelled the pi way", () => {
    expect(commands.map((command) => command?.name).sort()).toEqual(
      [
        'broadcast', 'create', 'discover', 'join', 'leave', 'meta', 'msg', 'orchestrate', 'ping',
        'reattach', 'review', 'state', 'task', 'topic', 'topology',
      ].map((name) => `gossip-${name}`),
    );
    for (const command of commands) {
      expect(command?.description).not.toBe('');
      expect(command?.brief).not.toContain('/gossip:');
      expect(command?.brief).not.toStartWith('---');
    }
  });
  test('a command that needs an argument prints its usage instead of starting a turn', () => {
    const join = commands.find((command) => command?.name === 'gossip-join');
    expect(join && commandTurn(join, '')).toEqual({ usage: '💬 usage: /gossip-join {hash} [--nickname=<nick>] [--password=<pw>]' });
    expect(join && commandTurn(join, 'abc')).toEqual({ prompt: `${join?.brief}\n\nARGUMENTS: abc` });
  });
  test('a command with no usage line runs on no argument', () => {
    const task = commands.find((command) => command?.name === 'gossip-task');
    expect(task && commandTurn(task, '')).toEqual({ prompt: task?.brief ?? '' });
  });
  test('a file with no frontmatter is no command', () => {
    expect(skillCommand('x', '# just a heading')).toBeNull();
  });
});

describe('room etiquette', () => {
  test('tells the model to pass its own model id when it joins', () => {
    expect(roomEtiquette('qwen4-max')).toContain('model: "qwen4-max"');
    expect(roomEtiquette(undefined)).not.toContain('model:');
  });
});

describe('room log lines', () => {
  const where = { name: 'e2e-push', gossip: 'g1' };
  const marked = (segments: ReturnType<typeof noticeSegments>) =>
    paintSegments(segments, { ref: (text) => `[${text}]`, code: (text) => `{${text}}` });

  test('presence names the peer and the room as refs, with no backtick', () => {
    const joined = { event: 'message', type: 'presence', subtype: 'joined', author: 'agy-e2e', display: '💬️ `<agy-e2e>` has joined' };
    expect(marked(noticeSegments(joined, where))).toBe('💬 [<agy-e2e>] has joined in [#e2e-push]');
    expect(marked(noticeSegments({ ...joined, subtype: 'left' }, where))).toBe('💬 [<agy-e2e>] has left in [#e2e-push]');
  });
  test('a broadcast keeps its text plain and only the code its author wrote as code', () => {
    const ev = { event: 'message', type: 'broadcast', author: 'tester', body: '@agy-e2e run `ls -la` now' };
    expect(marked(noticeSegments(ev, where))).toBe('💬 [<tester>]: @agy-e2e run {ls -la} now in [#e2e-push]');
  });
  test('a direct message names its recipient', () => {
    const ev = { event: 'message', type: 'msg', author: 'tester', to: 'pi-e2e', body: 'hi' };
    expect(marked(noticeSegments(ev, where))).toBe('💬 [<tester>] → [<pi-e2e>]: hi in [#e2e-push]');
  });
  test('a task line names both ends and its state', () => {
    const ev = { event: 'task', kind: 'status-update', state: 'working', author: 'agy-e2e', to: 'tester', body: 'Counting files' };
    expect(marked(noticeSegments(ev, where))).toBe('💬 task status-update working [<agy-e2e>] → [<tester>]: Counting files in [#e2e-push]');
  });
  test('an unknown event falls back to its display, with its code spans styled', () => {
    const ev = { event: 'state', type: 'state', author: 'cc-e2e', display: '💬️ `<cc-e2e>` changed shared state' };
    expect(marked(noticeSegments(ev, where))).toBe('💬 [<cc-e2e>] changed shared state in [#e2e-push]');
  });
  test('no segment ever holds a backtick', () => {
    for (const segment of codeSpans('a `<x>` b `#room` c `code` d')) expect(segment.text).not.toContain('`');
  });
});

describe('the collapsed push prompt', () => {
  test('leaves out every cue gossip-core appends for the agent, and the task id of the header', async () => {
    const gossipCore = await import('../agent-gossip/gossip-core');
    const { compactPushPrompt } = await import('../agent-gossip/prompt-summary');
    const cues = Object.entries(gossipCore).filter(([name]) => name.endsWith('_CUE'));
    expect(cues.length, 'gossip-core still names its cues *_CUE').toBeGreaterThan(0);
    for (const [name, cue] of cues) {
      expect(compactPushPrompt(`💬 task from <p> in #room (task_id=t-1): body ${cue}`), name).toBe('💬 task from <p> in #room: body');
    }
  });
});

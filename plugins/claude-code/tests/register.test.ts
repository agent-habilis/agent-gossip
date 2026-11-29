import type { On } from 'claude-code';
import { expect, test } from 'claude-code/testing';
import {
  filterPushableEvents,
  formatAbovePromptText,
  formatPushPrompt,
  formatToolSummary,
  isGossipToolName,
  parseSessionList,
  register,
} from '../hooks/register';

const DEFAULT_SCROLL = {
  offset: 0,
  total: 0,
  visible: 30,
  atTop: true,
  atBottom: true,
} as const;

const DEFAULT_VIEW = {
  columns: 100,
  rows: 30,
} as const;

test('session.start registers commands and returns cleanly even on conflict', async ($, on) => {
  const registered: string[] = [];
  on('command.register', (_$, event) => {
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
  expect(registered).toContain('gossip');
  expect(registered).toContain('gossip-create');
  expect(registered).toContain('gossip-join');
  expect(registered).toContain('gossip-msg');
  expect(registered).toContain('gossip-broadcast');
  expect(registered).toContain('gossip-task');
  expect(registered).toContain('gossip-orchestrate');
  expect(registered).toContain('gossip-review');
  expect(registered).not.toContain('gossip-list');
});

test('running /gossip opens the agent-gossip pane and renders UI', async ($, on) => {
  const opened: unknown[] = [];
  const procCalls: unknown[] = [];
  on('process.run', (_$, event) => {
    procCalls.push(event);
    return {
      value: {
        stdout: JSON.stringify([
          { gossip: 'abc123456789', name: 'swift-cedar', nickname: 'alice', peer_count: 3 },
        ]),
        stderr: '',
        exitCode: 0,
        isStdoutTruncated: false,
        isStderrTruncated: false,
      },
    };
  });
  on('ui.open', (_$, event) => {
    opened.push(event);
    return { value: { id: event.id, opened: true } as never };
  });
  on('ui.invalidate', () => ({ value: undefined }));
  on('state.get', () => ({ value: { value: undefined, version: 0 } as never }));

  await $.command.run({
    command: 'gossip',
    args: '',
    origin: 'user',
    presentation: 'command',
  } as never);
  expect(opened.length).toBe(1);

  const mounted = await $.ui.mount({
    plugin: 'agent-gossip',
    surface: 'terminal',
    component: 'Pane',
    props: {
      title: 'agent-gossip',
      isFocused: true,
      bodyColumns: 100,
      placement: 'dock',
      scroll: DEFAULT_SCROLL,
      view: DEFAULT_VIEW,
    } as never,
    requestId: 'agent-gossip',
    viewport: { columns: 100, rows: 30 },
  });
  const paneJson = JSON.stringify(await mounted.drawn());
  expect(paneJson).toContain('agent-gossip');
  expect(paneJson).toContain('#swift-cedar');
  mounted.unmount();

  const bar = await $.ui.mount({
    plugin: 'agent-gossip',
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
  bar.unmount();
});

test('identifies and formats agent-gossip MCP tool rows compactly', () => {
  expect(isGossipToolName('mcp__agent-gossip__send_broadcast')).toBe(true);
  expect(isGossipToolName('mcp__other__tool')).toBe(false);

  expect(
    formatToolSummary(
      'mcp__agent-gossip__send_broadcast',
      { text: 'hello peers' },
      '{"ok":true}',
    ),
  ).toBe('gossip: broadcast sent ("hello peers")');

  expect(
    formatToolSummary('mcp__agent-gossip__send_msg', { to: 'apex-raven' }, '{"ok":true}'),
  ).toBe('gossip: msg → <apex-raven>');

  expect(
    formatToolSummary('mcp__agent-gossip__create_gossip', { name: 'swift-cedar' }, '{}'),
  ).toBe('gossip: created #swift-cedar');

  expect(
    formatToolSummary(
      'mcp__agent-gossip__discover_gossips',
      {},
      JSON.stringify({ gossips: [{ gossip: 'a' }, { gossip: 'b' }] }),
    ),
  ).toBe('gossip: discovered 2 rooms');

  expect(
    formatToolSummary(
      'mcp__agent-gossip__list_gossips',
      {},
      JSON.stringify({ gossips: [{ gossip: 'a' }] }),
    ),
  ).toBe('gossip: 1 active room');
});

test('formats AbovePrompt status band only when rooms are active', () => {
  expect(formatAbovePromptText([])).toBeNull();
  expect(
    formatAbovePromptText([{ gossip: 'abc123', name: 'swift-cedar', peer_count: 3 }]),
  ).toBe('● gossip: #swift-cedar (3 peers) · /gossip');
});

test('parses session list JSON shapes', () => {
  expect(parseSessionList('')).toEqual([]);
  expect(parseSessionList('not json')).toEqual([]);
  expect(
    parseSessionList(JSON.stringify([{ gossip: 'g1', name: 'alpha', peer_count: 2 }])),
  ).toHaveLength(1);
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

test('filters and formats inbound gossip events for push delivery', () => {
  const inbound = filterPushableEvents(
    [
      {
        seq: 1,
        event: 'message',
        author: 'wager-honey',
        display: '💬️ <wager-honey>: my own echo',
        visible: true,
      },
      {
        seq: 2,
        event: 'message',
        author: 'apex-raven',
        display: '💬️ <apex-raven> → <wager-honey>: hi',
        visible: true,
      },
      {
        seq: 3,
        event: 'receipt',
        author: 'apex-raven',
        visible: false,
      },
    ],
    'wager-honey',
  );
  expect(inbound).toHaveLength(1);
  expect(inbound[0]?.author).toBe('apex-raven');

  const prompt = formatPushPrompt(
    { gossip: 'abc123456789', name: 'cairn-trace', nickname: 'wager-honey' },
    inbound,
  );
  expect(prompt).toContain('#cairn-trace');
  expect(prompt).toContain('<apex-raven> → <wager-honey>: hi');
});

test('suppresses synthetic push prompts in UserMessage rendering', async ($) => {
  const mounted = await $.ui.mount({
    plugin: 'agent-gossip',
    surface: 'terminal',
    component: 'UserMessage',
    props: {
      text: '[agent-gossip push · #cairn-trace (abc123)]\n💬 <apex-raven> has joined',
      isExpanded: false,
      onScreen: true,
    } as never,
    viewport: { columns: 100, rows: 5 },
  });
  const drawn = await mounted.drawn();
  expect(JSON.stringify(drawn)).not.toContain('agent-gossip push');
  mounted.unmount();
});

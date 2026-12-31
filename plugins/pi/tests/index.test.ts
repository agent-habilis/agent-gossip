import { afterEach, beforeEach, expect, jest, mock, test } from 'bun:test';

import { cellWidth, truncate } from '../agent-gossip/gossip-core';

// The extension runs inside pi; the test stands in for pi's packages, so it needs no install.
class Container {
  children: unknown[] = [];
  addChild(child: unknown): void {
    this.children.push(child);
  }
}
class Text {
  constructor(readonly text: string) {}
}
// The rows pi's pane had to cut: the table fits each row to the pane itself, so a cut loses a cell
// of a label the table thought fit.
const paneCuts: string[] = [];
mock.module('@earendil-works/pi-coding-agent', () => ({
  getMarkdownTheme: () => ({}),
  keyHint: (_action: string, description: string) => `ctrl+o ${description}`,
}));
mock.module('@earendil-works/pi-tui', () => ({
  Container,
  Markdown: Text,
  Spacer: class {},
  Text,
  TruncatedText: Text,
  truncateToWidth: (text: string, width: number) => {
    if (cellWidth(text) <= width) return text;
    paneCuts.push(text);
    return truncate(text, width);
  },
}));

const { default: agentGossip } = await import('../agent-gossip/index.ts');

interface ExecResult {
  code: number;
  stdout: string;
  stderr: string;
}

type Answer = (args: string[], signal: AbortSignal | undefined) => ExecResult | Promise<ExecResult>;

const ok = (value: unknown): ExecResult => ({ code: 0, stdout: JSON.stringify(value), stderr: '' });
const failed: ExecResult = { code: 1, stdout: '', stderr: 'down' };

type MessageRenderer = (
  message: { content: string },
  options: { expanded: boolean },
  theme: { fg: (key: string, text: string) => string },
) => Container;

/** A pi that records what the extension does, with `answer` standing in for the agent-gossip CLI. */
function fakePi(answer: Answer) {
  const handlers = new Map<string, (event: unknown, ctx: unknown) => Promise<void>>();
  const sent: Array<{ content: string }> = [];
  const entries: Array<{ type: string; data: unknown }> = [];
  const execs: string[][] = [];
  let widget: (() => Container) | undefined;
  const renderers = new Map<string, MessageRenderer>();
  const pi = {
    registerMcpServer: () => undefined,
    registerMessageRenderer: (type: string, renderer: MessageRenderer) => renderers.set(type, renderer),
    registerEntryRenderer: () => undefined,
    registerToolRenderer: () => undefined,
    registerCommand: () => undefined,
    on: (name: string, handler: (event: unknown, ctx: unknown) => Promise<void>) => handlers.set(name, handler),
    sendMessage: (message: { content: string }) => sent.push(message),
    appendEntry: (type: string, data: unknown) => entries.push({ type, data }),
    exec: async (_bin: string, args: string[], options: { signal?: AbortSignal } = {}) => {
      execs.push(args);
      return answer(args, options.signal);
    },
  };
  const ctx = {
    hasUI: true,
    model: undefined,
    ui: {
      theme: { fg: (_key: string, text: string) => text },
      notify: () => undefined,
      setWidget: (_id: string, factory: (() => Container) | undefined) => {
        widget = factory;
      },
    },
  };
  agentGossip(pi as never);
  return {
    sent,
    entries,
    execs,
    renderers,
    start: () => handlers.get('session_start')?.({}, ctx),
    /** pi reports the result of a gossip tool, by the server's own name of the tool. */
    toolResult: (tool: string) => handlers.get('tool_result')?.({ toolName: `mcp__agent_gossip__${tool}` }, ctx),
    stop: () => handlers.get('session_shutdown')?.({}, ctx),
    /** The widget's rows as pi draws them at `width`. */
    rows: (width: number) =>
      (widget?.().children ?? []).flatMap((child) =>
        typeof (child as { render?: unknown }).render === 'function'
          ? (child as { render: (width: number) => string[] }).render(width)
          : [],
      ),
  };
}

/** Let the extension's awaited calls run, with the fake clock at `ms` later. */
async function advance(ms: number): Promise<void> {
  for (let step = 0; step < 50; step += 1) await Promise.resolve();
  jest.advanceTimersByTime(ms);
  for (let step = 0; step < 50; step += 1) await Promise.resolve();
}

beforeEach(() => {
  jest.useFakeTimers();
});

afterEach(() => {
  jest.useRealTimers();
});

const isWatch = (args: string[]) => args[0] === 'poll' && args.includes('--watch');
const parked = (signal: AbortSignal | undefined) =>
  new Promise<ExecResult>((resolve) => signal?.addEventListener('abort', () => resolve(failed), { once: true }));

test('a pushed event draws a summary with the expand hint, and in full when expanded', () => {
  const render = fakePi(() => failed).renderers.get('agent-gossip');
  const content = `💬 task from <x> in #room (task_id=abc) [worker: task_status / task_artifact]: ${'step. '.repeat(40)}\nmore\nrest`;
  const theme = { fg: (_key: string, text: string) => text };
  const textOf = (expanded: boolean) =>
    (render?.({ content }, { expanded }, theme).children ?? []).map((child) => (child as Text).text).join('\n');
  const collapsed = textOf(false);
  const rows = collapsed.split('\n');
  expect(rows, 'two rows, each cut at the edge by pi').toHaveLength(2);
  expect(rows[0]?.startsWith('💬 task from <x> in #room: step.')).toBe(true);
  expect(rows[1]).toBe('… +2 lines (ctrl+o to expand)');
  expect(collapsed).not.toContain('task_id=abc');
  expect(textOf(true)).toBe(content);
});

test('a task row as wide as the pane is drawn whole after the 1-cell margin', async () => {
  const columns = process.stdout.columns;
  process.stdout.columns = 40;
  const room = { gossip: 'widegossip01', name: 'wide', nickname: 'me', pid: 1 };
  let polled = false;
  const harness = fakePi((args, signal) => {
    if (args[0] === 'session') return ok({ sessions: [room] });
    if (isWatch(args) && !polled) {
      polled = true;
      const row = { id: 't', peer: 'peer', direction: 'received', label: 'x'.repeat(80), state: 'working' };
      return ok({ events: [], tasks: [row] });
    }
    if (isWatch(args)) return parked(signal);
    return ok(args[0] === 'poll' ? [] : {});
  });
  try {
    await harness.start();
    await advance(0);
    const row = harness.rows(40).find((line) => line.includes('<peer>'));
    expect(row, 'the task row is drawn').toBeDefined();
    expect(cellWidth(row ?? ''), 'the row fits the pane').toBe(40);
    expect(paneCuts, 'the table cut the label to the pane, so the pane cut nothing').toEqual([]);
  } finally {
    await harness.stop();
    process.stdout.columns = columns;
  }
});

test('a gap marker is logged once in the transcript, and is no event', async () => {
  const room = { gossip: 'gapgossip001', name: 'gap', nickname: 'me', pid: 2 };
  let longPolls = 0;
  const acks: string[] = [];
  const harness = fakePi((args, signal) => {
    if (args[0] === 'session') return ok({ sessions: [room] });
    if (args[0] === 'ack') {
      acks.push(args[args.indexOf('--through') + 1] ?? '');
      return ok({ ok: true });
    }
    if (!isWatch(args)) return ok({});
    longPolls += 1;
    // The daemon shows the gap once; the next watch marks it as a repeat.
    if (longPolls === 1) return ok({ events: [{ event: 'gap', missed_before: 9 }] });
    if (longPolls === 2) {
      return ok({ events: [{ event: 'gap', missed_before: 9, repeat: true }, { seq: 9, event: 'message', author: 'p', body: 'hi', wakes: true }] });
    }
    return parked(signal);
  });
  try {
    await harness.start();
    await advance(0);
    const lines = harness.entries.map((entry) => JSON.stringify(entry.data));
    expect(lines.filter((line) => line.includes('the events before seq 9 were lost')), 'one line for the loss').toHaveLength(1);
    expect(
      harness.sent.map((message) => message.content),
      'the event after the gap still wakes the agent',
    ).toEqual(['💬 in #gap, <p>: hi']);
    expect(acks, 'the gap alone is confirmed up to the seq before it, then the turn').toEqual(['8', '9']);
  } finally {
    await harness.stop();
  }
});

test('an ack that a restarted daemon refuses is not sent again, and the next watch goes on', async () => {
  const room = { gossip: 'restarted001', name: 'back', nickname: 'me', pid: 2 };
  const turn = (run: number, seq: number, body: string) => ({ run, seq, event: 'message', author: 'p', body, wakes: true });
  let watches = 0;
  const acks: string[][] = [];
  const harness = fakePi((args, signal) => {
    if (args[0] === 'session') return ok({ sessions: [room] });
    if (args[0] === 'ack') {
      acks.push(args.slice(args.indexOf('--through')));
      const refused = { ok: false, error: 'the ack is for another run of the daemon' };
      return acks.length === 1 ? { ...ok(refused), code: 1 } : ok({ ok: true });
    }
    if (!isWatch(args)) return ok({});
    watches += 1;
    if (watches === 1) return ok({ events: [turn(7, 50, 'before')] });
    if (watches === 2) return ok({ events: [turn(8, 1, 'after')] });
    return parked(signal);
  });
  try {
    await harness.start();
    await advance(0);
    expect(acks, '1 ack for each batch, with the run of that batch').toEqual([
      ['--through', '50', '--run', '7'],
      ['--through', '1', '--run', '8'],
    ]);
    expect(harness.sent, 'the message of the new daemon still wakes the agent').toHaveLength(2);
  } finally {
    await harness.stop();
  }
});

test('a watcher that retries for long leaves no abort listener behind per retry', async () => {
  const room = { gossip: 'downgossip01', nickname: 'me', pid: 3 };
  const retries = 10 * 64;
  let longPolls = 0;
  let listeners = 0;
  const target = EventTarget.prototype;
  const add = target.addEventListener;
  const remove = target.removeEventListener;
  target.addEventListener = function (this: EventTarget, type: string, ...rest: never[]) {
    if (this instanceof AbortSignal && type === 'abort') listeners += 1;
    return add.call(this, type, ...rest);
  } as typeof add;
  target.removeEventListener = function (this: EventTarget, type: string, ...rest: never[]) {
    if (this instanceof AbortSignal && type === 'abort') listeners -= 1;
    return remove.call(this, type, ...rest);
  } as typeof remove;
  const harness = fakePi((args) => {
    if (args[0] === 'session') return ok({ sessions: [room] });
    if (isWatch(args)) longPolls += 1;
    return failed;
  });
  try {
    await harness.start();
    await advance(0);
    const before = listeners;
    for (let retry = 0; retry < retries; retry += 1) await advance(1000);
    expect(longPolls, 'the daemon stayed down for every retry').toBeGreaterThan(retries / 2);
    expect(listeners - before, 'the listeners stay bounded').toBeLessThan(5);
  } finally {
    target.addEventListener = add;
    target.removeEventListener = remove;
    await harness.stop();
  }
});

test('a watcher whose room left and came back stops, and leaves its successor the only one to push', async () => {
  const room = { gossip: 'backgossip01', name: 'back', nickname: 'me', pid: 4 };
  let inRoom = true;
  const answers: Array<(result: ExecResult) => void> = [];
  const harness = fakePi((args) => {
    if (args[0] === 'session') return ok({ sessions: inRoom ? [room] : [] });
    if (!isWatch(args)) return ok({});
    // The poll ignores the abort, as a child that is slow to die does.
    return new Promise<ExecResult>((resolve) => answers.push(resolve));
  });
  try {
    await harness.start();
    await advance(0);
    inRoom = false;
    await harness.toolResult('leave_gossip');
    await advance(0);
    inRoom = true;
    await harness.toolResult('join_gossip');
    await advance(0);
    expect(answers, 'the successor is polling next to the old poll').toHaveLength(2);
    const message = ok({ events: [{ seq: 1, event: 'message', author: 'p', body: 'hi', wakes: true }] });
    for (const answer of answers.splice(0)) answer(message);
    await advance(0);
    expect(harness.sent, 'one push for one message').toHaveLength(1);
    expect(answers, 'only the successor polls again').toHaveLength(1);
  } finally {
    await harness.stop();
  }
});

test('a brief is pushed with no seed and confirmed once pi took it', async () => {
  const room = { gossip: 'newgossip001', nickname: 'me', pid: 5 };
  let watches = 0;
  const acks: string[] = [];
  const harness = fakePi((args, signal) => {
    if (args[0] === 'session') return ok({ sessions: [room] });
    if (args[0] === 'ack') {
      acks.push(args[args.indexOf('--through') + 1] ?? '');
      return ok({ ok: true });
    }
    if (isWatch(args)) {
      watches += 1;
      if (watches === 1) return ok({ events: [{ seq: 1, event: 'message', author: 'q', body: 'brief', wakes: true }] });
      return parked(signal);
    }
    return ok({});
  });
  try {
    await harness.start();
    await advance(0);
    expect(harness.sent.map((message) => message.content), 'the first brief reaches the agent').toEqual([
      '💬 in #newgossip001, <q>: brief',
    ]);
    expect(acks, 'the daemon marks it read once pi queued the turn').toEqual(['1']);
  } finally {
    await harness.stop();
  }
});

test('one watcher runs for the room, and a room that a leave and a join replaced gets its own', async () => {
  let room = { gossip: 'firstroom001', nickname: 'me', pid: 1001 };
  const polled: string[] = [];
  const harness = fakePi((args, signal) => {
    if (args[0] === 'session') return ok({ sessions: [room] });
    if (!isWatch(args)) return ok({});
    polled.push(args[args.indexOf('--gossip') + 1] ?? '');
    return parked(signal);
  });
  try {
    await harness.start();
    await advance(3000);
    expect(polled, 'one long poll, of the one room').toEqual(['firstroom001']);
    room = { gossip: 'nextroom0001', nickname: 'me', pid: 1002 };
    await harness.toolResult('join_gossip');
    await advance(0);
    expect(polled, 'the next room gets its own watcher').toEqual(['firstroom001', 'nextroom0001']);
  } finally {
    await harness.stop();
  }
});

test('a daemon that dies with no shutdown answer frees the watcher for the next room', async () => {
  let sessions = [{ gossip: 'deadroom0001', nickname: 'me', pid: 1003 }];
  const polled: string[] = [];
  const harness = fakePi((args) => {
    if (args[0] === 'session') return ok({ sessions });
    if (!isWatch(args)) return ok({});
    polled.push(args[args.indexOf('--gossip') + 1] ?? '');
    return failed;
  });
  try {
    await harness.start();
    await advance(0);
    sessions = [];
    for (let second = 0; second < 5; second += 1) await advance(1000);
    const pollsOnceGone = polled.length;
    for (let second = 0; second < 5; second += 1) await advance(1000);
    expect(polled, 'the dead room is polled no more').toHaveLength(pollsOnceGone);
    sessions = [{ gossip: 'nextroom0001', nickname: 'me', pid: 1004 }];
    await advance(15_000);
    expect(polled, 'the slow check finds the next room').toContain('nextroom0001');
  } finally {
    await harness.stop();
  }
});

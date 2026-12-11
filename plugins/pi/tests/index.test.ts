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
mock.module('@earendil-works/pi-coding-agent', () => ({ getMarkdownTheme: () => ({}) }));
mock.module('@earendil-works/pi-tui', () => ({
  Container,
  Markdown: Text,
  Spacer: class {},
  Text,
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

/** A pi that records what the extension does, with `answer` standing in for the agent-gossip CLI. */
function fakePi(answer: Answer) {
  const handlers = new Map<string, (event: unknown, ctx: unknown) => Promise<void>>();
  const sent: Array<{ content: string }> = [];
  const entries: Array<{ type: string; data: unknown }> = [];
  const execs: string[][] = [];
  let widget: (() => Container) | undefined;
  const pi = {
    registerMcpServer: () => undefined,
    registerMessageRenderer: () => undefined,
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
    start: () => handlers.get('session_start')?.({}, ctx),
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

const isLongPoll = (args: string[]) => args[0] === 'poll' && args.includes('--long');
const parked = (signal: AbortSignal | undefined) =>
  new Promise<ExecResult>((resolve) => signal?.addEventListener('abort', () => resolve(failed), { once: true }));

test('a task row as wide as the pane is drawn whole after the 1-cell margin', async () => {
  const columns = process.stdout.columns;
  process.stdout.columns = 40;
  const room = { gossip: 'widegossip01', name: 'wide', nickname: 'me', pid: 1, started_at_ms: Date.now() + 60_000 };
  let polled = false;
  const harness = fakePi((args, signal) => {
    if (args[0] === 'session') return ok({ sessions: [room] });
    if (isLongPoll(args) && !polled) {
      polled = true;
      const brief = { seq: 1, event: 'task', task_id: 't', kind: 'message', author: 'peer', label: 'x'.repeat(80) };
      return ok([brief]);
    }
    if (isLongPoll(args)) return parked(signal);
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
  const room = { gossip: 'gapgossip001', name: 'gap', nickname: 'me', pid: 2, started_at_ms: Date.now() + 60_000 };
  let longPolls = 0;
  const harness = fakePi((args, signal) => {
    if (args[0] === 'session') return ok({ sessions: [room] });
    if (!isLongPoll(args)) return ok(args[0] === 'poll' ? [] : {});
    longPolls += 1;
    const gap = { event: 'gap', missed_before: 9 };
    if (longPolls <= 2) return ok([gap]);
    if (longPolls === 3) return ok([gap, { seq: 9, event: 'message', author: 'p', body: 'hi', wakes: true }]);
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
  } finally {
    await harness.stop();
  }
});

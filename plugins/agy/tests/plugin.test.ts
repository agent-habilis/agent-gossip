import { expect, jest, test } from 'bun:test';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

import { askText, pusherCommand, shouldAsk, stepFor } from '../hooks/pre-invocation.ts';
import { pusherArgs } from '../lib/detach.ts';
import { formatPush } from '../lib/events.ts';
import { agentGossipBin, splitPolledEvents } from '../lib/gossip-core.ts';
import { Pusher } from '../push.ts';
import {
  findAgyPid,
  isAgyCommand,
  isMainModule,
  isPusherCommand,
  parseRoom,
  pruneGoneAgyState,
  pusherFile,
  roomOf,
  shellQuote,
  writeJsonAtomic,
} from '../lib/host.ts';

/** A cursor of the mock daemon: the event `seq` of it. */
const at = (seq: number) => `000000000000000a.${seq}`;

const room = { gossip: 'abcdefghijklmnopqrstuvwxyz', name: 'dagger-tack', nickname: 'quake-mesh' };

test("the daemon's verdict wakes the agent, never on its own echo or presence", () => {
  const events = [
    { cursor: at(1), event: 'message', author: 'narrow-copper', body: 'hi', wakes: true },
    { cursor: at(2), event: 'message', author: 'quake-mesh', body: 'my own echo', wakes: true },
    { cursor: at(3), event: 'presence', type: 'presence', display: 'joined', wakes: true },
    { cursor: at(4), event: 'message', author: 'other', body: 'hidden', is_visible: false, wakes: false },
  ];
  expect(splitPolledEvents(events, 'quake-mesh').waking.map((ev) => ev.cursor), 'only the peer message asks something of the agent').toEqual([at(1)]);
});

test('the pushed text names the room, the sender and how to answer', () => {
  const text = formatPush(room, [{ cursor: at(1), event: 'message', author: 'narrow-copper', body: 'review please' }]);
  expect(text, 'the agent sees who said what, and where').toMatch(/^💬 in #dagger-tack, <narrow-copper>: review please$/m);
  expect(text, 'the agent sees where').toMatch(/new in #dagger-tack\. You are <quake-mesh> there\./);
  expect(text, 'the agent knows how to answer').toMatch(/agent-gossip MCP tools/);
});

test('a waking overdue alarm is posted with its cue, and a quiet one is not', () => {
  const events = [
    { cursor: at(1), event: 'task_overdue', task_id: 't-1', peer: 'narrow-copper', age_secs: 600, alarm: 1, wakes: true },
    { cursor: at(2), event: 'task_overdue', task_id: 't-1', peer: 'narrow-copper', age_secs: 2415, alarm: 4, wakes: false },
  ];
  const { waking } = splitPolledEvents(events, 'quake-mesh');
  expect(waking.map((ev) => ev.cursor), 'past the last nudge the alarm asks nothing').toEqual([at(1)]);
  expect(formatPush(room, waking), 'the agent is told how to nudge the worker').toMatch(
    /task overdue in #dagger-tack \(task_id=t-1, alarm 1\) \[check: a2a_call GetTask[^\]]*\]: no check-in from <narrow-copper> for 10 min/,
  );
});

test('a gap is posted with the batch, since the lost events may have asked something of the agent', () => {
  const gap = { event: 'gap', missed_before: at(40) };
  const withEvents = formatPush(room, [{ cursor: at(41), event: 'message', author: 'narrow-copper', body: 'hi' }], gap);
  expect(withEvents.split('\n')[0], 'the loss comes first').toBe('💬 #dagger-tack: some older events were lost');
  expect(withEvents, 'the events follow it').toMatch(/<narrow-copper>: hi/);
  const alone = formatPush(room, [], gap);
  expect(alone.split('\n'), 'a gap with no waking event is the loss and the hint alone').toHaveLength(2);
});

test('the agy process is found in one process table, without a ps call per ancestor', () => {
  const table = new Map([
    [30, { ppid: 20, comm: 'node' }],
    [20, { ppid: 10, comm: '/bin/zsh' }],
    [10, { ppid: 1, comm: '/opt/homebrew/Caskroom/antigravity-cli/1.5.24/antigravity' }],
  ]);
  expect(findAgyPid(30, table), 'the walk climbs to agy').toBe(10);
  expect(findAgyPid(20, new Map([[20, { ppid: 1, comm: 'zsh' }]])), 'no agy above').toBeNull();
});

test('the hook asks once per window per conversation', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'agy-hook-'));
  const now = Date.now();
  expect(shouldAsk(dir, 'conv-1', now), 'the first invocation asks').toBe(true);
  expect(shouldAsk(dir, 'conv-1', now + 1000), 'the next invocations stay quiet').toBe(false);
  expect(shouldAsk(dir, 'conv-2', now + 1000), 'another conversation has its own window').toBe(true);
  expect(shouldAsk(dir, 'conv-1', now + 6 * 60 * 1000), 'a pusher that never started is asked for again').toBe(true);
});

test('the asked command is absolute and quoted', () => {
  const command = pusherCommand("/a b/plug'in", '/data dir', 42);
  expect(command, 'spaces and quotes survive sh, and the launcher detaches').toBe(
    `node '/a b/plug'\\''in/push.ts' --data '/data dir' --agy-pid 42 --detach`,
  );
  expect(askText(room, command), 'the ask names the room').toMatch(/#dagger-tack/);
});

test('helpers', () => {
  expect(isAgyCommand('/opt/homebrew/Caskroom/antigravity-cli/1.5.24/antigravity'), 'the cask binary').toBe(true);
  expect(isAgyCommand('/bin/zsh'), 'a shell is not agy').toBe(false);
  expect(parseRoom('{"sessions":[{"gossip":"g","nickname":"n"}]}'), 'the room of the session').toEqual({ gossip: 'g', nickname: 'n' });
  expect(parseRoom('{"sessions":[{"gossip":"x"}]}'), 'a room needs both keys').toBeNull();
  expect(parseRoom('not json'), 'garbage reads as no room').toBeNull();
  expect(shellQuote("it's"), 'a quote closes, escapes and reopens').toBe(`'it'\\''s'`);
  expect(agentGossipBin('{{AGENT_GOSSIP_BIN}}'), 'an unsubstituted placeholder falls back to PATH').toBe('agent-gossip');
  expect(agentGossipBin('/opt/homebrew/bin/agent-gossip'), 'plug writes the absolute path').toBe('/opt/homebrew/bin/agent-gossip');
});

test('the detached pusher gets the launcher arguments without the detach flag', () => {
  expect(pusherArgs(['--data', '/d', '--agy-pid', '42', '--detach']), 'it must not launch itself again').toEqual([
    '--data',
    '/d',
    '--agy-pid',
    '42',
  ]);
});


const tempDir = () => fs.mkdtempSync(path.join(os.tmpdir(), 'agy-test-'));

test('a script started through a symlink still runs as the main module', () => {
  // The temp folder can itself sit behind a link (/var on macOS).
  const dir = fs.realpathSync(tempDir());
  const real = path.join(dir, 'real.ts');
  fs.writeFileSync(real, '');
  fs.symlinkSync(real, path.join(dir, 'link.ts'));
  expect(isMainModule(pathToFileURL(real).href, path.join(dir, 'link.ts')), 'agy runs the plugin through a link').toBe(true);
  expect(isMainModule(pathToFileURL(real).href, path.join(dir, 'other.ts')), 'another script is not main').toBe(false);
  expect(isMainModule(pathToFileURL(real).href, undefined)).toBe(false);
});

test('a conversation id cannot place its ask marker outside asked/', () => {
  const dir = tempDir();
  expect(shouldAsk(dir, '../../escape', Date.now())).toBe(true);
  expect(fs.readdirSync(dir), 'only the asked folder is written').toEqual(['asked']);
});

test('asked/ keeps only the markers of the current window, when fed 10 times as many conversations', () => {
  const dir = tempDir();
  const now = Date.now();
  for (let index = 0; index < 640; index += 1) shouldAsk(dir, `conv-${index}`, now);
  expect(shouldAsk(dir, 'late', now + 6 * 60 * 1000)).toBe(true);
  expect(fs.readdirSync(path.join(dir, 'asked')), 'the expired markers are gone').toEqual(['late']);
});

test('only a pusher process is taken for the pusher of a stale record', () => {
  expect(isPusherCommand("node /home/u/.gemini/config/plugins/gossip/push.ts --data /d --agy-pid 4"), 'the pusher').toBe(true);
  expect(isPusherCommand('/usr/bin/vim notes.txt'), 'a reused pid').toBe(false);
  expect(isPusherCommand('node /tmp/not-push.ts.bak'), 'a name that only contains it').toBe(false);
  expect(isPusherCommand(null), 'no process').toBe(false);
});

test('a new pusher does not stop a process that took the pid of the old one', async () => {
  const dir = tempDir();
  const bystander = spawn('sleep', ['30']);
  try {
    writeJsonAtomic(pusherFile(dir, process.pid), { pid: bystander.pid, conversationId: 'old', started: 0 });
    new Pusher({ bin: 'agent-gossip', dir, agyPid: process.pid, conversationId: 'new' }).claim();
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(bystander.exitCode, 'the bystander still runs').toBeNull();
    expect(bystander.signalCode).toBeNull();
  } finally {
    bystander.kill();
  }
});

test('the records of gone agy processes are pruned, and a live one keeps its own', () => {
  const dir = tempDir();
  for (const pid of [101, 202]) {
    writeJsonAtomic(pusherFile(dir, pid), { pid: 1, conversationId: 'c', started: 0 });
  }
  pruneGoneAgyState(dir, (pid) => pid === 202);
  expect(fs.readdirSync(path.join(dir, 'pushers'))).toEqual(['202.json']);
});

test('a failed session lookup is no answer, so the pusher keeps its watcher', async () => {
  const failed = async () => ({ ok: false, stdout: '' });
  const answered = async () => ({ ok: true, stdout: '{"sessions":[{"gossip":"g","nickname":"n"}]}' });
  const none = async () => ({ ok: true, stdout: '{"sessions":[]}' });
  expect(await roomOf('agent-gossip', 1, failed)).toBeNull();
  expect(await roomOf('agent-gossip', 1, answered)).toEqual({ room: { gossip: 'g', nickname: 'n' } });
  expect(await roomOf('agent-gossip', 1, none), 'a session in no room').toEqual({ room: null });
});

test("a subagent's model call does not take the pusher of the conversation the user talks in", async () => {
  const dir = tempDir();
  const deps = { room: async () => ({ room }), isPusher: (pid: number) => pid === process.pid };
  writeJsonAtomic(pusherFile(dir, 42), { pid: process.pid, conversationId: 'parent', started: 0 });
  expect(await stepFor(dir, 'parent', 42, deps), 'the served conversation is left alone').toBeNull();
  const step = await stepFor(dir, 'subagent', 42, deps);
  const text = step?.systemMessage.systemMessage ?? '';
  expect(text, 'the subagent hears another conversation has them').toMatch(/another conversation/);
  expect(text, 'and runs the command only on the user word').toMatch(/unless the user asked/);
  expect(text).not.toMatch(/Run this command once/);

  writeJsonAtomic(pusherFile(dir, 44), { pid: process.pid, conversationId: 'parent', started: 0 });
  const replaced = await stepFor(dir, 'parent', 44, { ...deps, isPusher: () => false });
  expect(
    replaced?.systemMessage.systemMessage,
    'a record whose pid now runs something else does not serve the conversation: the hook asks for a pusher',
  ).toMatch(/Run this command once/);

  writeJsonAtomic(pusherFile(dir, 43), { pid: 999_999, conversationId: 'gone', started: 0 });
  const orphan = await stepFor(dir, 'fresh', 43, { ...deps, isPusher: () => false });
  expect(orphan?.systemMessage.systemMessage, 'with no live pusher, the hook asks to start one').toMatch(/Run this command once/);
});

/** A pusher of this test process, whose CLI answers `answer` and whose posts land in `sent`. */
function testPusher(answer: (args: string[], signal: AbortSignal | undefined) => Promise<{ ok: boolean; stdout: string }>) {
  const sent: string[] = [];
  const signals: AbortSignal[] = [];
  const pusher = new Pusher(
    { bin: 'agent-gossip', dir: tempDir(), agyPid: process.pid, conversationId: 'conv' },
    {
      cli: (_bin, args, _timeout, signal) => {
        if (signal) signals.push(signal);
        return answer(args, signal);
      },
      send: async (_conversation, text) => {
        sent.push(text);
        return true;
      },
    },
  );
  return { pusher, sent, signals };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 20));
const parkedPoll = (signal: AbortSignal | undefined) =>
  new Promise<{ ok: boolean; stdout: string }>((resolve) =>
    signal?.addEventListener('abort', () => resolve({ ok: false, stdout: '' }), { once: true }),
  );

test('a brief sent before the pusher started is posted and confirmed once the post landed', async () => {
  const joined = { gossip: 'earlyroom001', name: 'early', nickname: 'me', pid: 7 };
  let watches = 0;
  const acks: string[] = [];
  const { pusher, sent } = testPusher(async (args, signal) => {
    if (args[0] === 'session') return { ok: true, stdout: JSON.stringify({ sessions: [joined] }) };
    if (args[0] === 'ack') {
      acks.push(args[args.indexOf('--through') + 1] ?? '');
      return { ok: true, stdout: '{"ok":true}' };
    }
    if (args.includes('--push')) {
      watches += 1;
      if (watches === 1) {
        return { ok: true, stdout: JSON.stringify({ events: [{ cursor: at(4), event: 'message', author: 'lead', body: 'start', wakes: true }], confirm: at(4) }) };
      }
      return parkedPoll(signal);
    }
    return { ok: true, stdout: '[]' };
  });
  void pusher.run();
  await settle();
  pusher.stop();
  expect(sent, 'the early brief reaches the conversation').toHaveLength(1);
  expect(sent[0]).toMatch(/<lead>: start/);
  expect(acks, 'the daemon marks it read once the post landed').toEqual([at(4)]);
});

test('the pusher outlives the daemon of its room, to watch the room the agy process joins next', async () => {
  const joined = { gossip: 'goneroom0001', nickname: 'me', pid: 8 };
  const { pusher } = testPusher(async (args) => {
    if (args[0] === 'session') return { ok: true, stdout: JSON.stringify({ sessions: [joined] }) };
    if (args.includes('--push')) return { ok: true, stdout: '{"shutdown":true}' };
    return { ok: true, stdout: '[]' };
  });
  void pusher.run();
  await settle();
  expect(pusher.running, 'the hook asks for a pusher once per window, so this one stays').toBe(true);
  expect(pusher.watcher, 'the watch of the room that ended is gone').toBeNull();
  pusher.stop();
});

test('stopping the pusher aborts the watch, so no poll child outlives it', async () => {
  const joined = { gossip: 'stoproom0001', nickname: 'me', pid: 1 };
  const { pusher, signals } = testPusher(async (args, signal) => {
    if (args[0] === 'session') return { ok: true, stdout: JSON.stringify({ sessions: [joined] }) };
    return parkedPoll(signal);
  });
  void pusher.run();
  await settle();
  expect(signals, 'one watch for the one room').toHaveLength(1);
  pusher.stop();
  expect(signals.every((signal) => signal.aborted), 'the poll is told to end').toBe(true);
});

test('a daemon that dies with no shutdown answer frees the pusher for the next room', async () => {
  jest.useFakeTimers();
  const advance = async (ms: number) => {
    for (let step = 0; step < 50; step += 1) await Promise.resolve();
    jest.advanceTimersByTime(ms);
    for (let step = 0; step < 50; step += 1) await Promise.resolve();
  };
  let session = { ok: true, stdout: '{"sessions":[{"gossip":"deadroom0001","nickname":"me","pid":9}]}' };
  const polled: string[] = [];
  const { pusher } = testPusher(async (args) => {
    if (args[0] === 'session') return session;
    if (args.includes('--push')) polled.push(args[args.indexOf('--gossip') + 1] ?? '');
    return { ok: false, stdout: '' };
  });
  try {
    void pusher.run();
    await advance(0);
    session = { ok: false, stdout: '' };
    await advance(3000);
    expect(pusher.watcher, 'a failed lookup does not say that the room is gone').not.toBeNull();
    session = { ok: true, stdout: '{"sessions":[]}' };
    await advance(3000);
    expect(pusher.watcher, 'the watch of the dead room ends').toBeNull();
    session = { ok: true, stdout: '{"sessions":[{"gossip":"nextroom0001","nickname":"me","pid":10}]}' };
    await advance(15_000);
    expect(polled, 'the next room is watched').toContain('nextroom0001');
  } finally {
    pusher.stop();
    jest.useRealTimers();
  }
});

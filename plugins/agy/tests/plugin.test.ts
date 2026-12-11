import { expect, test } from 'bun:test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import { askText, pusherCommand, shouldAsk } from '../hooks/pre-invocation.ts';
import { pusherArgs } from '../lib/detach.ts';
import { formatPush } from '../lib/events.ts';
import { agentGossipBin, maxSeqOf, splitPolledEvents } from '../lib/gossip-core.ts';
import { findAgyPid, isAgyCommand, parseRooms, shellQuote } from '../lib/host.ts';

const room = { gossip: 'abcdefghijklmnopqrstuvwxyz', name: 'dagger-tack', nickname: 'quake-mesh' };

test("the daemon's verdict wakes the agent, never on its own echo or presence", () => {
  const events = [
    { seq: 1, event: 'message', author: 'narrow-copper', body: 'hi', wakes: true },
    { seq: 2, event: 'message', author: 'quake-mesh', body: 'my own echo', wakes: true },
    { seq: 3, event: 'presence', type: 'presence', display: 'joined', wakes: true },
    { seq: 4, event: 'message', author: 'other', body: 'hidden', is_visible: false, wakes: false },
  ];
  expect(splitPolledEvents(events, 'quake-mesh').waking.map((ev) => ev.seq), 'only the peer message asks something of the agent').toEqual([1]);
  expect(maxSeqOf(events, 0), 'the cursor passes every event, waking or not').toBe(4);
});

test('the pushed text names the room, the sender and how to answer', () => {
  const text = formatPush(room, [{ seq: 1, event: 'message', author: 'narrow-copper', body: 'review please' }]);
  expect(text, 'the agent sees who said what, and where').toMatch(/^💬 in #dagger-tack, <narrow-copper>: review please$/m);
  expect(text, 'the agent sees where').toMatch(/new in #dagger-tack\. You are <quake-mesh> there\./);
  expect(text, 'the agent knows how to answer').toMatch(/agent-gossip MCP tools/);
});

test('a gap is posted with the batch, since the lost events may have asked something of the agent', () => {
  const gap = { event: 'gap', missed_before: 40 };
  const withEvents = formatPush(room, [{ seq: 41, event: 'message', author: 'narrow-copper', body: 'hi' }], gap);
  expect(withEvents.split('\n')[0], 'the loss comes first').toBe('💬 #dagger-tack: the events before seq 40 were lost');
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
  expect(askText([room], command), 'the ask names the room').toMatch(/#dagger-tack/);
});

test('helpers', () => {
  expect(isAgyCommand('/opt/homebrew/Caskroom/antigravity-cli/1.5.24/antigravity'), 'the cask binary').toBe(true);
  expect(isAgyCommand('/bin/zsh'), 'a shell is not agy').toBe(false);
  expect(parseRooms('{"sessions":[{"gossip":"g","nickname":"n"},{"gossip":"x"}]}'), 'a room needs both keys').toEqual([{ gossip: 'g', nickname: 'n' }]);
  expect(parseRooms('not json'), 'garbage reads as no rooms').toEqual([]);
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


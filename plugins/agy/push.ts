import { execFile } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

import { DETACH_FLAG, launch } from './lib/detach.ts';
import { formatPush } from './lib/events.ts';
import { agentGossipBin, formatGapLine, maxSeqOf, parseEventArray, splitGap, splitPolledEvents } from './lib/gossip-core.ts';
import type { Room } from './lib/host.ts';
import {
  dataDir,
  findAgyPid,
  isAlive,
  pusherFile,
  readPusher,
  roomsOf,
  runCli,
  writeJsonAtomic,
} from './lib/host.ts';

const ROOMS_EVERY_MS = 5_000;
const RETRY_MS = 3_000;
// The daemon parks a long poll ~60s; the CLI re-issues on an empty window until this cap.
const LONG_POLL_MAX_SECS = 300;
// A room's daemon holds a bounded event log; more rooms than this per agy process are not watched.
const MAX_ROOMS = 32;

function argValue(name: string): string | undefined {
  const index = process.argv.indexOf(name);
  return index >= 0 ? process.argv[index + 1] : undefined;
}

const sleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

function sendMessage(conversationId: string, text: string): Promise<boolean> {
  const exe = process.env.ANTIGRAVITY_AGENTAPI_EXE;
  const file = exe || 'agentapi';
  const args = [...(exe ? ['agentapi'] : []), 'send-message', '--title=agent-gossip', conversationId, text];
  return new Promise((resolve) => {
    execFile(file, args, { encoding: 'utf8', timeout: 15_000 }, (error, stdout) => {
      if (error) return resolve(false);
      try {
        resolve(Boolean((JSON.parse(stdout) as { response?: unknown }).response));
      } catch {
        resolve(false);
      }
    });
  });
}

function cursorFile(dir: string, key: string): string {
  return path.join(dir, 'cursors', `${key.replaceAll(/[^A-Za-z0-9_-]/g, '_')}.seq`);
}

function readCursor(dir: string, key: string): number {
  const value = Number(fs.readFileSync(cursorFile(dir, key), 'utf8'));
  if (!Number.isFinite(value)) throw new Error('bad cursor');
  return value;
}

function writeCursor(dir: string, key: string, seq: number): void {
  writeJsonAtomic(cursorFile(dir, key), seq);
}

function roomKey(room: Room): string {
  return `${room.gossip.slice(0, 32)}-${room.nickname}-${room.pid ?? ''}`;
}

interface PusherOptions {
  bin: string;
  dir: string;
  agyPid: number;
  conversationId: string;
}

/**
 * One pusher per agy process: a newer one (say, after /new opened another conversation) stops the
 * older, and it exits when agy exits. It posts each batch of waking events into the conversation that
 * started it, which wakes that conversation when idle.
 */
class Pusher {
  bin: string;
  dir: string;
  agyPid: number;
  conversationId: string;
  watchers = new Map<string, AbortController>();
  controller = new AbortController();

  constructor({ bin, dir, agyPid, conversationId }: PusherOptions) {
    this.bin = bin;
    this.dir = dir;
    this.agyPid = agyPid;
    this.conversationId = conversationId;
  }

  get running(): boolean {
    if (this.controller.signal.aborted) return false;
    if (!isAlive(this.agyPid)) return false;
    return readPusher(this.dir, this.agyPid)?.pid === process.pid;
  }

  claim(): void {
    const previous = readPusher(this.dir, this.agyPid);
    if (previous && previous.pid !== process.pid && isAlive(previous.pid)) {
      try {
        process.kill(previous.pid, 'SIGTERM');
      } catch {
        // Gone already.
      }
    }
    writeJsonAtomic(pusherFile(this.dir, this.agyPid), {
      pid: process.pid,
      conversationId: this.conversationId,
      started: Date.now(),
    });
  }

  release(): void {
    if (readPusher(this.dir, this.agyPid)?.pid === process.pid) {
      fs.rmSync(pusherFile(this.dir, this.agyPid), { force: true });
    }
  }

  async run(): Promise<void> {
    this.claim();
    // Rooms of the first look were joined before this pusher, so their history was the agent's to
    // read: a room with no saved cursor starts at its newest event. A room that appears later holds
    // only events since its join, so it starts at 0 and none of them is lost.
    let firstLook = true;
    while (this.running) {
      const rooms = (await roomsOf(this.bin, this.agyPid)).slice(0, MAX_ROOMS);
      const keys = new Set(rooms.map(roomKey));
      for (const [key, watcher] of this.watchers) {
        if (!keys.has(key)) {
          watcher.abort();
          this.watchers.delete(key);
        }
      }
      for (const room of rooms) {
        const key = roomKey(room);
        if (this.watchers.has(key)) continue;
        const controller = new AbortController();
        this.watchers.set(key, controller);
        this.watch(room, key, firstLook, controller.signal)
          .catch(() => undefined)
          .finally(() => {
            if (this.watchers.get(key) === controller) this.watchers.delete(key);
          });
      }
      firstLook = false;
      await sleep(ROOMS_EVERY_MS);
    }
    this.controller.abort();
    for (const watcher of this.watchers.values()) watcher.abort();
    this.release();
  }

  async startCursor(room: Room, key: string, seed: boolean): Promise<number> {
    try {
      return readCursor(this.dir, key);
    } catch {
      if (!seed) return 0;
    }
    const res = await runCli(this.bin, ['poll', '--gossip', room.gossip, '--nickname', room.nickname, '--after', '0']);
    return maxSeqOf(parseEventArray(res.stdout) ?? [], 0);
  }

  async watch(room: Room, key: string, seed: boolean, signal: AbortSignal): Promise<void> {
    let cursor = await this.startCursor(room, key, seed);
    writeCursor(this.dir, key, cursor);
    let reportedGap = '';
    while (this.running && !signal.aborted) {
      const args = ['poll', '--gossip', room.gossip, '--nickname', room.nickname, '--long'];
      args.push('--after', String(cursor), '--max-secs', String(LONG_POLL_MAX_SECS));
      const res = await runCli(this.bin, args, (LONG_POLL_MAX_SECS + 90) * 1000, signal);
      if (!this.running || signal.aborted) return;
      const batch = res.ok ? parseEventArray(res.stdout) : null;
      if (!batch) {
        await sleep(RETRY_MS);
        continue;
      }
      const { gap, events } = splitGap(batch);
      // The cursor stays below a gap until events past it come, so the next poll can answer the same marker.
      const gapLine = gap ? formatGapLine(room, gap) : '';
      const newGap = gapLine !== '' && gapLine !== reportedGap ? gap : null;
      const { waking } = splitPolledEvents(events, room.nickname);
      const nothingToPost = waking.length === 0 && newGap === null;
      if (!nothingToPost && !(await sendMessage(this.conversationId, formatPush(room, waking, newGap)))) {
        // Not delivered: keep the cursor, so the next poll answers the same batch again.
        await sleep(RETRY_MS);
        continue;
      }
      if (newGap) reportedGap = gapLine;
      cursor = maxSeqOf(events, cursor);
      writeCursor(this.dir, key, cursor);
    }
  }
}

// The agent starts the pusher with a command (the PreInvocation hook asks for that), because only the
// agent's commands get the language-server address and token that `agentapi send-message` needs.
async function main(): Promise<void> {
  const conversationId = process.env.ANTIGRAVITY_CONVERSATION_ID;
  const agyPid = Number(argValue('--agy-pid')) || findAgyPid();
  if (!conversationId || !process.env.ANTIGRAVITY_LS_ADDRESS || !agyPid) {
    process.stderr.write('agent-gossip push: run me as an agy command\n');
    process.exit(2);
  }
  const dir = dataDir(argValue('--data'));
  if (process.argv.includes(DETACH_FLAG)) {
    const failure = await launch(process.argv[1] ?? '', process.argv.slice(2), dir, agyPid);
    process.stdout.write(failure ? `${failure}\n` : 'agent-gossip push: started\n');
    process.exit(failure ? 1 : 0);
  }
  const pusher = new Pusher({ bin: agentGossipBin(), dir, agyPid, conversationId });
  for (const signal of ['SIGTERM', 'SIGINT', 'SIGHUP']) {
    process.on(signal as NodeJS.Signals, () => {
      pusher.controller.abort();
      pusher.release();
      process.exit(0);
    });
  }
  await pusher.run();
}

void main();

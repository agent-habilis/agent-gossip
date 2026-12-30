import { execFile } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

import { DETACH_FLAG, launch } from './lib/detach.ts';
import { formatPush } from './lib/events.ts';
import { ackArgs, agentGossipBin, readWatchAnswer, watchArgs, watcherKey } from './lib/gossip-core.ts';
import type { Room } from './lib/host.ts';
import {
  commandLineOf,
  dataDir,
  findAgyPid,
  isAlive,
  isMainModule,
  isPusherCommand,
  pruneGoneAgyState,
  pusherFile,
  readPusher,
  roomOf,
  runCli,
  writeJsonAtomic,
} from './lib/host.ts';

// While the agy process is in no room, the pusher looks for one this often: a leave and a join keep the
// same pusher, so the hook need not start another. A watched room needs no lookup.
const ROOMS_EVERY_MS = 15_000;
const RETRY_MS = 3_000;
// A watch parks up to one daemon park (~60 s); past this the call is stuck, and the loop retries.
const WATCH_TIMEOUT_MS = 90_000;
const ACK_TIMEOUT_MS = 8_000;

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

interface PusherOptions {
  bin: string;
  dir: string;
  agyPid: number;
  conversationId: string;
}

/** What the pusher runs outside itself: the agent-gossip CLI, and the post into the conversation. */
export interface PusherDeps {
  cli: typeof runCli;
  send: (conversationId: string, text: string) => Promise<boolean>;
}

/**
 * One pusher per agy process: a newer one (say, after /new opened another conversation) stops the
 * older, and it exits when agy exits. It posts each batch of waking events into the conversation that
 * started it, which wakes that conversation when idle.
 */
export class Pusher {
  bin: string;
  dir: string;
  agyPid: number;
  conversationId: string;
  deps: PusherDeps;
  // The long poll of the agy process's room, by its key: a room that leaves aborts it, and the room
  // that a leave and a join bring gets its own.
  watcher: { key: string; controller: AbortController } | null = null;
  controller = new AbortController();

  constructor({ bin, dir, agyPid, conversationId }: PusherOptions, deps: PusherDeps = { cli: runCli, send: sendMessage }) {
    this.bin = bin;
    this.dir = dir;
    this.agyPid = agyPid;
    this.conversationId = conversationId;
    this.deps = deps;
  }

  get running(): boolean {
    if (this.controller.signal.aborted) return false;
    if (!isAlive(this.agyPid)) return false;
    return readPusher(this.dir, this.agyPid)?.pid === process.pid;
  }

  claim(): void {
    pruneGoneAgyState(this.dir);
    const previous = readPusher(this.dir, this.agyPid);
    // A record outlives its pusher, and its pid can come back as any process: only a pusher is stopped.
    // One that cannot be told apart stops by itself, as `running` sees the record name this process.
    if (previous && previous.pid !== process.pid && isPusherCommand(commandLineOf(previous.pid))) {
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

  /** Stop at once: abort every watch, so no `poll --push` child outlives the pusher. */
  stop(): void {
    this.controller.abort();
    this.watcher?.controller.abort();
    this.watcher = null;
    this.release();
  }

  async run(): Promise<void> {
    this.claim();
    while (this.running) {
      // A watched room needs no lookup: its watch answers, and ends when the room ends.
      if (this.watcher) {
        await sleep(ROOMS_EVERY_MS);
        continue;
      }
      const found = await roomOf(this.bin, this.agyPid, this.deps.cli);
      if (found === null) {
        await sleep(ROOMS_EVERY_MS);
        continue;
      }
      const { room } = found;
      const key = room ? watcherKey(room) : null;
      if (room && key !== null) {
        const controller = new AbortController();
        this.watcher = { key, controller };
        this.watch(room, controller.signal)
          .catch(() => undefined)
          .finally(() => {
            if (this.watcher?.controller === controller) this.watcher = null;
          });
      }
      await sleep(ROOMS_EVERY_MS);
    }
    this.stop();
  }

  // The daemon keeps what this session read: a watch serves what it has not confirmed, each shown
  // event once unless it is a turn still to deliver, so the pusher keeps no cursor, and one that takes
  // over from another goes on from where the daemon stands.
  async watch(room: Room, signal: AbortSignal): Promise<void> {
    const target = { gossip: room.gossip, nickname: room.nickname };
    while (this.running && !signal.aborted) {
      const res = await this.deps.cli(this.bin, watchArgs(target), WATCH_TIMEOUT_MS, signal);
      if (!this.running || signal.aborted) return;
      const batch = res.ok ? readWatchAnswer(res.stdout, room.nickname) : null;
      if (!batch) {
        await sleep(RETRY_MS);
        // The daemon may have died with no shutdown answer: a room that is gone or replaced ends the
        // watch, so the pusher looks for the next one. A failed lookup says neither.
        const found = await roomOf(this.bin, this.agyPid, this.deps.cli);
        if (found && (!found.room || watcherKey(found.room) !== watcherKey(room))) return;
        continue;
      }
      if (batch.shutdown) {
        // The room ended. The pusher stays, and looks for the room the agy process joins next: the
        // PreInvocation hook asks for a pusher once per window, so a new one could come too late.
        return;
      }
      // agy posts the gap inside the turn, so a gap stays in the post until a post confirms it.
      const gap = batch.anyGap;
      if (batch.waking.length === 0 && gap === null) {
        // Notices only, or a quiet park: the daemon moved past the notices by itself.
        if (batch.fresh.length === 0) await sleep(RETRY_MS);
        continue;
      }
      if (!(await this.deps.send(this.conversationId, formatPush(room, batch.waking, gap)))) {
        // Not delivered: nothing is confirmed, so the next watch serves the same turn again. A gap with
        // no turn is reported once, so its post waits for the next event, which carries the gap again.
        await sleep(RETRY_MS);
        continue;
      }
      if (batch.confirm) await this.deps.cli(this.bin, ackArgs(target, batch.confirm), ACK_TIMEOUT_MS, signal);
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
      pusher.stop();
      process.exit(0);
    });
  }
  await pusher.run();
}

if (isMainModule(import.meta.url, process.argv[1])) void main();

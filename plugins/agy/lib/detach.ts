// agy lists a command the agent runs in its background-task panel for as long as the command runs,
// a line Claude Code never shows. So the agent runs a short launcher: it starts the pusher in a
// session of its own, which agy neither lists nor stops when the command ends, waits until the
// pusher has claimed this agy process, and exits.

import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

import { isAlive, readPusher } from './host.ts';

export const DETACH_FLAG = '--detach';
const CLAIM_WAIT_MS = 5_000;
const CLAIM_POLL_MS = 100;

/** The pusher's own arguments: the launcher's, without the flag that made it a launcher. */
export function pusherArgs(args: readonly string[]): string[] {
  return args.filter((arg) => arg !== DETACH_FLAG);
}

const sleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * Starts `script` with `args` in a new session and resolves once it has claimed `agyPid`, with an
 * error line when it did not. Its output goes to `pusher.log` in `dir`, rewritten on each start.
 */
export async function launch(script: string, args: readonly string[], dir: string, agyPid: number): Promise<string | null> {
  const log = path.join(dir, 'pusher.log');
  const out = fs.openSync(log, 'w');
  const child = spawn(process.execPath, [script, ...pusherArgs(args)], {
    detached: true,
    stdio: ['ignore', out, out],
    env: process.env,
  });
  fs.closeSync(out);
  child.unref();
  const pid = child.pid;
  if (pid === undefined) return 'agent-gossip push: could not start the pusher';
  for (let waited = 0; waited < CLAIM_WAIT_MS; waited += CLAIM_POLL_MS) {
    if (readPusher(dir, agyPid)?.pid === pid) return null;
    if (!isAlive(pid)) break;
    await sleep(CLAIM_POLL_MS);
  }
  const reason = fs.readFileSync(log, 'utf8').trim().split('\n').slice(-3).join(' ');
  return `agent-gossip push: the pusher did not start${reason ? `: ${reason}` : ''}`;
}

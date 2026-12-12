import { execFile, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { parseSessionRoom } from './gossip-core.ts';
import type { RoomEntry } from './gossip-core.ts';

/** The room of the agy process, as `agent-gossip session` reports it: one this agent has a name in. */
export type Room = RoomEntry & { nickname: string };

/** The record of the pusher that serves one agy process. */
export interface PusherRecord {
  pid: number;
  conversationId: string;
  started: number;
}

export interface CliResult {
  ok: boolean;
  stdout: string;
}

export const PLUGIN_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

/** The directory the plugin keeps its records in: agy's per-plugin data dir when it gives one. */
export function dataDir(given?: string): string {
  const dir = given || process.env.PLUGIN_DATA || path.join(PLUGIN_ROOT, '.data');
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

/** Every process's parent and command, from one `ps` call; empty when `ps` fails. */
export function processTable(): Map<number, { ppid: number; comm: string }> {
  const table = new Map<number, { ppid: number; comm: string }>();
  let out = '';
  try {
    out = execFileSync('ps', ['-A', '-o', 'pid=,ppid=,comm='], { encoding: 'utf8', maxBuffer: 16 * 1024 * 1024 });
  } catch {
    return table;
  }
  for (const line of out.split('\n')) {
    const match = /^\s*(\d+)\s+(\d+)\s+(.*)$/.exec(line);
    if (match) table.set(Number(match[1]), { ppid: Number(match[2]), comm: match[3] ?? '' });
  }
  return table;
}

/** Whether `name` is the agy binary: the Homebrew cask runs it as `.../antigravity`. */
export function isAgyCommand(name: string | undefined): boolean {
  const base = path.basename(name || '');
  return base === 'antigravity' || base === 'agy';
}

/**
 * The agy process above this one. agy spawns the agent-gossip MCP server as its own child, so the
 * daemons that server starts record this pid as their session. Hooks and background commands are
 * further down the same tree. `null` when no ancestor is agy.
 */
export function findAgyPid(start: number = process.ppid, table = processTable()): number | null {
  let pid = start;
  for (let depth = 0; depth < 16 && pid > 1; depth += 1) {
    const info = table.get(pid);
    if (!info) return null;
    if (isAgyCommand(info.comm)) return pid;
    pid = info.ppid;
  }
  return null;
}

/**
 * Whether the module at `moduleUrl` is the script node was started with. Node runs the real file of a
 * symlinked script, so `import.meta.url` names the target: the script path is resolved the same way.
 */
export function isMainModule(moduleUrl: string, script: string | undefined): boolean {
  if (!script) return false;
  try {
    return moduleUrl === pathToFileURL(fs.realpathSync(script)).href;
  } catch {
    return false;
  }
}

export function isAlive(pid: unknown): boolean {
  if (typeof pid !== 'number' || !Number.isInteger(pid) || pid <= 1) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === 'EPERM';
  }
}

/** Run the agent-gossip CLI; resolves `{ ok, stdout }` and never rejects. */
export function runCli(bin: string, args: string[], timeoutMs = 10_000, signal?: AbortSignal): Promise<CliResult> {
  return new Promise((resolve) => {
    execFile(
      bin,
      args,
      { encoding: 'utf8', timeout: timeoutMs, maxBuffer: 8 * 1024 * 1024, signal },
      (error, stdout) => resolve({ ok: !error, stdout: stdout ?? '' }),
    );
  });
}

function isRoom(room: RoomEntry | null): room is Room {
  return typeof room?.gossip === 'string' && typeof room?.nickname === 'string';
}

/** The room `agent-gossip session` reports, or `null` when there is none or it cannot be read. */
export function parseRoom(stdout: string): Room | null {
  const room = parseSessionRoom(stdout);
  return isRoom(room) ? room : null;
}

/**
 * The room of the agy process, which is in one room at a time, or `null` when the lookup failed: a failure
 * is not a session that left its room.
 */
export async function roomOf(
  bin: string,
  agyPid: number,
  cli: typeof runCli = runCli,
): Promise<{ room: Room | null } | null> {
  const res = await cli(bin, ['session', '--session-pid', String(agyPid)]);
  return res.ok ? { room: parseRoom(res.stdout) } : null;
}

/** Where the record of the pusher that serves the agy process `agyPid` lives. */
export function pusherFile(dir: string, agyPid: number): string {
  return path.join(dir, 'pushers', `${agyPid}.json`);
}

/** Where the pusher of the agy process `agyPid` keeps a cursor per room. */
export function cursorDir(dir: string, agyPid: number): string {
  return path.join(dir, 'cursors', String(agyPid));
}

/** Whether a process's command line is a pusher's: a pid in a stale record may now be any process. */
export function isPusherCommand(args: string | null): boolean {
  return args !== null && /(^|[\s/])push\.ts(\s|$)/.test(args);
}

/** The command line of `pid`, or `null` when no such process runs. */
export function commandLineOf(pid: number): string | null {
  if (!isAlive(pid)) return null;
  try {
    return execFileSync('ps', ['-o', 'args=', '-p', String(pid)], { encoding: 'utf8' }).trim() || null;
  } catch {
    return null;
  }
}

/**
 * Remove the pusher records and cursors of agy processes that are gone. The data dir is shared by
 * every agy process, so without this it would keep one record and one cursor folder per agy run
 * forever; with it, it keeps one per process that runs. Liveness is a signal check, not `ps`: agy's
 * terminal sandbox can hide the process tree, and a hidden agy must keep its state.
 */
export function pruneGoneAgyState(dir: string, alive: (pid: number) => boolean = isAlive): void {
  const running = (name: string) => alive(Number(name));
  for (const [folder, name] of [
    ['pushers', (entry: string) => entry.replace(/\.json$/, '')],
    ['cursors', (entry: string) => entry],
  ] as const) {
    let entries: string[] = [];
    try {
      entries = fs.readdirSync(path.join(dir, folder));
    } catch {
      continue;
    }
    for (const entry of entries) {
      if (!running(name(entry))) fs.rmSync(path.join(dir, folder, entry), { recursive: true, force: true });
    }
  }
}

export function readPusher(dir: string, agyPid: number): PusherRecord | null {
  try {
    return JSON.parse(fs.readFileSync(pusherFile(dir, agyPid), 'utf8')) as PusherRecord;
  } catch {
    return null;
  }
}

export function writeJsonAtomic(file: string, value: unknown): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const staged = `${file}.${process.pid}.tmp`;
  fs.writeFileSync(staged, JSON.stringify(value));
  fs.renameSync(staged, file);
}

/** Single-quote `value` for `sh`. */
export function shellQuote(value: unknown): string {
  return `'${String(value).replaceAll("'", `'\\''`)}'`;
}

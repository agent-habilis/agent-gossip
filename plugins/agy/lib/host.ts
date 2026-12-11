// What the hook and the pusher share: the agent-gossip binary, the agy process that owns the rooms,
// the rooms themselves, and the record of the running pusher. Node built-ins only; Node runs this
// TypeScript as is (erasable syntax only).

import { execFile, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { parseSessionList } from './gossip-core.ts';
import type { RoomEntry } from './gossip-core.ts';

/** One room of the agy process, as `agent-gossip session` reports it: one this agent has a name in. */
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

/** The rooms `agent-gossip session` reports, as a list; empty on any failure. */
export function parseRooms(stdout: string): Room[] {
  return parseSessionList(stdout).filter(isRoom);
}

export async function roomsOf(bin: string, agyPid: number): Promise<Room[]> {
  const res = await runCli(bin, ['session', '--session-pid', String(agyPid)]);
  return res.ok ? parseRooms(res.stdout) : [];
}

/** Where the record of the pusher that serves the agy process `agyPid` lives. */
export function pusherFile(dir: string, agyPid: number): string {
  return path.join(dir, 'pushers', `${agyPid}.json`);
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

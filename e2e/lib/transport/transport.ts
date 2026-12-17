// How a script reaches a host: ssh for a real host, sh for --local.
import type { HostEntry } from "../hosts/hosts.ts";
import type { SafeId } from "../ids/ids.ts";
import { withBun } from "../scripts/scripts.ts";
import { q } from "../shell/shell.ts";

export type RunResult = { code: number; stdout: string; stderr: string; timedOut: boolean };

export class HostUnreachable extends Error {}

export interface Transport {
  readonly host: HostEntry;
  // `marker`: an argument of the host's sh, so that the host's ps shows whose work it is (workMarker).
  run(script: string, timeoutMs?: number, marker?: string): Promise<RunResult>;
  // Send a local file, gzipped, to the stdin of `script` on the host (receiveBinary). gzip -1
  // takes a debug build from 83 MB to 24 MB in about 1 s.
  send(localFile: string, script: string, timeoutMs?: number, marker?: string): Promise<RunResult>;
  // End every call in flight now, as a timeout does. The cleanup of a stopping run calls this first,
  // so that no call still at work starts a node behind it.
  abort(): void;
  close(): Promise<void>;
}

// A marker goes unquoted onto the command line of ssh and of the host's sh.
function markerArgs(marker: string | undefined): string[] {
  if (marker === undefined) return [];
  if (!/^[a-z0-9-]+$/.test(marker)) throw new Error(`unsafe marker ${JSON.stringify(marker)}`);
  return [marker];
}

// How long a call that hit its deadline, or was aborted, may still take to hand back what it read.
const GRACE_MS = 2_000;

// Before resolveHosts, a host's bun may be unknown; only findTools runs then, and it needs no bun.
const prelude = (host: HostEntry, script: string, binDir: string | undefined) =>
  host.bun ? withBun(host.bun, script, binDir) : script;

// The calls in flight of one transport, so that abort can end them.
class Calls {
  private readonly live = new Set<() => void>();
  add(stop: () => void): () => void {
    this.live.add(stop);
    return () => this.live.delete(stop);
  }
  stopAll() {
    for (const stop of [...this.live]) stop();
  }
}

// The script runs in a process group of its own (detached), and the deadline kills the whole group:
// killing only sh left a foreground child that held the output pipes, and the read waited for that
// child to end. The read itself also stops GRACE_MS after the kill, for a child that left the group.
// Nodes start in sessions of their own (host.ts start), so the kill never reaches them.
async function spawnScript(cmd: string[], script: string, timeoutMs: number, calls?: Calls): Promise<RunResult> {
  const proc = Bun.spawn(cmd, { stdin: new Blob([script]), stdout: "pipe", stderr: "pipe", detached: true });
  let timedOut = false;
  let killed: () => void = () => {};
  const afterKill = new Promise<void>((resolve) => (killed = resolve));
  const stop = () => {
    timedOut = true;
    try {
      process.kill(-proc.pid, "SIGKILL");
    } catch {
      proc.kill("SIGKILL");
    }
    killed();
  };
  const timer = setTimeout(stop, timeoutMs);
  const forget = calls?.add(stop);
  const out: Uint8Array[] = [];
  const err: Uint8Array[] = [];
  const drain = async (stream: ReadableStream<Uint8Array>, into: Uint8Array[]) => {
    for await (const chunk of stream) into.push(chunk);
  };
  const reads = Promise.all([drain(proc.stdout, out), drain(proc.stderr, err)]);
  const grace = afterKill.then(() => Bun.sleep(GRACE_MS));
  await Promise.race([reads, grace]);
  const code = await Promise.race([proc.exited, grace.then(() => -1)]);
  clearTimeout(timer);
  forget?.();
  const text = (chunks: Uint8Array[]) => Buffer.concat(chunks).toString("utf8");
  return { code, stdout: text(out), stderr: text(err), timedOut };
}

export class LocalTransport implements Transport {
  private readonly calls = new Calls();
  // binDir: see withBun. A transport of the run has one; the one that asks a host for its tools does not.
  constructor(readonly host: HostEntry, private readonly binDir?: string) {}
  run(script: string, timeoutMs = 120_000, marker?: string) {
    return spawnScript(["sh", "-s", ...markerArgs(marker)], prelude(this.host, script, this.binDir), timeoutMs, this.calls);
  }
  send(localFile: string, script: string, timeoutMs = 600_000, marker?: string) {
    const as = markerArgs(marker).join(" ");
    return spawnScript(["sh", "-c", `gzip -1 -c ${q(localFile)} | sh -c ${q(script)} ${as}`], "", timeoutMs, this.calls);
  }
  abort() {
    this.calls.stopAll();
  }
  async close() {}
}

// One ssh master connection per host and run: each call then skips the
// handshake, and parallel calls do not meet the MaxStartups limit of sshd.
// The script goes to `sh -s` on stdin: no quoting through ssh, and no login
// shell, so the binary paths in the hosts file must be absolute.
export class SshTransport implements Transport {
  private readonly control: string;
  private readonly calls = new Calls();
  constructor(readonly host: HostEntry, runId: SafeId, private readonly binDir?: string) {
    // Short path: a unix socket path has a limit near 104 bytes on macOS.
    this.control = `/tmp/agt-ssh-${runId.slice(-4)}-${host.tag}`;
  }
  private opts(): string[] {
    return [
      "-o", "BatchMode=yes",
      "-o", "ConnectTimeout=10",
      "-o", "ServerAliveInterval=15",
      "-o", "ServerAliveCountMax=3",
      "-o", "ControlMaster=auto",
      "-o", `ControlPath=${this.control}`,
      "-o", "ControlPersist=120",
    ];
  }
  async run(script: string, timeoutMs = 120_000, marker?: string) {
    // `--`: the host name is never read as an ssh option.
    const r = await spawnScript(["ssh", ...this.opts(), "--", this.host.name, "sh", "-s", ...markerArgs(marker)], prelude(this.host, script, this.binDir), timeoutMs, this.calls);
    // ssh exits 255 on its own errors (no route, auth, timeout).
    if (r.code === 255 && !r.timedOut) {
      throw new HostUnreachable(`${this.host.name}: ssh failed: ${r.stderr.trim().split("\n").pop()}`);
    }
    return r;
  }
  async send(localFile: string, script: string, timeoutMs = 600_000, marker?: string) {
    // ssh hands its command to the login shell of the host, which may not be sh: name sh, so that
    // the login shell has only one quoted word to read.
    const remote = [`sh -c ${q(prelude(this.host, script, this.binDir))}`, ...markerArgs(marker)].join(" ");
    const ssh = ["ssh", ...this.opts(), "--", this.host.name, remote].map(q).join(" ");
    const r = await spawnScript(["sh", "-c", `gzip -1 -c ${q(localFile)} | ${ssh}`], "", timeoutMs, this.calls);
    if (r.code === 255 && !r.timedOut) {
      throw new HostUnreachable(`${this.host.name}: ssh failed: ${r.stderr.trim().split("\n").pop()}`);
    }
    return r;
  }
  abort() {
    this.calls.stopAll();
  }
  async close() {
    await spawnScript(["ssh", ...this.opts(), "-O", "exit", "--", this.host.name], "", 10_000);
  }
}

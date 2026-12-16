// How a script reaches a host: ssh for a real host, sh for --local.
import type { HostEntry } from "../hosts/hosts.ts";
import type { SafeId } from "../ids/ids.ts";
import { withBun } from "../scripts/scripts.ts";
import { q } from "../shell/shell.ts";

export type RunResult = { code: number; stdout: string; stderr: string; timedOut: boolean };

export class HostUnreachable extends Error {}

export interface Transport {
  readonly host: HostEntry;
  run(script: string, timeoutMs?: number): Promise<RunResult>;
  // Send a local file, gzipped, to the stdin of `script` on the host (receiveBinary). gzip -1
  // takes a debug build from 83 MB to 24 MB in about 1 s.
  send(localFile: string, script: string, timeoutMs?: number): Promise<RunResult>;
  close(): Promise<void>;
}

// Before resolveHosts, a host's bun may be unknown; only findTools runs then, and it needs no bun.
const prelude = (host: HostEntry, script: string, binDir: string | undefined) =>
  host.bun ? withBun(host.bun, script, binDir) : script;

async function spawnScript(cmd: string[], script: string, timeoutMs: number): Promise<RunResult> {
  const proc = Bun.spawn(cmd, { stdin: new Blob([script]), stdout: "pipe", stderr: "pipe" });
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    proc.kill("SIGKILL");
  }, timeoutMs);
  const [stdout, stderr] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
  const code = await proc.exited;
  clearTimeout(timer);
  return { code, stdout, stderr, timedOut };
}

export class LocalTransport implements Transport {
  // binDir: see withBun. A transport of the run has one; the one that asks a host for its tools does not.
  constructor(readonly host: HostEntry, private readonly binDir?: string) {}
  run(script: string, timeoutMs = 120_000) {
    return spawnScript(["sh", "-s"], prelude(this.host, script, this.binDir), timeoutMs);
  }
  send(localFile: string, script: string, timeoutMs = 600_000) {
    return spawnScript(["sh", "-c", `gzip -1 -c ${q(localFile)} | sh -c ${q(script)}`], "", timeoutMs);
  }
  async close() {}
}

// One ssh master connection per host and run: each call then skips the
// handshake, and parallel calls do not meet the MaxStartups limit of sshd.
// The script goes to `sh -s` on stdin: no quoting through ssh, and no login
// shell, so the binary paths in the hosts file must be absolute.
export class SshTransport implements Transport {
  private readonly control: string;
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
  async run(script: string, timeoutMs = 120_000) {
    // `--`: the host name is never read as an ssh option.
    const r = await spawnScript(["ssh", ...this.opts(), "--", this.host.name, "sh", "-s"], prelude(this.host, script, this.binDir), timeoutMs);
    // ssh exits 255 on its own errors (no route, auth, timeout).
    if (r.code === 255 && !r.timedOut) {
      throw new HostUnreachable(`${this.host.name}: ssh failed: ${r.stderr.trim().split("\n").pop()}`);
    }
    return r;
  }
  async send(localFile: string, script: string, timeoutMs = 600_000) {
    // ssh hands its command to the login shell of the host, which may not be sh: name sh, so that
    // the login shell has only one quoted word to read.
    const remote = `sh -c ${q(prelude(this.host, script, this.binDir))}`;
    const ssh = ["ssh", ...this.opts(), "--", this.host.name, remote].map(q).join(" ");
    const r = await spawnScript(["sh", "-c", `gzip -1 -c ${q(localFile)} | ${ssh}`], "", timeoutMs);
    if (r.code === 255 && !r.timedOut) {
      throw new HostUnreachable(`${this.host.name}: ssh failed: ${r.stderr.trim().split("\n").pop()}`);
    }
    return r;
  }
  async close() {
    await spawnScript(["ssh", ...this.opts(), "-O", "exit", "--", this.host.name], "", 10_000);
  }
}

import { afterEach, describe, expect, test } from "bun:test";
import { q } from "../shell/shell.ts";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

const HOST = path.join(import.meta.dir, "host.ts");

const dirs: string[] = [];
function scratch(): string {
  const dir = mkdtempSync(path.join(tmpdir(), "e2e-host-"));
  dirs.push(dir);
  return dir;
}
afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true, force: true });
});

function run(...args: string[]) {
  const r = Bun.spawnSync([process.execPath, HOST, ...args]);
  return { code: r.exitCode, out: r.stdout.toString().trim(), err: r.stderr.toString() };
}

// pgrep -f on a unique marker: the processes of one test, and no others.
// Real use sends start's stdio to /dev/null or a file. A pipe would stay open in the detached child,
// and spawnSync would wait on it for the child's whole life.
function startDetached(...args: string[]): number {
  return Bun.spawnSync([process.execPath, HOST, "start", ...args], { stdin: "ignore", stdout: "ignore", stderr: "ignore" }).exitCode;
}

// The child of every start test: a bun timer whose own command line holds the marker. A `sh -c "sleep
// ...; : marker"` would leave its `sleep`, which has no marker, after the shell is killed.
const timer = (marker: string) => [process.execPath, "-e", "setTimeout(() => {}, 30_000)", marker];

function pids(marker: string): number[] {
  const r = Bun.spawnSync(["pgrep", "-f", marker]);
  return r.stdout.toString().split("\n").filter(Boolean).map(Number);
}

function ps(pid: number, field: string): string {
  return Bun.spawnSync(["ps", "-o", `${field}=`, "-p", String(pid)]).stdout.toString().trim();
}

// The processes of cmd, without its supervisor. The supervisor's command line holds the marker too,
// and it is up before it spawns cmd, so a test waits on these.
function children(marker: string): number[] {
  return pids(marker).filter((p) => !ps(p, "args").includes("host.ts supervise"));
}

async function waitFor(check: () => boolean, ms: number): Promise<boolean> {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (check()) return true;
    await Bun.sleep(100);
  }
  return check();
}

describe("age", () => {
  test("gives the seconds since the last change", () => {
    const file = path.join(scratch(), "run.json");
    writeFileSync(file, "");
    const past = new Date(Date.now() - 120_000);
    utimesSync(file, past, past);
    const secs = Number(run("age", file).out);
    expect(secs).toBeGreaterThanOrEqual(119);
    expect(secs).toBeLessThan(130);
  });

  test("gives 999999 for a missing file, so the warden counts it as stale", () => {
    expect(run("age", "/nonexistent/run.json").out).toBe("999999");
  });
});

describe("sha256", () => {
  test("matches node:crypto", () => {
    const file = path.join(scratch(), "blob.bin");
    const data = Buffer.alloc(3 * 1024 * 1024 + 7, 0xab);
    writeFileSync(file, data);
    expect(run("sha256", file).out).toBe(createHash("sha256").update(data).digest("hex"));
  });
});

describe("start", () => {
  test("returns at once and leaves cmd running in its own session", async () => {
    const marker = `e2e-host-test-${process.pid}-a`;
    const t0 = Date.now();
    expect(startDetached("30", ...timer(marker))).toBe(0);
    expect(Date.now() - t0).toBeLessThan(5_000);
    try {
      expect(await waitFor(() => children(marker).length > 0, 3_000)).toBe(true);
      const [child] = children(marker);
      expect(child).toBeDefined();
      const supervisor = Number(ps(child!, "ppid"));
      expect(ps(supervisor, "args")).toContain("host.ts supervise");
      // setsid makes it the leader of a new session and process group, so pgid is its own pid: the
      // controller's Ctrl-C and an ssh hangup do not reach it. (macOS ps prints 0 for sess.)
      expect(ps(supervisor, "pgid")).toBe(String(supervisor));
    } finally {
      Bun.spawnSync(["pkill", "-9", "-f", marker]);
    }
  });

  test("stops cmd after the life limit, and the supervisor with it", async () => {
    const marker = `e2e-host-test-${process.pid}-b`;
    startDetached("1", ...timer(marker));
    try {
      expect(await waitFor(() => pids(marker).length > 0, 3_000)).toBe(true);
      expect(await waitFor(() => pids(marker).length === 0, 5_000)).toBe(true);
    } finally {
      Bun.spawnSync(["pkill", "-9", "-f", marker]);
    }
  });

  test("a SIGTERM to the supervisor stops cmd", async () => {
    const marker = `e2e-host-test-${process.pid}-c`;
    startDetached("30", ...timer(marker));
    try {
      // Signal only once cmd runs, so that the test checks the forward to it.
      expect(await waitFor(() => children(marker).length > 0, 3_000)).toBe(true);
      const supervisor = pids(marker).find((p) => ps(p, "args").includes("host.ts supervise"));
      expect(supervisor).toBeDefined();
      process.kill(supervisor!, "SIGTERM");
      expect(await waitFor(() => pids(marker).length === 0, 5_000)).toBe(true);
    } finally {
      Bun.spawnSync(["pkill", "-9", "-f", marker]);
    }
  });
});

describe("start confirms", () => {
  // stderr to a file, as the warden launch does: a pipe would stay open in the detached child.
  const startWithErr = (...args: string[]) => {
    const err = `${require("node:os").tmpdir()}/e2e-start-err-${process.pid}-${Math.random()}`;
    const code = Bun.spawnSync(["sh", "-c", `${q(process.execPath)} ${q(HOST)} start ${args.map(q).join(" ")} </dev/null >/dev/null 2>${q(err)}`]).exitCode;
    const text = require("node:fs").readFileSync(err, "utf8") as string;
    require("node:fs").rmSync(err, { force: true });
    return { code, text };
  };
  test("fails, with the reason on stderr, when cmd cannot start", () => {
    const r = startWithErr("30", "/no/such/cmd");
    expect(r.code).toBe(1);
    expect(r.text).toContain("/no/such/cmd");
  });
  test("with --confirm-ms, fails when cmd exits at once", () => {
    const r = startWithErr("--confirm-ms", "500", "30", "sh", "-c", "exit 3");
    expect(r.code).toBe(1);
    expect(r.text).toContain("exited with 3");
  });
  test("with --confirm-ms, passes for a cmd that keeps running", async () => {
    const marker = `e2e-host-test-${process.pid}-confirm`;
    try {
      expect(startWithErr("--confirm-ms", "300", "30", ...timer(marker)).code).toBe(0);
      expect(children(marker).length).toBeGreaterThan(0);
    } finally {
      Bun.spawnSync(["pkill", "-9", "-f", marker]);
    }
  });
});

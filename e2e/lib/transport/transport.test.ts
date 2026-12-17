import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { q } from "../shell/shell.ts";
import { LocalTransport } from "./transport.ts";

const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true, force: true });
});

describe("send", () => {
  test("the bytes arrive whole on the stdin of the script, through gzip", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "e2e-send-"));
    dirs.push(dir);
    const src = path.join(dir, "src.bin");
    const dst = path.join(dir, "dst.bin");
    const data = Buffer.from(Array.from({ length: 300_000 }, (_, i) => (i * 7919) % 251));
    writeFileSync(src, data);
    const t = new LocalTransport({ name: "local", tag: "loc", site: "local" });
    const r = await t.send(src, `gunzip -c > ${q(dst)} && echo RECEIVED`);
    expect(r.stdout.trim()).toBe("RECEIVED");
    expect(Buffer.compare(readFileSync(dst), data)).toBe(0);
  });
});

describe("deadline", () => {
  const t = new LocalTransport({ name: "local", tag: "loc", site: "local" });
  test("ends a call whose foreground child holds the output pipes", async () => {
    // Killing only sh left `sleep` holding stdout, and the read waited the full 5 s.
    const t0 = Date.now();
    const r = await t.run("echo before; sleep 5; echo after", 300);
    expect(Date.now() - t0).toBeLessThan(2_500);
    expect(r.timedOut).toBe(true);
    expect(r.stdout).toBe("before\n");
  });
  test("abort ends every call in flight", async () => {
    const t0 = Date.now();
    const call = t.run("sleep 5", 60_000);
    await Bun.sleep(200);
    t.abort();
    const r = await call;
    expect(Date.now() - t0).toBeLessThan(2_500);
    expect(r.timedOut).toBe(true);
  });
  test("a call that ends in time is whole", async () => {
    const r = await t.run("echo out; echo err >&2; exit 3", 10_000);
    expect(r).toEqual({ code: 3, stdout: "out\n", stderr: "err\n", timedOut: false });
  });
});

describe("marker", () => {
  test("the host's sh carries the marker on its command line", async () => {
    const t = new LocalTransport({ name: "local", tag: "loc", site: "local" });
    const marker = `agt-work-r200101000000-${(process.pid % 0xffff).toString(16).padStart(4, "0")}`;
    const r = await t.run(`ps -o args= -p $$`, 10_000, marker);
    expect(r.stdout).toContain(marker);
  });
  test("a marker with a shell character is refused", () => {
    const t = new LocalTransport({ name: "local", tag: "loc", site: "local" });
    expect(() => t.run("true", 1_000, "x; reboot")).toThrow();
  });
});

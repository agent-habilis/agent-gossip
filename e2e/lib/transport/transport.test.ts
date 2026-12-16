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

import { describe, expect, test } from "bun:test";
import type { HostEntry } from "../hosts/hosts.ts";
import type { RunResult, Transport } from "../transport/transport.ts";
import { parseFound, resolveHosts } from "./resolve.ts";

function fakeTransport(host: HostEntry, stdout: string, calls: string[]): Transport {
  return {
    host,
    async run(script: string): Promise<RunResult> {
      calls.push(script);
      return { code: 0, stdout, stderr: "", timedOut: false };
    },
    async close() {},
  };
}

const entry = (extra: Partial<HostEntry> = {}): HostEntry => ({ name: "pi", tag: "pi", site: "lan", ...extra });

describe("resolveHosts", () => {
  test("fills in what the host reports", async () => {
    const calls: string[] = [];
    const [h] = await resolveHosts([entry()], (e) => fakeTransport(e, "BIN /usr/local/bin/agent-gossip\nBUN /home/me/.bun/bin/bun\n", calls));
    expect(h!.bin).toBe("/usr/local/bin/agent-gossip");
    expect(h!.bun).toBe("/home/me/.bun/bin/bun");
    expect(calls.length).toBe(1);
  });
  test("a path in hosts.json wins over what the host reports", async () => {
    const [h] = await resolveHosts([entry({ bin: "/opt/ag" })], (e) => fakeTransport(e, "BIN /usr/bin/agent-gossip\nBUN /b/bun\n", []));
    expect(h!.bin).toBe("/opt/ag");
  });
  test("a host with both paths set gets no call", async () => {
    const calls: string[] = [];
    await resolveHosts([entry({ bin: "/a", bun: "/b" })], (e) => fakeTransport(e, "", calls));
    expect(calls.length).toBe(0);
  });
  test("a missing tool names the hosts.json key to set", async () => {
    const run = resolveHosts([entry()], (e) => fakeTransport(e, "BIN /usr/bin/agent-gossip\nBUN \n", []));
    expect(run).rejects.toThrow(/no bun found: install it, or set "bun"/);
  });
});

describe("parseFound", () => {
  test("an empty path is empty", () => {
    expect(parseFound("BIN \nBUN /x/bun\n")).toEqual({ bin: "", bun: "/x/bun" });
  });
});

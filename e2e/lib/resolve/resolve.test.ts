import { describe, expect, test } from "bun:test";
import type { HostEntry } from "../hosts/hosts.ts";
import type { RunResult, Transport } from "../transport/transport.ts";
import { parseFound, resolveHosts } from "./resolve.ts";

function fakeTransport(host: HostEntry, stdout: string): Transport {
  return {
    host,
    async run(): Promise<RunResult> {
      return { code: 0, stdout, stderr: "", timedOut: false };
    },
    async send(): Promise<RunResult> {
      throw new Error("not used");
    },
    async close() {},
  };
}

const entry = (extra: Partial<HostEntry> = {}): HostEntry => ({ name: "pi", tag: "pi", site: "lan", ...extra });
const PI = "BIN /usr/local/bin/agent-gossip\nBUN /home/me/.bun/bin/bun\nOS Linux\nARCH aarch64\n";

describe("resolveHosts", () => {
  test("fills in the platform and the tools the host reports", async () => {
    const [h] = await resolveHosts([entry()], (e) => fakeTransport(e, PI), false);
    expect(h).toMatchObject({ platform: "linux-aarch64", bun: "/home/me/.bun/bin/bun", installedBin: undefined });
    const [installed] = await resolveHosts([entry()], (e) => fakeTransport(e, PI), true);
    expect(installed!.installedBin).toBe("/usr/local/bin/agent-gossip");
  });
  test("a path in hosts.json wins over what the host reports", async () => {
    const [h] = await resolveHosts([entry({ bin: "/opt/ag", bun: "/opt/bun" })], (e) => fakeTransport(e, PI), true);
    expect(h).toMatchObject({ installedBin: "/opt/ag", bun: "/opt/bun" });
  });
  test("no installed agent-gossip is fine when the run copies its build", async () => {
    const [h] = await resolveHosts([entry()], (e) => fakeTransport(e, "BIN \nBUN /b/bun\nOS Darwin\nARCH arm64\n"), false);
    expect(h).toMatchObject({ platform: "darwin-aarch64", installedBin: undefined });
  });
  test("an installed path the run will not use is not checked", async () => {
    const [h] = await resolveHosts([entry()], (e) => fakeTransport(e, "BIN /home/a user/bin/agent-gossip\nBUN /b/bun\nOS Linux\nARCH aarch64\n"), false);
    expect(h!.installedBin).toBeUndefined();
    const run = resolveHosts([entry()], (e) => fakeTransport(e, "BIN /home/a user/bin/agent-gossip\nBUN /b/bun\nOS Linux\nARCH aarch64\n"), true);
    expect(run).rejects.toThrow(/shell character/);
  });
  test("--installed needs an installed agent-gossip", async () => {
    const run = resolveHosts([entry()], (e) => fakeTransport(e, "BIN \nBUN /b/bun\nOS Linux\nARCH x86_64\n"), true);
    expect(run).rejects.toThrow(/no agent-gossip installed \(--installed\)/);
  });
  test("a missing bun names the hosts.json key to set", async () => {
    const run = resolveHosts([entry()], (e) => fakeTransport(e, "BIN /a\nBUN \nOS Linux\nARCH x86_64\n"), false);
    expect(run).rejects.toThrow(/no bun found: install it \(https:\/\/bun.sh\), or set "bun"/);
  });
});

describe("parseFound", () => {
  test("an empty path is empty", () => {
    expect(parseFound("BIN \nBUN /x/bun\nOS Linux\nARCH x86_64\n")).toEqual({ bin: "", bun: "/x/bun", os: "Linux", arch: "x86_64" });
  });
});

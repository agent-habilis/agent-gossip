import { platformOf } from "../build/build.ts";
import { checkToolPath, type HostEntry, type ResolvedHost } from "../hosts/hosts.ts";
import { findTools } from "../scripts/scripts.ts";
import type { Transport } from "../transport/transport.ts";

// Ask each host for its platform, its bun, and its installed agent-gossip (findTools). A path set in
// hosts.json wins. The installed agent-gossip is required only when the run tests it (--installed):
// otherwise the run copies its own build to the host.
export async function resolveHosts(
  entries: HostEntry[],
  transportOf: (entry: HostEntry) => Transport,
  needInstalled: boolean,
): Promise<ResolvedHost[]> {
  return Promise.all(
    entries.map(async (entry): Promise<ResolvedHost> => {
      const transport = transportOf(entry);
      try {
        const found = parseFound((await transport.run(findTools(), 30_000)).stdout);
        const bun = entry.bun ?? found.bun;
        if (!bun) throw new Error(`${entry.name}: no bun found: install it (https://bun.sh), or set "bun" in hosts.json`);
        const installed = entry.bin ?? (found.bin || undefined);
        if (needInstalled && !installed) {
          throw new Error(`${entry.name}: no agent-gossip installed (--installed): install it, or set "bin" in hosts.json`);
        }
        if (!found.os || !found.arch) throw new Error(`${entry.name}: uname gave no platform`);
        return {
          ...entry,
          bun: checkToolPath(bun, `${entry.name}: bun`),
          platform: platformOf(found.os, found.arch),
          // Without --installed, the run copies its own build, and the installed path is never used.
          installedBin: needInstalled && installed !== undefined ? checkToolPath(installed, `${entry.name}: agent-gossip`) : undefined,
        };
      } finally {
        await transport.close();
      }
    }),
  );
}

export function parseFound(stdout: string): { bin: string; bun: string; os: string; arch: string } {
  const line = (key: string) => stdout.split("\n").find((l) => l.startsWith(`${key} `))?.slice(key.length + 1).trim() ?? "";
  return { bin: line("BIN"), bun: line("BUN"), os: line("OS"), arch: line("ARCH") };
}

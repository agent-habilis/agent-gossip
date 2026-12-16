import { checkToolPath, type Host, type HostEntry } from "../hosts/hosts.ts";
import { findTools } from "../scripts/scripts.ts";
import type { Transport } from "../transport/transport.ts";

// Fill in the bin and bun that hosts.json leaves out, by asking each host (findTools). A host with
// both set gets no call.
export async function resolveHosts(entries: HostEntry[], transportOf: (entry: HostEntry) => Transport): Promise<Host[]> {
  return Promise.all(
    entries.map(async (entry): Promise<Host> => {
      if (entry.bin && entry.bun) return { ...entry, bin: entry.bin, bun: entry.bun };
      const transport = transportOf(entry);
      try {
        const found = parseFound((await transport.run(findTools(), 30_000)).stdout);
        const pick = (key: "bin" | "bun", tool: string) => {
          const value = entry[key] ?? found[key];
          if (!value) throw new Error(`${entry.name}: no ${tool} found: install it, or set "${key}" in hosts.json`);
          return checkToolPath(value, `${entry.name}: ${tool}`);
        };
        return { ...entry, bin: pick("bin", "agent-gossip"), bun: pick("bun", "bun") };
      } finally {
        await transport.close();
      }
    }),
  );
}

export function parseFound(stdout: string): { bin: string; bun: string } {
  const line = (key: string) => stdout.split("\n").find((l) => l.startsWith(`${key} `))?.slice(key.length + 1).trim() ?? "";
  return { bin: line("BIN"), bun: line("BUN") };
}

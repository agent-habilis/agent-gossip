import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

// The MacBook that runs `bun run.ts` is the controller only.
// `bin` is expanded by the remote sh, so `$HOME` works; `~` inside quotes does not.
export type Host = {
  name: string; // ssh host name, or "local" for the controller itself
  tag: string; // short name in nicknames
  site: string; // hosts on one site share a LAN, so mDNS can join them
  bin: string; // absolute path: the ssh shell is not a login shell
  bun?: string; // absolute path or $HOME/...; default DEFAULT_BUN, where the bun installer puts it
  personal?: boolean; // a personal machine: used only when named with --allow-personal
};

export const DEFAULT_BUN = "$HOME/.bun/bin/bun";

// `--local`: every node runs on the controller, with no ssh, under the bun that runs the controller.
export const LOCAL: Host = { name: "local", tag: "loc", site: "local", bin: "agent-gossip", bun: process.execPath };

export const bunOf = (h: Host) => h.bun ?? DEFAULT_BUN;

const TAG = /^[a-z0-9]{2,4}$/;

export function parseHosts(text: string, source: string): Host[] {
  const list = JSON.parse(text) as Host[];
  if (!Array.isArray(list) || list.length === 0) throw new Error(`${source}: need a non-empty array`);
  for (const h of list) {
    if (!h.name || !TAG.test(h.tag) || !h.site || !h.bin) {
      throw new Error(`${source}: bad host ${JSON.stringify(h)} (need name, tag [a-z0-9]{2,4}, site, bin)`);
    }
    for (const key of ["bin", "bun"] as const) {
      const value = h[key];
      if (value === undefined) continue;
      if (!value.startsWith("/") && !value.startsWith("$HOME/")) {
        throw new Error(`${source}: ${key} of ${h.name} must be absolute or start with $HOME/`);
      }
      // Both go unquoted into every script.
      if (!/^[A-Za-z0-9$._\/-]+$/.test(value)) throw new Error(`${source}: ${key} of ${h.name} has a shell character`);
    }
  }
  if (new Set(list.map((h) => h.tag)).size !== list.length) throw new Error(`${source}: tags must be unique`);
  return list;
}

// Personal hosts are never in the default set. A run uses one only when
// --allow-personal names it.
export function selectHosts(all: Host[], tags: string[] | null, allowPersonal: string[]): Host[] {
  const allowed = (h: Host) => !h.personal || allowPersonal.includes(h.name) || allowPersonal.includes(h.tag);
  if (!tags) return all.filter(allowed);
  const picked = tags.map((t) => {
    const h = all.find((x) => x.tag === t || x.name === t);
    if (!h) throw new Error(`unknown host ${t}`);
    if (!allowed(h)) throw new Error(`${h.name} is a personal host: name it with --allow-personal ${h.name} to use it`);
    return h;
  });
  return picked;
}

// hosts.json is gitignored: it names the machines of the user. hosts.example.json shows the shape.
export function loadHosts(root: string): Host[] {
  const path = join(root, "hosts.json");
  if (!existsSync(path)) throw new Error(`no hosts.json: copy hosts.example.json to hosts.json and edit it`);
  return parseHosts(readFileSync(path, "utf8"), "hosts.json");
}

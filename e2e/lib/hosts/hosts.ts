import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

// One host as hosts.json gives it, with the defaults filled in. Only `name` is required: the
// controller finds `bun`, and with --installed `bin`, on the host when they are not set (resolveHosts).
export type HostEntry = {
  name: string; // ssh host name, or "local" for the controller itself
  tag: string; // short name in nicknames; default: from the name
  site: string; // hosts on one site share a LAN, so mDNS can join them; default: DEFAULT_SITE
  bin?: string | undefined; // the installed agent-gossip, for --installed: absolute path or $HOME/...
  bun?: string | undefined; // absolute path or $HOME/...
  personal?: boolean | undefined; // a personal machine: used only when named with --allow-personal
};

// A host the controller has asked: its platform (`darwin-aarch64`, `linux-x86_64`, ...) picks the
// build it gets, and bun runs every script.
export type ResolvedHost = HostEntry & { bun: string; platform: string; installedBin: string | undefined };

// A host in one run. `bin` is the agent-gossip this run tests on it: the build that the run copied
// into its run folder, the build itself with --local, or the installed one with --installed.
export type Host = ResolvedHost & { bin: string };

// One shared site by default: then mDNS expects every host, and a host on
// another LAN fails the lookup scenario until it gets its own site. A site per
// host would make mDNS expect nobody, and pass on nothing.
export const DEFAULT_SITE = "lan";

// `--local`: every node runs on the controller, with no ssh, under the bun that runs the controller.
export function localHost(bin: string | undefined): HostEntry {
  return { name: "local", tag: "loc", site: "local", bin, bun: process.execPath };
}

const TAG = /^[a-z0-9]{2,4}$/;

// The initials of the leading parts of the host name, then its last part: `lab-pi3` gives `lpi3`,
// `user@mac-mini.lan` gives `mmin`. Names often share a prefix (a site) and differ at the end.
export function tagOf(name: string): string {
  const host = name.replace(/^.*@/, "").split(".")[0]!.toLowerCase();
  const parts = host.split(/[^a-z0-9]+/).filter(Boolean);
  const last = parts.pop() ?? "";
  return (parts.map((p) => p[0]).join("") + last).slice(0, 4);
}

// The remote sh is not a login shell, so a path must be absolute (or start with $HOME/, which sh
// expands; `~` inside quotes does not). Every script quotes it (shellPath), so a space is fine; a
// line break would end the line of the script.
export function checkToolPath(value: string, what: string): string {
  if (!value.startsWith("/") && !value.startsWith("$HOME/")) throw new Error(`${what} must be absolute or start with $HOME/, not ${value}`);
  if (/[\n\r\0]/.test(value)) throw new Error(`${what} has a line break: ${JSON.stringify(value)}`);
  return value;
}

type Raw = { name?: unknown; tag?: unknown; site?: unknown; bin?: unknown; bun?: unknown; personal?: unknown };

export function parseHosts(text: string, source: string): HostEntry[] {
  const list = JSON.parse(text) as Raw[];
  if (!Array.isArray(list) || list.length === 0) throw new Error(`${source}: need a non-empty array`);
  const hosts = list.map((raw): HostEntry => {
    if (typeof raw.name !== "string" || !raw.name) throw new Error(`${source}: a host needs a name: ${JSON.stringify(raw)}`);
    const name = raw.name;
    // ssh would read a leading "-" as one of its options.
    if (name.startsWith("-") || /\s/.test(name)) throw new Error(`${source}: a host name cannot start with "-" or hold a space: ${JSON.stringify(name)}`);
    const tag = typeof raw.tag === "string" ? raw.tag : tagOf(name);
    if (!TAG.test(tag)) throw new Error(`${source}: ${name} needs a "tag" of 2 to 4 characters [a-z0-9] (from its name: "${tag}")`);
    // A string such as "true" would read as false and put a personal host in the default set.
    if (raw.personal !== undefined && typeof raw.personal !== "boolean") {
      throw new Error(`${source}: "personal" of ${name} must be true or false, not ${JSON.stringify(raw.personal)}`);
    }
    const path = (key: "bin" | "bun") =>
      typeof raw[key] === "string" ? checkToolPath(raw[key], `${source}: ${key} of ${name}`) : undefined;
    return {
      name,
      tag,
      site: typeof raw.site === "string" && raw.site ? raw.site : DEFAULT_SITE,
      bin: path("bin"),
      bun: path("bun"),
      personal: raw.personal === true,
    };
  });
  const seen = new Map<string, string>();
  for (const h of hosts) {
    const other = seen.get(h.tag);
    if (other) throw new Error(`${source}: ${other} and ${h.name} both have the tag "${h.tag}": set "tag" on one`);
    seen.set(h.tag, h.name);
  }
  return hosts;
}

// Personal hosts are never in the default set. A run uses one only when
// --allow-personal names it.
export function selectHosts(all: HostEntry[], tags: string[] | null, allowPersonal: string[]): HostEntry[] {
  const allowed = (h: HostEntry) => !h.personal || allowPersonal.includes(h.name) || allowPersonal.includes(h.tag);
  if (!tags) return all.filter(allowed);
  const picked = tags.map((t) => {
    const h = all.find((x) => x.tag === t || x.name === t);
    if (!h) throw new Error(`unknown host ${t}`);
    if (!allowed(h)) throw new Error(`${h.name} is a personal host: name it with --allow-personal ${h.name} to use it`);
    return h;
  });
  // Once by name and once by tag is still twice: two wardens in one run folder, two copies to one file.
  const twice = picked.find((h, i) => picked.indexOf(h) !== i);
  if (twice) throw new Error(`--hosts names ${twice.name} twice`);
  return picked;
}

// hosts.json is gitignored: it names the machines of the user. hosts.example.json shows the shape.
export function loadHosts(root: string): HostEntry[] {
  const path = join(root, "hosts.json");
  if (!existsSync(path)) {
    throw new Error(`no hosts.json: run with --local, or copy hosts.example.json to hosts.json and list your ssh hosts`);
  }
  return parseHosts(readFileSync(path, "utf8"), "hosts.json");
}

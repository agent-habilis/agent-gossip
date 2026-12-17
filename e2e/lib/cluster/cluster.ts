// A set of agent-gossip nodes on a set of hosts, for one run.
import { activePeers, eventsOf, isFormed, parseBody, type PollEvent, type PollRow, type Receipt, type Snap } from "../analysis/analysis.ts";
import { readFileSync } from "node:fs";
import { sha256File } from "../build/build.ts";
import type { Host, ResolvedHost } from "../hosts/hosts.ts";
import { gossipId, safeId, type GossipId, type SafeId } from "../ids/ids.ts";
import type { Results } from "../results/results.ts";
import * as S from "../scripts/scripts.ts";
import { LocalTransport, SshTransport, type RunResult, type Transport } from "../transport/transport.ts";

export type Node = { host: Host; nick: SafeId };

export type ClusterOptions = {
  local: boolean;
  ttlSecs: number; // life limit of each node on its host
  heartbeatStaleSecs: number; // the warden stops the run when run.json is older
  periodMs: number; // poll period of the controller: the time resolution
  force: boolean; // start even if another run is on a host
  allowSkew: boolean; // start even if the hosts have different versions
};

export class NodeNotReady extends Error {}

// The run is stopping (a signal): the cluster takes no new work.
export class RunStopping extends Error {}

export type HostFacts = {
  host: string;
  platform: string;
  version: string;
  bun: string;
  relayUrl: boolean;
  disk: string;
  offsetMs: number;
  rttMs: number;
};

// The agent-gossip a run tests: the builds of the tree by platform (copied to each host, or used in
// place with --local), or the one installed on each host (--installed).
export type Binaries = { kind: "built"; byPlatform: Map<string, string> } | { kind: "installed" };

const HOST_SOURCE = readFileSync(new URL("../host/host.ts", import.meta.url), "utf8");

// 7 days: longer than any soak the suite runs.
const WARDEN_BACKSTOP_SECS = 7 * 24 * 3600;

export class Cluster {
  readonly nodes: Node[] = [];
  readonly facts = new Map<string, HostFacts>();
  // The hosts of this run, each with the agent-gossip it tests: scenarios take these.
  readonly hosts: Host[];
  private readonly transports = new Map<string, Transport>();
  // What each host had before the run (preflight), so that cleanup leaves it so. A host the
  // preflight never reached has no entry, and the cleanup then removes no folder but the run's.
  private readonly found = new Map<string, S.Found>();
  private beat: ReturnType<typeof setInterval> | null = null;
  // Set by shutdown. Every call of the scenario goes through t(), which then refuses it.
  private stopping = false;
  private readonly inflight = new Set<Promise<unknown>>();
  private finalCleanup: Promise<string[]> | null = null;

  constructor(
    readonly runId: SafeId,
    resolved: ResolvedHost[],
    readonly results: Results,
    readonly opts: ClusterOptions,
    private readonly binaries: Binaries,
  ) {
    // Every host runs the agent-gossip in the kept folder of the run (S.keepDir): placeBuilds puts it there.
    for (const h of resolved) this.sourceOf(h);
    this.hosts = resolved.map((h) => ({ ...h, bin: S.binFile(runId) }));
    for (const h of this.hosts) {
      const binDir = S.keepDir(runId);
      this.transports.set(h.name, opts.local ? new LocalTransport(h, binDir) : new SshTransport(h, runId, binDir));
    }
  }

  // The agent-gossip a host gets: a local build to copy (`copy`), or a path on the host to link.
  private sourceOf(h: ResolvedHost): { copy: string } | { link: string } {
    if (this.binaries.kind === "installed") {
      if (!h.installedBin) throw new Error(`${h.name}: no agent-gossip installed`);
      return { link: h.installedBin };
    }
    const build = this.binaries.byPlatform.get(h.platform);
    if (!build) throw new Error(`${h.name}: no build for ${h.platform}`);
    return this.opts.local ? { link: build } : { copy: build };
  }

  // The transport of a host for the work of the scenario: refused once the run stops, and tracked,
  // so that shutdown can wait for what is in flight.
  // A call that shutdown aborted throws RunStopping, not a timed-out result: the scenario must stop,
  // not go on to a verdict from half-read answers. Each script runs under the run's work marker, so
  // that the cleanup can stop it on the host too.
  private t(host: Host): { run: (script: string, timeoutMs?: number) => Promise<RunResult>; send: (file: string, script: string, timeoutMs?: number) => Promise<RunResult> } {
    if (this.stopping) throw new RunStopping(`${host.name}: the run is stopping`);
    const transport = this.tc(host);
    const marker = S.workMarker(this.runId);
    const track = (call: Promise<RunResult>): Promise<RunResult> => {
      const checked = call.then((r) => {
        if (this.stopping) throw new RunStopping(`${host.name}: the run is stopping`);
        return r;
      });
      this.inflight.add(checked);
      void checked.finally(() => this.inflight.delete(checked)).catch(() => {});
      return checked;
    };
    return {
      run: (script, timeoutMs) => track(transport.run(script, timeoutMs, marker)),
      send: (file, script, timeoutMs) => track(transport.send(file, script, timeoutMs, marker)),
    };
  }

  get isStopping(): boolean {
    return this.stopping;
  }

  // The transport for the cleanup, which must run after shutdown too.
  private tc(host: Host): Transport {
    return this.transports.get(host.name)!;
  }

  // Before the cleanup of a stopping run: take no new work, end the calls in flight, and wait for
  // them to settle. A call still at work could start a node after the cleanup checked its host.
  async shutdown() {
    this.stopping = true;
    this.stopBeat();
    for (const transport of this.transports.values()) transport.abort();
    await Promise.allSettled([...this.inflight]);
  }

  log(text: string) {
    console.log(`${new Date().toISOString().slice(11, 19)} ${text}`);
  }

  // A nick starts with the run id, so cleanup globs match this run only.
  nick(host: Host, label: string): SafeId {
    return safeId(`${this.runId}-${host.tag}-${label}`);
  }

  // Check each host and note what it has, start its warden, put the build on it, then check the
  // agent-gossip that the run tests and measure the clock offset against the controller.
  async preflight(): Promise<void> {
    const checked = new Map<string, { bun: string; disk: string }>();
    await Promise.all(
      this.hosts.map(async (h) => {
        const kv = keyValues((await this.t(h).run(S.preflight(), 30_000)).stdout);
        const bun = kv.get("BUN") ?? "no";
        if (bun === "no") throw new Error(`${h.name}: bun at ${h.bun} does not run`);
        const bad = `${h.name}: ${S.RUNS_ROOT} is a link or another user's: remove it`;
        if (kv.get("ROOT") === "bad") throw new Error(bad);
        this.found.set(h.name, { root: kv.get("ROOT") === "yes", base: kv.get("BASE") === "yes" });
        const claim = /CLAIM (\w+) ?(.*)/.exec((await this.t(h).run(S.claimHost(this.runId, this.opts.force), 30_000)).stdout);
        if (claim?.[1] === "busy") throw new Error(`${h.name}: another run is active (${claim[2]}). Stop it, or pass --force`);
        if (claim?.[1] === "bad") throw new Error(bad);
        if (claim?.[1] === "locked") throw new Error(`${h.name}: a claim of the host never let go: run \`bun run.ts cleanup\``);
        if (claim?.[1] !== "ok") throw new Error(`${h.name}: claim of the host failed`);
        const disk = kv.get("DISK") ?? "?";
        if (parseInt(disk) >= 95) this.log(`warning: ${h.name} /tmp disk is ${disk} full`);
        checked.set(h.name, { bun, disk });
      }),
    );
    await this.removeStaleRuns();
    await this.startWardens();
    await this.placeBuilds();
    await Promise.all(
      this.hosts.map(async (h) => {
        const kv = keyValues((await this.t(h).run(S.toolFacts(h.bin), 30_000)).stdout);
        const version = kv.get("VERSION") ?? "";
        if (!version.startsWith("agent-gossip")) throw new Error(`${h.name}: no agent-gossip runs at ${h.bin}`);
        const { offsetMs, rttMs } = await this.clockOffset(h);
        const { bun, disk } = checked.get(h.name)!;
        this.facts.set(h.name, { host: h.name, platform: h.platform, version, bun, relayUrl: kv.get("RELAYURL") === "yes", disk, offsetMs, rttMs });
      }),
    );
    const versions = new Set([...this.facts.values()].map((f) => f.version));
    if (versions.size > 1 && !this.opts.allowSkew) {
      throw new Error(`version skew: ${[...this.facts.values()].map((f) => `${f.host}=${f.version}`).join(", ")}. Pass --allow-skew to run anyway`);
    }
    this.results.raw("preflight", { facts: [...this.facts.values()], found: Object.fromEntries(this.found) });
  }

  // Copy the build of each host's platform into the run, and check that the host has the same bytes.
  // --local and --installed link the agent-gossip they test instead.
  private async placeBuilds() {
    const hashes = new Map<string, Promise<string>>();
    const hashOf = (file: string) => hashes.get(file) ?? hashes.set(file, sha256File(file)).get(file)!;
    // allSettled, not all: a copy that fails must not start the cleanup while another host's copy still
    // writes, or that copy lands after the host's leftover check and stays.
    const copies = await Promise.allSettled(
      this.hosts.map(async (h) => {
        const source = this.sourceOf(h);
        if ("link" in source) {
          const r = await this.t(h).run(S.linkBinary(this.runId, source.link), 30_000);
          if (!r.stdout.includes("LINKED")) throw new Error(`${h.name}: link to ${source.link} failed: ${r.stderr.trim()}`);
          return;
        }
        const build = source.copy;
        const t0 = Date.now();
        const sent = await this.t(h).send(build, S.receiveBinary(this.runId));
        if (!sent.stdout.includes("RECEIVED")) throw new Error(`${h.name}: copy of the build failed: ${sent.stderr.trim()}`);
        const remote = (await this.t(h).run(S.sha256(this.runId, h.bin), 120_000)).stdout.trim();
        if (remote !== (await hashOf(build))) throw new Error(`${h.name}: the build arrived changed (sha256 ${remote})`);
        this.log(`${h.name}: build for ${h.platform} copied in ${((Date.now() - t0) / 1000).toFixed(1)} s`);
      }),
    );
    const failed = copies.find((c) => c.status === "rejected");
    if (failed) throw failed.reason;
  }

  // Earlier runs that ended without their cleanup leave files in the runtime
  // folder, which every agent-gossip on the host sweeps on each start.
  private async removeStaleRuns() {
    await Promise.all(
      this.hosts.map(async (h) => {
        const r = await this.t(h).run(S.removeStaleRuns(), 60_000);
        const n = Number(/STALE (\d+)/.exec(r.stdout)?.[1] ?? 0);
        if (n > 0) this.log(`${h.name}: removed ${n} files of earlier runs`);
      }),
    );
  }

  // The heartbeat ends the warden, not a clock: a run can last longer than any one node's ttl (nodes
  // start late, cases follow each other), and a warden that dies first leaves the host dirty when the
  // controller goes. The limit is only a backstop against a warden that never ends.
  private wardenLifeSecs(): number {
    return WARDEN_BACKSTOP_SECS;
  }

  // One warden per host, then a heartbeat every 60 s. See wardenScript.
  private async startWardens() {
    await Promise.all(
      this.hosts.map(async (h) => {
        const r = await this.t(h).run(S.startWarden(this.runId, this.opts.heartbeatStaleSecs, this.wardenLifeSecs(), HOST_SOURCE, this.foundOf(h)), 30_000);
        if (!r.stdout.includes("WARDEN")) throw new Error(`${h.name}: warden did not start: ${r.stderr.trim()}`);
      }),
    );
    this.beat ??= setInterval(() => {
      for (const h of this.hosts) this.tc(h).run(S.touchHeartbeat(this.runId), 30_000).catch(() => {});
    }, 60_000);
  }

  // Host time minus controller time, from the sample with the shortest round trip.
  private async clockOffset(h: Host): Promise<{ offsetMs: number; rttMs: number }> {
    let best = { offsetMs: 0, rttMs: Infinity };
    for (let i = 0; i < 5; i++) {
      const t0 = Date.now();
      const r = await this.t(h).run(S.NOW_MS, 15_000);
      const t1 = Date.now();
      const remote = Number(r.stdout.trim());
      if (!Number.isFinite(remote)) continue;
      if (t1 - t0 < best.rttMs) best = { offsetMs: remote - (t0 + t1) / 2, rttMs: t1 - t0 };
    }
    return best;
  }

  offsetOfHost(name: string): number {
    return this.facts.get(name)?.offsetMs ?? 0;
  }

  offsetOfNick(nick: string): number {
    const n = this.nodes.find((x) => x.nick === nick);
    return n ? this.offsetOfHost(n.host.name) : 0;
  }

  resolutionMs(): number {
    const rtt = Math.max(0, ...[...this.facts.values()].map((f) => f.rttMs));
    return this.opts.periodMs + rtt;
  }

  // Start nodes, grouped per host: one ssh call per host. Throws
  // NodeNotReady with the stderr tail of each node that did not come up.
  async start(list: { host: Host; args: S.DaemonArgs }[]): Promise<string[]> {
    const byHost = new Map<Host, S.DaemonArgs[]>();
    for (const x of list) byHost.set(x.host, [...(byHost.get(x.host) ?? []), x.args]);
    const lines: string[] = [];
    await Promise.all(
      [...byHost].map(async ([h, argsList]) => {
        const script = [
          // No node starts unless the run folders are the user's own: sh runs on after a failed line.
          `${S.mkRunDir(this.runId)} || { echo "NOTREADY ${h.name} ${S.RUNS_ROOT} is a link or another user's"; exit 1; }`,
          ...argsList.map((a) => S.startNode(h.bin, this.runId, a, this.opts.ttlSecs)),
          ...argsList.map((a) => S.readyNode(h.bin, this.runId, a.nick)),
        ].join("\n");
        for (const a of argsList) this.nodes.push({ host: h, nick: a.nick });
        const r = await this.t(h).run(script, 90_000);
        if (r.timedOut) throw new NodeNotReady(`${h.name}: ready timed out for ${argsList.map((a) => a.nick).join(", ")}`);
        lines.push(...r.stdout.split("\n").filter((l) => l.startsWith("READY ") || l.startsWith("NOTREADY ")));
      }),
    );
    const bad = lines.filter((l) => l.startsWith("NOTREADY "));
    if (bad.length) throw new NodeNotReady(`not ready: ${bad.join(" | ")}`);
    return lines;
  }

  async create(host: Host, label: string, extra: Partial<S.DaemonArgs> = {}): Promise<{ node: Node; gossip: GossipId }> {
    const nick = this.nick(host, label);
    const lines = await this.start([{ host, args: { verb: "create", nick, ...extra } }]);
    const json = lines[0]!.slice(`READY ${nick} `.length);
    const gossip = gossipId((JSON.parse(json) as { gossip?: string }).gossip ?? "");
    this.results.raw("create", { host: host.name, nick, gossip });
    this.log(`gossip ${gossip} created by ${nick}`);
    return { node: { host, nick }, gossip };
  }

  async join(gossip: GossipId, list: { host: Host; label: string }[], extra: Partial<S.DaemonArgs> = {}): Promise<Node[]> {
    const nodes = list.map((x) => ({ host: x.host, nick: this.nick(x.host, x.label) }));
    await this.start(nodes.map((n) => ({ host: n.host, args: { verb: "join", gossip, nick: n.nick, ...extra } })));
    return nodes;
  }

  private groupByHost(nodes: Node[]): Map<Host, Node[]> {
    const m = new Map<Host, Node[]>();
    for (const n of nodes) m.set(n.host, [...(m.get(n.host) ?? []), n]);
    return m;
  }

  private async perNodeJson<T>(nodes: Node[], build: (h: Host, n: Node) => string): Promise<(T & { host: string })[]> {
    const parts = await Promise.all(
      [...this.groupByHost(nodes)].map(async ([h, ns]) => {
        const r = await this.t(h).run(ns.map((n) => build(h, n)).join("\n"));
        return r.stdout
          .split("\n")
          .filter((l) => l.startsWith("{"))
          .flatMap((l) => {
            try {
              return [{ host: h.name, ...(JSON.parse(l) as T) }];
            } catch {
              return [];
            }
          });
      }),
    );
    return parts.flat();
  }

  snapshot(gossip: GossipId, nodes = this.nodes): Promise<Snap[]> {
    return this.perNodeJson<Snap>(nodes, (h, n) => S.snapshotNode(h.bin, gossip, n.nick));
  }

  // Poll until each node sees what `expected` names for it, or the timeout.
  async waitFormed(gossip: GossipId, nodes: Node[], expected: (nick: string) => string[], timeoutMs: number) {
    const t0 = Date.now();
    let snaps: Snap[] = [];
    while (Date.now() - t0 < timeoutMs) {
      snaps = await this.snapshot(gossip, nodes);
      if (snaps.length === nodes.length && isFormed(snaps, expected)) {
        return { formed: true, ms: Date.now() - t0, snaps };
      }
      await Bun.sleep(this.opts.periodMs);
    }
    return { formed: false, ms: Date.now() - t0, snaps };
  }

  // Every node sees every other node in `nodes`.
  static allOf(nodes: Node[]) {
    return (nick: string) => nodes.map((n) => n.nick).filter((n) => n !== nick);
  }

  async poll(gossip: GossipId, nodes = this.nodes): Promise<Receipt[]> {
    const rows = await this.perNodeJson<PollRow>(nodes, (h, n) =>
      S.pollNode(h.bin, gossip, n.nick),
    );
    const out: Receipt[] = [];
    for (const row of rows) {
      for (const e of eventsOf(row.events)) {
        if (e.event !== "message" || e.self) continue;
        const body = parseBody(String(e.body ?? ""));
        if (body && body.run === this.runId) out.push({ receiver: row.nick, body, recvMs: row.at });
      }
    }
    return out;
  }

  async broadcast(gossip: GossipId, from: Node, prefix: string): Promise<boolean> {
    const r = await this.t(from.host).run(S.sendBroadcast(from.host.bin, gossip, from.nick, prefix));
    return r.stdout.includes("SENT");
  }

  async msg(gossip: GossipId, from: Node, to: Node, prefix: string): Promise<boolean> {
    const r = await this.t(from.host).run(S.sendMsg(from.host.bin, gossip, from.nick, to.nick, prefix));
    return r.stdout.includes("SENT");
  }

  async stop(node: Node, signal: "TERM" | "KILL") {
    await this.t(node.host).run(S.stopNode(this.runId, node.nick, signal), 30_000);
    const i = this.nodes.findIndex((n) => n.nick === node.nick);
    if (i >= 0) this.nodes.splice(i, 1);
  }

  // Run `agent-gossip <args>` for a node. Returns the host times around the
  // command (ms, host clock), its exit code, and its output.
  async cmd(node: Node, args: string[], timeoutMs = 120_000) {
    const r = await this.t(node.host).run(S.stampedCmd(node.host.bin, args), timeoutMs);
    const [head, ...rest] = r.stdout.split("\n");
    const m = /^T (\d+) (\d+) (\d+)$/.exec(head ?? "");
    if (!m) throw new Error(`${node.nick}: no stamp in output: ${r.stdout.slice(0, 200)} ${r.stderr.slice(0, 200)}`);
    return { startMs: Number(m[1]), endMs: Number(m[2]), code: Number(m[3]), out: rest.join("\n").trim(), err: r.stderr.trim() };
  }

  // All events of one node since its last poll, with the host time of the poll.
  async pollRaw(gossip: GossipId, node: Node): Promise<{ at: number; events: PollEvent[] }> {
    const [row] = await this.perNodeJson<PollRow>([node], (h, n) => S.pollNode(h.bin, gossip, n.nick));
    return { at: row?.at ?? NaN, events: eventsOf(row?.events) };
  }

  async nodeLeftovers(node: Node): Promise<{ procs: number; files: number; detail: string }> {
    const r = await this.t(node.host).run(S.nodeLeftovers(this.runId, node.nick), 30_000);
    const m = /LEFT procs=(\d+) files=(\d+)/.exec(r.stdout);
    return { procs: Number(m?.[1] ?? -1), files: Number(m?.[2] ?? -1), detail: r.stdout.trim() };
  }

  activePeerCount(s: Snap): number {
    return activePeers(s).length;
  }

  // Run a script on one host, for a scenario that needs a fact the cluster
  // does not wrap (for example the load of the daemons).
  exec(host: Host, script: string, timeoutMs?: number) {
    return this.t(host).run(script, timeoutMs);
  }

  // Keep a short tail of each node stderr. Some hosts have little disk.
  async collectErrors() {
    await Promise.all(
      this.hosts.map(async (h) => {
        const dir = S.runDir(this.runId);
        const r = await this.tc(h)
          .run(`${S.ROOT_OK} || exit 0; for f in ${dir}/*.err; do [ -s "$f" ] && { echo "== $f"; tail -c 600 "$f"; echo; }; done 2>/dev/null; true`, 30_000)
          .catch(() => null);
        if (r?.stdout.trim()) this.results.file(`node-errors-${h.tag}.txt`, r.stdout);
      }),
    );
  }

  // A host the preflight did not reach: keep every folder that is not the run's.
  private foundOf(h: Host): S.Found {
    return this.found.get(h.name) ?? { root: true, base: true };
  }

  // Stop all nodes, remove all files, then check that nothing is left. At the end of the run
  // (`final`), also remove the build and what the run made on the host, so that the host is as the
  // preflight found it. Returns the hosts with leftovers; the run fails if the list is not empty.
  // The final cleanup runs once: a signal and the end of the scenario can both ask for it.
  cleanup(final = true): Promise<string[]> {
    if (!final) return this.cleanupOnce(false);
    this.finalCleanup ??= this.cleanupOnce(true);
    return this.finalCleanup;
  }

  private async cleanupOnce(final: boolean): Promise<string[]> {
    if (final) this.stopBeat();
    const dirty: string[] = [];
    await Promise.all(
      this.hosts.map(async (h) => {
        const found = final ? this.foundOf(h) : null;
        try {
          await this.tc(h).run(S.cleanupRun(this.runId, found), 60_000);
          const r = await this.tc(h).run(S.leftovers(this.runId, found), 30_000);
          const m = /LEFT procs=(\d+) files=(\d+)/.exec(r.stdout);
          const ok = m && m[1] === "0" && m[2] === "0";
          this.results.raw("leftovers", { host: h.name, output: r.stdout.trim() });
          if (!ok) dirty.push(`${h.name}: ${r.stdout.trim().replace(/\n/g, " | ")}`);
        } catch (err) {
          dirty.push(`${h.name}: cleanup failed: ${err}`);
        }
      }),
    );
    this.nodes.length = 0;
    return dirty;
  }

  // Between the cases of a scenario: stop the nodes and remove the run folder. The kept folder stays,
  // with the build and the warden, which guards the host between the cases too.
  reset(): Promise<string[]> {
    return this.cleanup(false);
  }

  private stopBeat() {
    if (this.beat) clearInterval(this.beat);
    this.beat = null;
  }

  async close() {
    this.stopBeat();
    await Promise.all([...this.transports.values()].map((t) => t.close().catch(() => {})));
  }
}

// `KEY value` lines, as the host scripts print them.
function keyValues(stdout: string): Map<string, string> {
  return new Map(stdout.split("\n").filter(Boolean).map((l) => [l.split(" ")[0]!, l.slice(l.indexOf(" ") + 1).trim()] as const));
}

import { deliveryStats, type PollEvent, type Receipt } from "../lib/analysis/analysis.ts";
import { Cluster, type Node } from "../lib/cluster/cluster.ts";
import type { Host } from "../lib/hosts/hosts.ts";
import type { GossipId } from "../lib/ids/ids.ts";
import type { Results } from "../lib/results/results.ts";

export type Args = {
  option: "A" | "B";
  relayUrls: string[];
  lookup: string; // the default lookup of create
  lateWaitSecs: number; // late-joiner: quiet time before the late join
  soakHours: number;
  soakSampleMin: number;
  soakMode: "idle" | "load";
};

export type Ctx = {
  cluster: Cluster;
  results: Results;
  hosts: Host[];
  local: boolean;
  args: Args;
};

// pass: the scenario met its criteria. skipped: it could not run here, and
// `notes` says why. A skip is not a failure.
export type Verdict = { pass: boolean; skipped?: boolean; notes: string[] };

export type Scenario = {
  name: string;
  about: string;
  run(ctx: Ctx): Promise<Verdict>;
};

// The fewest nodes of one round: a churn victim, a sender and a receiver; a late joiner and 2 early
// nodes that form a mesh.
export const MIN_ROUND = 3;

// perHost nodes on each host, times what it takes for a round of MIN_ROUND: 3 per slot on one host
// (--local), 2 on two hosts, 1 on three or more.
export function layout(ctx: Ctx, perHost: number): { host: Host; label: string }[] {
  const each = perHost * Math.ceil(MIN_ROUND / ctx.hosts.length);
  return ctx.hosts.flatMap((h) => Array.from({ length: each }, (_, i) => ({ host: h, label: String(i) })));
}

// Create on the first slot, join the rest, and wait for a full roster.
export async function formGossip(
  ctx: Ctx,
  slots: { host: Host; label: string }[],
  create: { lookup?: string; transport?: string; relayUrl?: string; maxConnections?: number },
  timeoutMs: number,
  expected?: (nodes: Node[]) => (nick: string) => string[],
) {
  const [first, ...rest] = slots;
  const { node, gossip } = await ctx.cluster.create(first!.host, first!.label, {
    lookup: create.lookup ?? ctx.args.lookup,
    transport: create.transport,
    relayUrl: create.relayUrl,
    maxConnections: create.maxConnections,
  });
  const joined = rest.length
    ? await ctx.cluster.join(gossip, rest, { maxConnections: create.maxConnections })
    : [];
  const nodes = [node, ...joined];
  const want = (expected ?? Cluster.allOf)(nodes);
  const f = await ctx.cluster.waitFormed(gossip, nodes, want, timeoutMs);
  ctx.results.raw("formation", { gossip, formed: f.formed, ms: f.ms, snaps: f.snaps });
  return { gossip, nodes, ...f };
}

export type Expect = { receiver: string; sender: string; kind: "bc" | "dm"; seq: number };

// Poll every node until each expected message arrived once, or the timeout.
// Keeps polling 2 more rounds after that, so late duplicates are counted.
// `prior`: receipts read before, by a caller that polls as it sends.
export async function awaitDelivery(ctx: Ctx, gossip: GossipId, nodes: Node[], expected: Expect[], timeoutMs: number, prior: Receipt[] = []) {
  const receipts: Receipt[] = [...prior];
  const t0 = Date.now();
  let extra = 0;
  while (Date.now() - t0 < timeoutMs) {
    receipts.push(...(await ctx.cluster.poll(gossip, nodes)));
    const st = deliveryStats(expected, receipts, (n) => ctx.cluster.offsetOfNick(n));
    if (st.lost === 0 && ++extra > 2) break;
    await Bun.sleep(ctx.cluster.opts.periodMs);
  }
  ctx.results.raw("receipts", { count: receipts.length, receipts });
  return deliveryStats(expected, receipts, (n) => ctx.cluster.offsetOfNick(n));
}

// Stop the nodes of one sub-run so the next one starts clean. Fails loud
// if anything is left, because a leftover changes the next numbers.
export async function resetCluster(ctx: Ctx) {
  const dirty = await ctx.cluster.reset();
  if (dirty.length) throw new Error(`leftovers between cases: ${dirty.join("; ")}`);
}

// poll moves a cursor per node, so a scenario that waits for task events
// keeps every event it reads here and searches this buffer.
export class EventLog {
  private readonly seen = new Map<string, { at: number; e: PollEvent }[]>();
  constructor(private readonly ctx: Ctx, private readonly gossip: GossipId) {}

  async waitFor(node: Node, match: (e: PollEvent) => boolean, timeoutMs: number): Promise<{ at: number; e: PollEvent } | null> {
    const t0 = Date.now();
    for (;;) {
      const hit = (this.seen.get(node.nick) ?? []).find((x) => match(x.e));
      if (hit) return hit;
      if (Date.now() - t0 > timeoutMs) return null;
      const r = await this.ctx.cluster.pollRaw(this.gossip, node);
      const list = this.seen.get(node.nick) ?? [];
      for (const e of r.events) list.push({ at: r.at, e });
      this.seen.set(node.nick, list);
      this.ctx.results.raw("events", { nick: node.nick, at: r.at, events: r.events });
      if (!r.events.length) await Bun.sleep(this.ctx.cluster.opts.periodMs);
    }
  }
}

// Find every string under a key named `url` in a JSON value: the ticket of a
// file part of a task artifact.
export function findUrls(v: unknown): string[] {
  if (Array.isArray(v)) return v.flatMap(findUrls);
  if (v && typeof v === "object") {
    return Object.entries(v).flatMap(([k, x]) => (k === "url" && typeof x === "string" ? [x] : findUrls(x)));
  }
  return [];
}

// The slot of the node that is far from the first one: on another site if
// one exists, else the last slot.
export function farSlot(ctx: Ctx, slots: { host: Host; label: string }[]) {
  const first = slots[0]!;
  return slots.find((s) => s.host.site !== first.host.site) ?? slots[slots.length - 1]!;
}

// Send 1 broadcast from `from` and check that every other node gets it.
export async function deliveryCheck(ctx: Ctx, gossip: GossipId, nodes: Node[], from: Node, seq: number) {
  const { bodyPrefix } = await import("../lib/analysis/analysis.ts");
  await ctx.cluster.broadcast(gossip, from, bodyPrefix(ctx.cluster.runId, from.nick, "bc", seq));
  const expected = nodes.filter((n) => n !== from).map((n) => ({ receiver: n.nick, sender: from.nick, kind: "bc" as const, seq }));
  return awaitDelivery(ctx, gossip, nodes, expected, 45_000);
}

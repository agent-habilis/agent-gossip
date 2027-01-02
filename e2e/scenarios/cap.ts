import { bodyPrefix, fmtS } from "../lib/analysis/analysis.ts";
import { Cluster, type Node } from "../lib/cluster/cluster.ts";
import type { GossipId } from "../lib/ids/ids.ts";
import { runPattern } from "../lib/scripts/scripts.ts";
import { q } from "../lib/shell/shell.ts";
import { awaitDelivery, layout, type Ctx, type Scenario } from "./common.ts";

// Many nodes past --max-connections. Option B: the lowest cap agent-gossip
// takes (8), reached early. Option A: the default cap 16, reached with more nodes.
// Directed msgs to each peer past the cap (reach "gossip"), sent this many
// times per step. The first cap run lost 1 such msg in 45 s (option B,
// 6 nodes, path udp+multihop+relay), so the suite repeats the check.
const DIRECTED_REPEATS = 3;

const PLANS = {
  B: { cap: 8, perHost: [1, 2, 3, 5] },
  A: { cap: 16, perHost: [1, 2, 4, 8, 12] },
} as const;

async function load(ctx: Ctx) {
  const pat = q(runPattern(ctx.cluster.runId));
  return Promise.all(
    ctx.hosts.map(async (h) => {
      const r = await ctx.cluster.exec(
        h,
        // Daemons only: the warden, the supervisors and the commands of the run match the pattern too.
        `ps -Ao rss=,pcpu=,args= | grep -e ${pat} | grep -e '--state-file ' | grep -v -e 'host.ts' -e ' sh -c' -e grep | awk '{r+=$1; c+=$2; n++} END {printf "%d %d %.1f\\n", n, r/1024, c}'`,
      );
      const [n, rssMb, cpu] = r.stdout.trim().split(/\s+/).map(Number);
      return { host: h.tag, daemons: n ?? 0, rssMb: rssMb ?? 0, cpuPct: cpu ?? 0 };
    }),
  );
}

export const cap: Scenario = {
  name: "cap",
  about: "grow the gossip past --max-connections (option A or B) and check roster, cap and delivery",
  async run(ctx) {
    const plan = PLANS[ctx.args.option];
    ctx.results.line(`Option ${ctx.args.option}: --max-connections ${plan.cap}, nodes per host ${plan.perHost.join(", ")}.`);
    ctx.results.line();
    const rows: (string | number)[][] = [];
    let gossip: GossipId | null = null;
    let nodes: Node[] = [];
    let pass = true;
    for (const [step, perHost] of plan.perHost.entries()) {
      const want = layout(ctx, perHost);
      const have = new Set(nodes.map((n) => n.nick));
      const fresh = want.filter((s) => !have.has(ctx.cluster.nick(s.host, s.label)));
      if (!gossip) {
        const [first, ...rest] = fresh;
        const c = await ctx.cluster.create(first!.host, first!.label, { lookup: ctx.args.lookup, maxConnections: plan.cap });
        gossip = c.gossip;
        nodes.push(c.node);
        fresh.splice(0, fresh.length, ...rest);
      }
      if (fresh.length) nodes.push(...(await ctx.cluster.join(gossip, fresh, { maxConnections: plan.cap })));
      const f = await ctx.cluster.waitFormed(gossip, nodes, Cluster.allOf(nodes), 240_000);
      const seen = f.snaps.map((s) => ctx.cluster.activePeerCount(s));
      const used = f.snaps.map((s) => Number(s.topo?.cap?.used ?? -1));
      const over = f.snaps.reduce((a, s) => a + Number(s.topo?.cap?.over_ceiling ?? 0), 0);
      // A daemon that ignored --max-connections runs the default cap, under whose ceiling every count
      // above can look fine.
      const capOff = f.snaps.filter((s) => s.topo?.cap?.max_connections !== plan.cap).length;
      // 1 broadcast from the first node of each host.
      const senders = ctx.local ? nodes.slice(0, 1) : ctx.hosts.map((h) => nodes.find((n) => n.host === h)!).filter(Boolean);
      const expected = [];
      for (const s of senders) {
        await ctx.cluster.broadcast(gossip, s, bodyPrefix(ctx.cluster.runId, s.nick, "bc", step));
        for (const n of nodes) if (n !== s) expected.push({ receiver: n.nick, sender: s.nick, kind: "bc" as const, seq: step });
      }
      // Directed msgs from the first node to each peer it does not reach directly.
      const from = nodes[0]!;
      const fromSnap = f.snaps.find((x) => x.nick === from.nick);
      const indirect = nodes.filter((n) =>
        (fromSnap?.peers?.peers ?? []).some((p) => p.nickname === n.nick && !p.quiet && p.reach !== "direct"),
      );
      for (const to of indirect) {
        for (let k = 0; k < DIRECTED_REPEATS; k++) {
          const seq = step * 100 + k;
          await ctx.cluster.msg(gossip, from, to, bodyPrefix(ctx.cluster.runId, from.nick, "dm", seq));
          expected.push({ receiver: to.nick, sender: from.nick, kind: "dm" as const, seq });
        }
      }
      const st = await awaitDelivery(ctx, gossip, nodes, expected, 45_000);
      const dmWant = expected.filter((e) => e.kind === "dm").length;
      const dmLost = st.lostKeys.filter((k) => k.includes("|dm|")).length;
      const l = await load(ctx);
      ctx.results.raw("cap-step", { step, total: nodes.length, formed: f.formed, ms: f.ms, snaps: f.snaps, delivery: st, load: l });
      rows.push([
        nodes.length, f.formed ? "yes" : "NO", fmtS(f.ms),
        `${Math.min(...seen)}/${Math.max(...seen)} of ${nodes.length - 1}`, Math.max(...used), over,
        `${st.delivered - (dmWant - dmLost)}/${st.expected - dmWant}`,
        dmWant ? `${dmWant - dmLost}/${dmWant} to ${indirect.length} peers` : "n/a (all direct)",
        l.map((x) => (x.daemons ? `${x.host} ${(x.rssMb / x.daemons).toFixed(0)}` : `${x.host} -`)).join(", "),
      ]);
      ctx.results.table(["Nodes", "Formed", "Formation s", "Min/max peers seen", "Max cap used", "Over ceiling", "Broadcast delivered", "Directed past cap", "RSS MB per daemon"], rows);
      // over_ceiling counts the connections past the hard ceiling that agent-gossip allows over the cap
      // (pinned and extra ones): any is a broken cap. A node with no topology answer is unchecked.
      if (!f.formed || st.lost > 0 || over > 0 || used.includes(-1) || capOff > 0) pass = false;
      if (capOff > 0) ctx.results.line(`step ${step + 1}: ${capOff} nodes do not run cap ${plan.cap}`);
      ctx.cluster.log(`step ${step + 1}: ${nodes.length} nodes, formed=${f.formed}, delivered ${st.delivered}/${st.expected}`);
    }
    return { pass, notes: [`${rows.length} steps`] };
  },
};

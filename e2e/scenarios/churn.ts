import { bodyPrefix, fmtS } from "../lib/analysis/analysis.ts";
import { Cluster } from "../lib/cluster/cluster.ts";
import { awaitDelivery, formGossip, layout, resetCluster, type Scenario } from "./common.ts";

// 2 cases, 2 different measures: SIGTERM is a clean leave, SIGKILL is a crash
// that only the heartbeat timeout of the peers can see.
const CASES = [
  { name: "leave", signal: "TERM" as const },
  { name: "crash", signal: "KILL" as const },
];
const ROUNDS = 2;
const DROP_TIMEOUT_MS = 180_000;

export const churn: Scenario = {
  name: "churn",
  about: `stop 1 node and start a new one, ${ROUNDS} rounds, for a leave (SIGTERM) and a crash (SIGKILL)`,
  async run(ctx) {
    const rows: (string | number)[][] = [];
    let pass = true;
    for (const c of CASES) {
      const f = await formGossip(ctx, layout(ctx, 1), {}, 240_000);
      if (!f.formed) {
        rows.push([c.name, "-", "not formed", "-", "-", "-"]);
        pass = false;
        await resetCluster(ctx);
        continue;
      }
      let nodes = [...f.nodes];
      for (let round = 0; round < ROUNDS; round++) {
        const victim = nodes[nodes.length - 1]!;
        const rest = nodes.slice(0, -1);
        await ctx.cluster.stop(victim, c.signal);
        const t0 = Date.now();
        let dropMs = NaN;
        while (Date.now() - t0 < DROP_TIMEOUT_MS) {
          const snaps = await ctx.cluster.snapshot(f.gossip, rest);
          // Every survivor answered: a failed peers call is no answer, not a drop.
          const gone = snaps.length === rest.length && snaps.every((s) => s.peers !== null && !(s.peers.peers ?? []).some((p) => p.nickname === victim.nick && !p.quiet));
          if (gone) {
            dropMs = Date.now() - t0;
            break;
          }
          await Bun.sleep(ctx.cluster.opts.periodMs);
        }
        const sender = rest[0]!;
        await ctx.cluster.broadcast(f.gossip, sender, bodyPrefix(ctx.cluster.runId, sender.nick, "bc", round));
        const expected = rest.filter((n) => n !== sender).map((n) => ({ receiver: n.nick, sender: sender.nick, kind: "bc" as const, seq: round }));
        const st = await awaitDelivery(ctx, f.gossip, rest, expected, 30_000);
        const [fresh] = await ctx.cluster.join(f.gossip, [{ host: victim.host, label: `${c.name[0]}${round}` }]);
        nodes = [...rest, fresh!];
        const back = await ctx.cluster.waitFormed(f.gossip, nodes, Cluster.allOf(nodes), 240_000);
        ctx.results.raw("churn", { case: c.name, round, victim: victim.nick, dropMs, delivery: st, rejoinMs: back.ms, rejoined: back.formed });
        rows.push([c.name, round, Number.isFinite(dropMs) ? fmtS(dropMs) : "timeout", `${st.delivered}/${st.expected}`, back.formed ? "yes" : "NO", fmtS(back.ms)]);
        if (!Number.isFinite(dropMs) || !back.formed || st.lost > 0) pass = false;
      }
      await resetCluster(ctx);
    }
    ctx.results.table(["Case", "Round", "Drop seen s", "Broadcast while down", "Rejoined", "Rejoin s"], rows);
    ctx.results.line(`Resolution: ${ctx.cluster.resolutionMs().toFixed(0)} ms (poll period plus the largest ssh rtt).`);
    ctx.results.line();
    return { pass, notes: [`${rows.length} rounds`] };
  },
};

import { fmtS } from "../lib/analysis/analysis.ts";
import { Cluster } from "../lib/cluster/cluster.ts";
import { deliveryCheck, formGossip, layout, type Scenario } from "./common.ts";

// The creator holds the rendezvous beacon. Kill it (a crash, SIGKILL), then a
// new node joins with the same gossip id and must meet every node left.
export const beaconChurn: Scenario = {
  name: "beacon-churn",
  about: "kill the creator (the beacon holder); a new node joins and must meet all",
  async run(ctx) {
    const f = await formGossip(ctx, layout(ctx, 1), {}, 240_000);
    if (!f.formed) return { pass: false, notes: ["not formed"] };
    const creator = f.nodes[0]!;
    const rest = f.nodes.slice(1);
    await ctx.cluster.stop(creator, "KILL");
    const [fresh] = await ctx.cluster.join(f.gossip, [{ host: creator.host, label: "new" }]);
    const nodes = [...rest, fresh!];
    const back = await ctx.cluster.waitFormed(f.gossip, nodes, Cluster.allOf(nodes), 300_000);
    const st = back.formed ? await deliveryCheck(ctx, f.gossip, nodes, fresh!, 0) : null;
    ctx.results.raw("beacon-churn", { killed: creator.nick, fresh: fresh!.nick, formed: back.formed, ms: back.ms, delivery: st });
    ctx.results.table(["Killed", "New node", "Met all", "Time s", "Broadcast from new node"], [
      [creator.nick, fresh!.nick, back.formed ? "yes" : "NO", fmtS(back.ms), st ? `${st.delivered}/${st.expected}` : "-"],
    ]);
    const pass = back.formed && !!st && st.lost === 0;
    return { pass, notes: [`new node met all: ${back.formed} in ${fmtS(back.ms)} s`] };
  },
};

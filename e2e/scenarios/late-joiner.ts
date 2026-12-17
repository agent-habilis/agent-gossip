import { fmtS } from "../lib/analysis/analysis.ts";
import { Cluster } from "../lib/cluster/cluster.ts";
import { deliveryCheck, farSlot, formGossip, layout, type Scenario } from "./common.ts";

// Form a mesh without the far node, wait, then join the far node. A long
// quiet time can expire the lookup records of the first nodes.
export const lateJoiner: Scenario = {
  name: "late-joiner",
  about: "form a mesh, wait (default 300 s), then join 1 node from the far host; it must meet all",
  async run(ctx) {
    const slots = layout(ctx, 1);
    const far = farSlot(ctx, slots);
    const early = slots.filter((s) => s !== far);
    const f = await formGossip(ctx, early, {}, 240_000);
    if (!f.formed) return { pass: false, notes: ["first nodes not formed"] };
    const waitS = ctx.args.lateWaitSecs;
    ctx.cluster.log(`formed; wait ${waitS} s before the late join`);
    await Bun.sleep(waitS * 1000);
    const [late] = await ctx.cluster.join(f.gossip, [far]);
    const nodes = [...f.nodes, late!];
    const back = await ctx.cluster.waitFormed(f.gossip, nodes, Cluster.allOf(nodes), 300_000);
    const st = back.formed ? await deliveryCheck(ctx, f.gossip, nodes, late!, 0) : null;
    ctx.results.raw("late-joiner", { waitS, late: late!.nick, formed: back.formed, ms: back.ms, delivery: st });
    ctx.results.table(["Wait s", "Late node", "Met all", "Time s", "Broadcast from late node"], [
      [waitS, late!.nick, back.formed ? "yes" : "NO", fmtS(back.ms), st ? `${st.delivered}/${st.expected}` : "-"],
    ]);
    return { pass: back.formed && !!st && st.lost === 0, notes: [`late node met all: ${back.formed} in ${fmtS(back.ms)} s`] };
  },
};

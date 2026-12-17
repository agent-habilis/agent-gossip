import { fmtS } from "../lib/analysis/analysis.ts";
import { formGossip, layout, type Scenario } from "./common.ts";

export const formation: Scenario = {
  name: "formation",
  about: "1 node per host: time from the last ready to a full roster on every node",
  async run(ctx) {
    const slots = layout(ctx, 1);
    const f = await formGossip(ctx, slots, {}, 240_000);
    const res = ctx.cluster.resolutionMs();
    ctx.results.table(["Nodes", "Lookup", "Formed", "Formation s", "Resolution ms"], [
      [slots.length, ctx.args.lookup, f.formed ? "yes" : "NO", fmtS(f.ms), res.toFixed(0)],
    ]);
    return { pass: f.formed, notes: [f.formed ? `formed in ${fmtS(f.ms)} s` : `not formed after ${fmtS(f.ms)} s`] };
  },
};

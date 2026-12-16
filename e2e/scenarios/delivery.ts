import { bodyPrefix, fmtMs, percentile } from "../lib/analysis/analysis.ts";
import { awaitDelivery, formGossip, layout, type Expect, type Scenario } from "./common.ts";

const BROADCASTS = 5;

export const delivery: Scenario = {
  name: "delivery",
  about: `${BROADCASTS} broadcasts per node and 1 msg per ordered pair: loss, duplicates, order, latency`,
  async run(ctx) {
    const f = await formGossip(ctx, layout(ctx, 1), {}, 240_000);
    if (!f.formed) return { pass: false, notes: ["not formed: delivery not measured"] };
    const run = ctx.cluster.runId;
    const expected: Expect[] = [];
    let sendFails = 0;
    await Promise.all(
      f.nodes.map(async (from) => {
        for (let seq = 0; seq < BROADCASTS; seq++) {
          if (!(await ctx.cluster.broadcast(f.gossip, from, bodyPrefix(run, from.nick, "bc", seq)))) sendFails++;
          for (const to of f.nodes) if (to.nick !== from.nick) expected.push({ receiver: to.nick, sender: from.nick, kind: "bc", seq });
        }
        for (const to of f.nodes) {
          if (to.nick === from.nick) continue;
          if (!(await ctx.cluster.msg(f.gossip, from, to, bodyPrefix(run, from.nick, "dm", 0)))) sendFails++;
          expected.push({ receiver: to.nick, sender: from.nick, kind: "dm", seq: 0 });
        }
      }),
    );
    const st = await awaitDelivery(ctx, f.gossip, f.nodes, expected, 60_000);
    const offsets = [...ctx.cluster.facts.values()].map((x) => `${x.host} ${x.offsetMs.toFixed(0)} ms (rtt ${x.rttMs} ms)`).join(", ");
    ctx.results.table(
      ["Expected", "Delivered", "Lost", "Duplicates", "Out of order", "Send fails", "Latency p50 ms", "p95 ms", "max ms"],
      [[st.expected, st.delivered, st.lost, st.dupes, st.outOfOrder, sendFails,
        fmtMs(percentile(st.latencyMs, 50)), fmtMs(percentile(st.latencyMs, 95)), fmtMs(percentile(st.latencyMs, 100))]],
    );
    ctx.results.line(`Latency = receive time on the receiver host minus send time on the sender host, both corrected by the clock offset of the host.`);
    ctx.results.line(`Resolution: the poll period (${ctx.cluster.opts.periodMs} ms) plus the offset error (half the rtt). Offsets: ${offsets}.`);
    ctx.results.line();
    const pass = st.lost === 0 && st.dupes === 0 && sendFails === 0;
    return { pass, notes: [`${st.delivered}/${st.expected} delivered, ${st.dupes} duplicates, ${sendFails} send fails`] };
  },
};

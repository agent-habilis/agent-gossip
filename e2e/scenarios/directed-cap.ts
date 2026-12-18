import { bodyPrefix } from "../lib/analysis/analysis.ts";
import { awaitDelivery, formGossip, layout, type Scenario } from "./common.ts";

// Option B of the cap test: the lowest --max-connections (8), and 2 nodes more
// than that, so that a peer is past the cap. A directed msg to a peer past the
// cap (reach is not "direct") failed 1 of 1 in the first cap run; this case
// counts the passes.
const CAP = 8;
const NODES = CAP + 2;
const SENDS = 20;

export const directedCap: Scenario = {
  name: "directed-cap",
  about: `cap ${CAP}, ${NODES} nodes: ${SENDS} directed msgs to a peer with reach not direct; report the pass count`,
  async run(ctx) {
    // layout(ctx, 1) is the nodes per round over the hosts: 3 on one host, 1 per host on many.
    const perHost = Math.ceil(NODES / layout(ctx, 1).length);
    const slots = layout(ctx, perHost).slice(0, NODES);
    const f = await formGossip(ctx, slots, { maxConnections: CAP }, 240_000);
    if (!f.formed) return { pass: false, notes: ["not formed"] };
    // Find a sender with a peer it does not reach directly. Prefer a far target.
    const far = ctx.hosts.find((h) => h.site !== ctx.hosts[0]!.site);
    let pick: { from: (typeof f.nodes)[number]; to: (typeof f.nodes)[number]; reach: string; path: string } | null = null;
    for (const s of f.snaps) {
      for (const p of s.peers?.peers ?? []) {
        if (p.quiet || p.reach === "direct") continue;
        const from = f.nodes.find((n) => n.nick === s.nick)!;
        const to = f.nodes.find((n) => n.nick === p.nickname);
        if (!to) continue;
        const cand = { from, to, reach: String(p.reach), path: String(p.path) };
        if (!pick || (far && to.host === far && pick.to.host !== far)) pick = cand;
      }
    }
    if (!pick) {
      ctx.results.line(`Every peer is direct on every node: no peer past the cap to test.`);
      return { pass: false, notes: ["no peer past the cap: case not tested"] };
    }
    const expected = [];
    for (let seq = 0; seq < SENDS; seq++) {
      await ctx.cluster.msg(f.gossip, pick.from, pick.to, bodyPrefix(ctx.cluster.runId, pick.from.nick, "dm", seq));
      expected.push({ receiver: pick.to.nick, sender: pick.from.nick, kind: "dm" as const, seq });
    }
    const st = await awaitDelivery(ctx, f.gossip, [pick.to], expected, 60_000);
    ctx.results.table(["From", "To", "Reach", "Path", "Delivered", "Duplicates"], [
      [pick.from.nick, pick.to.nick, pick.reach, pick.path, `${st.delivered}/${SENDS}`, st.dupes],
    ]);
    return { pass: st.delivered === SENDS && st.dupes === 0, notes: [`${st.delivered}/${SENDS} directed msgs past the cap delivered (path ${pick.path})`] };
  },
};

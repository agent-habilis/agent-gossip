import { fmtS } from "../lib/analysis/analysis.ts";
import { formGossip, layout, resetCluster, type Scenario } from "./common.ts";

// A name in the .invalid TLD never resolves (RFC 2606), so this rung is dead.
const DEAD_RUNG = "https://agt-dead-rung.invalid";

export const relayLadder: Scenario = {
  name: "relay-ladder",
  about: "lookup relay with a --relay-url ladder: as given, and with a dead first rung",
  async run(ctx) {
    if (ctx.args.relayUrls.length === 0) {
      return { pass: true, skipped: true, notes: ["no --relay-url given: skipped"] };
    }
    const missing = [...ctx.cluster.facts.values()].filter((f) => !f.relayUrl).map((f) => f.host);
    if (missing.length) {
      return { pass: true, skipped: true, notes: [`create --help has no --relay-url on ${missing.join(", ")}: skipped`] };
    }
    const cases = [
      { name: "as given", ladder: ctx.args.relayUrls },
      { name: "dead first rung", ladder: [DEAD_RUNG, ...ctx.args.relayUrls] },
    ];
    const rows: (string | number)[][] = [];
    let pass = true;
    for (const c of cases) {
      const f = await formGossip(ctx, layout(ctx, 1), { lookup: "relay", relayUrl: c.ladder.join(",") }, 180_000);
      rows.push([c.name, c.ladder.length, f.formed ? "yes" : "NO", fmtS(f.ms)]);
      if (!f.formed) pass = false;
      await resetCluster(ctx);
    }
    ctx.results.table(["Case", "Rungs", "Formed", "Formation s"], rows);
    ctx.results.line("The rung each node homes on is not in the peers or topology output of 0.16.0; raw.jsonl keeps both for a later check.");
    ctx.results.line();
    return { pass, notes: rows.map((r) => `${r[0]}: ${r[2]} in ${r[3]} s`) };
  },
};

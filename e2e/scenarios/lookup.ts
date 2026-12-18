import { fmtS } from "../lib/analysis/analysis.ts";
import type { Node } from "../lib/cluster/cluster.ts";
import { formGossip, layout, resetCluster, type Scenario } from "./common.ts";

// Each lookup alone. mDNS stays on one LAN, so a node expects only the
// nodes of its own site. A DHT timeout is a result, not a failure: the DHT
// can take minutes, and the table shows it.
const CASES = [
  { lookup: "mdns", timeoutMs: 120_000, sameSiteOnly: true, timeoutFails: true },
  { lookup: "dht", timeoutMs: 300_000, sameSiteOnly: false, timeoutFails: false },
  { lookup: "relay", timeoutMs: 120_000, sameSiteOnly: false, timeoutFails: true },
];

export const lookup: Scenario = {
  name: "lookup",
  about: "each lookup alone (mdns, dht, relay), with the expected peers per site",
  async run(ctx) {
    if (ctx.local) return { pass: true, skipped: true, notes: ["lookup needs real hosts: skipped in --local"] };
    const rows: (string | number)[][] = [];
    const notes: string[] = [];
    let pass = true;
    for (const c of CASES) {
      const expected = (nodes: Node[]) => (nick: string) => {
        const me = nodes.find((n) => n.nick === nick)!;
        return nodes.filter((n) => n.nick !== nick && (!c.sameSiteOnly || n.host.site === me.host.site)).map((n) => n.nick);
      };
      const f = await formGossip(ctx, layout(ctx, 1), { lookup: c.lookup }, c.timeoutMs, expected);
      const seen = f.snaps.map((s) => `${s.nick.split("-").slice(-2).join("-")}:${ctx.cluster.activePeerCount(s)}`).join(" ");
      rows.push([c.lookup, c.sameSiteOnly ? "same site" : "all", f.formed ? "yes" : "timeout", fmtS(f.ms), seen]);
      if (!f.formed && c.timeoutFails) {
        pass = false;
        notes.push(`${c.lookup}: expected peers not seen after ${fmtS(f.ms)} s`);
      }
      await resetCluster(ctx);
    }
    ctx.results.table(["Lookup", "Expected peers", "Formed", "Time s", "Peers seen per node"], rows);
    return { pass, notes };
  },
};

import { formGossip, layout, type Scenario } from "./common.ts";

// reach is "direct" or "gossip"; path is udp, webrtc, multihop, relay, or a
// mix such as udp+relay (agent-gossip man, peers). The raw peers and topology
// JSON go to raw.jsonl, so a later reader can classify again.
export const paths: Scenario = {
  name: "paths",
  about: "reach and path for each ordered pair of nodes",
  async run(ctx) {
    const f = await formGossip(ctx, layout(ctx, 1), {}, 240_000);
    const rows: string[][] = [];
    for (const s of f.snaps) {
      for (const n of f.nodes) {
        if (n.nick === s.nick) continue;
        const p = (s.peers?.peers ?? []).find((x) => x.nickname === n.nick);
        rows.push([s.nick, n.nick, p ? String(p.reach ?? "?") : "absent", p ? p.path === null ? "none" : String(p.path ?? "?") : "-", p?.quiet ? "yes" : "no"]);
      }
    }
    ctx.results.table(["From", "To", "Reach", "Path", "Quiet"], rows);
    const absent = rows.filter((r) => r[2] === "absent").length;
    // A pair with no reach or path is a peers answer that does not say what this scenario reports.
    // "none" is the path of a peer reached through the gossip, with no connection of its own, and
    // is normal there; a direct peer always has a known path.
    const unknown = rows.filter((r) => r[2] === "?" || r[3] === "?" || (r[2] === "direct" && r[3] === "none")).length;
    // Every node holds at least one direct link: it joined through one. A node that reports every peer
    // as reached through the gossip has lost the label of that link.
    const noDirect = f.nodes.length > 1 ? f.nodes.filter((n) => !rows.some((r) => r[0] === n.nick && r[2] === "direct")).length : 0;
    return {
      pass: f.formed && absent === 0 && unknown === 0 && noDirect === 0,
      notes: [`${rows.length} pairs, ${absent} absent, ${unknown} without reach or path, ${noDirect} nodes with no direct peer`],
    };
  },
};

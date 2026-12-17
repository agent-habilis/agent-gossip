import type { Node } from "../lib/cluster/cluster.ts";
import { formGossip, layout, resetCluster, type Scenario } from "./common.ts";

// Stop 1 node in 3 ways, and check what it leaves on its host. `leave` with
// --nickname does not find a daemon started with --state-file in 0.16.0; the
// case records that, and then the suite stops the daemon by signal.
const CASES = ["leave", "TERM", "KILL"] as const;
const SETTLE_MS = 5_000;

export const leftovers: Scenario = {
  name: "leftovers",
  about: "stop a node by leave, SIGTERM and SIGKILL; check 0 processes and 0 files after each",
  async run(ctx) {
    const rows: (string | number)[][] = [];
    let pass = true;
    for (const how of CASES) {
      const f = await formGossip(ctx, layout(ctx, 1), {}, 240_000);
      const victim: Node = f.nodes[f.nodes.length - 1]!;
      let note = "";
      if (how === "leave") {
        const r = await ctx.cluster.cmd(victim, ["leave", f.gossip, "--nickname", victim.nick], 60_000);
        note = `leave exit ${r.code}: ${(r.err || r.out).split("\n")[0]?.slice(0, 120) ?? ""}`;
      } else {
        await ctx.cluster.stop(victim, how);
      }
      await Bun.sleep(SETTLE_MS);
      const left = await ctx.cluster.nodeLeftovers(victim);
      ctx.results.raw("node-leftovers", { case: how, nick: victim.nick, note, ...left });
      const clean = left.procs === 0 && left.files === 0;
      if (!clean) pass = false;
      const files = left.detail.split("\n").slice(1).map((l) => l.replace(/^.*\//, "")).join(" ");
      rows.push([how, left.procs, left.files, files || "-", note || "-"]);
      await resetCluster(ctx);
    }
    ctx.results.table(["Stop by", "Processes left", "Files left", "Names", "Note"], rows);
    ctx.results.line(`Checked ${SETTLE_MS / 1000} s after the stop, beside --state-file and in /tmp/agent-gossip-<uid>/<gossip prefix>/.`);
    ctx.results.line();
    return { pass, notes: rows.map((r) => `${r[0]}: ${r[1]} processes, ${r[2]} files`) };
  },
};

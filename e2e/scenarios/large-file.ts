import { fmtS } from "../lib/analysis/analysis.ts";
import type { Node } from "../lib/cluster/cluster.ts";
import { NOW_MS, runDir, sha256, shellPath } from "../lib/scripts/scripts.ts";
import { q } from "../lib/shell/shell.ts";
import { deliveryCheck, EventLog, farSlot, findUrls, formGossip, layout, type Scenario } from "./common.ts";

// A worker on the first host sends a file as a task artifact (a2a artifact
// --file); the far node fetches it. Not an MCP broadcast: an 8 MiB MCP
// send_broadcast wedged the whole mesh in fleet-e2e 2026-08-27. After each
// transfer, a broadcast checks that the mesh still delivers.
const SIZES_MB = [10, 100];

export const largeFile: Scenario = {
  name: "large-file",
  about: `send ${SIZES_MB.join(" MB and ")} MB as a task artifact to the far node: success, throughput, mesh still delivers`,
  async run(ctx) {
    const slots = layout(ctx, 1);
    const f = await formGossip(ctx, slots, {}, 240_000);
    if (!f.formed) return { pass: false, notes: ["not formed"] };
    const worker = f.nodes[0]!;
    const farNick = ctx.cluster.nick(farSlot(ctx, slots).host, farSlot(ctx, slots).label);
    const initiator = f.nodes.find((n) => n.nick === farNick)!;
    const log = new EventLog(ctx, f.gossip);
    const dir = runDir(ctx.cluster.runId);
    const rows: (string | number)[][] = [];
    let pass = true;
    // A status the CLI refuses fails the run: the call once went unchecked, and a CLI change that
    // made it fail stayed hidden.
    const statusErrors: string[] = [];
    const status = async (node: Node, taskId: string, args: string[]) => {
      const r = await ctx.cluster.cmd(node, ["a2a", "status", "--gossip", f.gossip, "--nickname", node.nick, "--task-id", taskId, ...args]);
      if (r.code !== 0) {
        pass = false;
        statusErrors.push(`status ${args[1]} exit ${r.code}: ${r.out.trim().split("\n").pop()}`);
      }
    };
    for (const [i, mb] of SIZES_MB.entries()) {
      const src = `${dir}/blob-${mb}m.bin`;
      const made = await ctx.cluster.exec(worker.host, `head -c ${mb * 1048576} /dev/urandom > ${src} && ${sha256(ctx.cluster.runId, src)}`, 120_000);
      const sha = made.stdout.trim();
      const call = await ctx.cluster.cmd(initiator, ["a2a", "call", "--gossip", f.gossip, "--nickname", initiator.nick,
        "--to", worker.nick, "--method", "SendMessage", "--label", `large-file ${mb} MB`, "--text", `send ${mb} MB`]);
      const taskId = String(JSON.parse(call.out || "{}")?.result?.task?.id ?? "");
      const row = (status: string, extra: (string | number)[] = []) => rows.push([mb, status, ...extra]);
      if (!taskId) {
        row("call failed", ["-", "-", "-"]);
        pass = false;
        continue;
      }
      await log.waitFor(worker, (e) => e.task_id === taskId, 60_000);
      await status(worker, taskId, ["--state", "working", "--text", `sending ${mb} MB`, "--progress", "0"]);
      const sent = await ctx.cluster.cmd(worker, ["a2a", "artifact", "--gossip", f.gossip, "--nickname", worker.nick, "--task-id", taskId, "--file", src], 300_000);
      const art = await log.waitFor(initiator, (e) => e.task_id === taskId && e.kind === "artifact-update", 120_000);
      const url = art ? findUrls(art.e.payload).at(0) : undefined;
      if (!url) {
        row(sent.code === 0 ? "no artifact url" : `artifact exit ${sent.code}`, ["-", "-", "-"]);
        pass = false;
        continue;
      }
      const dst = `${dir}/recv-${mb}m.bin`;
      const r = await ctx.cluster.exec(
        initiator.host,
        [
          `s=$(${NOW_MS})`,
          `${shellPath(initiator.host.bin)} a2a fetch ${q(url)} > ${dst} 2>${dir}/fetch.err; rc=$?`,
          `e=$(${NOW_MS})`,
          `sz=$(wc -c < ${dst} | tr -d ' '); h=$(${sha256(ctx.cluster.runId, dst)}); rm -f ${dst}`,
          `echo "FETCH $s $e $rc $sz $h"`,
        ].join("\n"),
        900_000,
      );
      await ctx.cluster.exec(worker.host, `rm -f ${src}`);
      const m = /FETCH (\d+) (\d+) (\d+) (\d+) (\S*)/.exec(r.stdout);
      const ms = m ? Number(m[2]) - Number(m[1]) : NaN;
      const ok = !!m && m[3] === "0" && Number(m[4]) === mb * 1048576 && m[5] === sha;
      const mbps = ok ? ((mb * 8) / (ms / 1000)).toFixed(1) : "-";
      await status(worker, taskId, ["--state", "completed"]);
      const st = await deliveryCheck(ctx, f.gossip, f.nodes, worker, i);
      ctx.results.raw("large-file", { mb, taskId, fetch: r.stdout.trim(), ok, ms, delivery: st });
      row(ok ? "ok" : `bad (rc ${m?.[3]}, ${m?.[4]} bytes)`, [fmtS(ms), mbps, `${st.delivered}/${st.expected}`]);
      if (!ok || st.lost > 0) pass = false;
    }
    ctx.results.table(["Size MB", "Transfer", "Fetch s", "Mbit/s", "Broadcast after"], rows);
    ctx.results.line(`Worker ${worker.nick}, receiver ${initiator.nick}. Fetch time is on the receiver host clock; the size and SHA-256 must match.`);
    ctx.results.line();
    return { pass, notes: [...rows.map((r) => `${r[0]} MB: ${r[1]}`), ...statusErrors] };
  },
};

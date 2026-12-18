import { fmtMs, taskIdOf, type PollEvent } from "../lib/analysis/analysis.ts";
import type { Node } from "../lib/cluster/cluster.ts";
import { EventLog, farSlot, formGossip, layout, type Scenario } from "./common.ts";

// The full A2A task flow across machines: call, working, artifact, approve,
// completed. Each step is timed from the send on one host to the poll that
// sees it on the other host, with both clocks corrected.
export const taskFlow: Scenario = {
  name: "task-flow",
  about: "a2a call, working, artifact, approve, completed across hosts; every state change arrives, time per step",
  async run(ctx) {
    const slots = layout(ctx, 1);
    const f = await formGossip(ctx, slots, {}, 240_000);
    if (!f.formed) return { pass: false, notes: ["not formed"] };
    const initiator = f.nodes[0]!;
    const workerNick = ctx.cluster.nick(farSlot(ctx, slots).host, farSlot(ctx, slots).label);
    const worker = f.nodes.find((n) => n.nick === workerNick)!;
    const log = new EventLog(ctx, f.gossip);
    const g = ["--gossip", f.gossip];
    const rows: (string | number)[][] = [];
    let pass = true;
    let taskId = "";

    const step = async (name: string, from: Node, args: string[], to: Node, match: (e: PollEvent) => boolean) => {
      const sent = await ctx.cluster.cmd(from, args);
      if (name === "call") taskId = sent.code === 0 ? taskIdOf(sent.out) : "";
      const hit = sent.code === 0 && (name !== "call" || taskId) ? await log.waitFor(to, match, 60_000) : null;
      const ms = hit ? hit.at - ctx.cluster.offsetOfNick(to.nick) - (sent.startMs - ctx.cluster.offsetOfNick(from.nick)) : NaN;
      rows.push([name, `${from.nick} → ${to.nick}`, sent.code === 0 ? "ok" : `exit ${sent.code}`, hit ? "yes" : "NO", fmtMs(ms)]);
      ctx.results.raw("task-step", { name, code: sent.code, out: sent.out.slice(0, 500), err: sent.err.slice(0, 500), seen: !!hit, ms, event: hit?.e ?? null });
      if (!hit) pass = false;
      return !!hit;
    };
    const isTask = (kind: string, state?: string) => (e: PollEvent) =>
      e.event === "task" && e.task_id === taskId && e.kind === kind && (!state || e.state === state);

    const ok =
      (await step("call", initiator, ["a2a", "call", ...g, "--nickname", initiator.nick, "--to", worker.nick,
        "--method", "SendMessage", "--label", "task-flow", "--text", "task-flow check"], worker, isTask("message", "submitted"))) &&
      (await step("working", worker, ["a2a", "status", ...g, "--nickname", worker.nick, "--task-id", taskId, "--state", "working",
        "--text", "task-flow working", "--progress", "50"],
        initiator, isTask("status-update", "working"))) &&
      (await step("artifact", worker, ["a2a", "artifact", ...g, "--nickname", worker.nick, "--task-id", taskId, "--text", "task-flow result"],
        initiator, isTask("artifact-update", "input-required"))) &&
      (await step("approve", initiator, ["a2a", "call", ...g, "--nickname", initiator.nick, "--to", worker.nick,
        "--method", "SendMessage", "--task-id", taskId, "--text", "approved"], worker,
        // The body: the call that opened the task is a message on it too, seen before this send.
        (e) => isTask("message")(e) && e.body === "approved")) &&
      (await step("completed", worker, ["a2a", "status", ...g, "--nickname", worker.nick, "--task-id", taskId, "--state", "completed"],
        initiator, isTask("status-update", "completed")));

    ctx.results.table(["Step", "From → to", "Send", "Seen", "Time ms"], rows);
    ctx.results.line(`Task ${taskId || "-"}. Resolution: the poll period (${ctx.cluster.opts.periodMs} ms) plus the clock offset error.`);
    ctx.results.line();
    return { pass: pass && ok, notes: [`${rows.filter((r) => r[3] === "yes").length}/5 steps seen`] };
  },
};

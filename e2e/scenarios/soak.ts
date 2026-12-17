import { activePeers, bodyPrefix, fmtMs, slope, type PeersAnswer, type Receipt } from "../lib/analysis/analysis.ts";
import { Cluster, type Node } from "../lib/cluster/cluster.ts";
import { runDir, startSampler } from "../lib/scripts/scripts.ts";
import { awaitDelivery, formGossip, layout, type Expect, type Scenario } from "./common.ts";

// A long run for resource use: 4 nodes per host (the 2026-08-02 idle
// overnight layout). Mode idle sends nothing; mode load sends 1 broadcast
// each minute and 1 directed msg each 5 minutes. A sampler on each host
// writes a row per daemon every --sample-min minutes. The runner stays up
// for the whole run; the warden stops everything if the runner goes away.
const PER_HOST = 4;
const RSS_KILL_KB = 2 * 1024 * 1024; // 2 GiB, as in the resident runbook
// Fail line for the RSS slope. The 2026-08-02 baseline (23 h, 0.7.4) saw
// |slope| <= 0.07 MB/h; a shorter run has more noise, so the fail line is wider.
const LEAK_MB_PER_H = 0.5;
const BASELINE = "2026-08-02 idle overnight (0.7.4, 8 nodes, 23 h): |RSS slope| <= 0.07 MB/h, Pi RSS 27-35 MB, mean CPU about 1 %, 0 kills";

type Sample = { ts: number; nick: string; pid: number; cpu: number; rss_kb: number; fd: number; threads: number; peers: PeersAnswer | null };

export const soak: Scenario = {
  name: "soak",
  about: "long run (default 8 h), idle or load: RSS slope, CPU, fd, threads, restarts and lost msgs per node",
  async run(ctx) {
    const { soakHours: hours, soakSampleMin: sampleMin, soakMode: mode } = ctx.args;
    const f = await formGossip(ctx, layout(ctx, PER_HOST), {}, 300_000);
    if (!f.formed) return { pass: false, notes: ["not formed"] };
    const durationMs = hours * 3600_000;
    await Promise.all(
      ctx.hosts.map(async (h) => {
        const r = await ctx.cluster.exec(h, startSampler(ctx.cluster.runId, h.bin, f.gossip, sampleMin * 60, RSS_KILL_KB, hours * 3600 + 3600));
        if (!r.stdout.includes("SAMPLER")) throw new Error(`${h.name}: sampler did not start: ${r.stderr.trim()}`);
      }),
    );
    ctx.cluster.log(`soak ${mode}, ${hours} h, ${f.nodes.length} nodes, sample every ${sampleMin} min`);

    const expected: Expect[] = [];
    // Read as it goes: a daemon keeps the last 1000 events (SURFACED_EVENTS_CAP), presence included,
    // so one read at the end of a long run finds the first msgs gone.
    const receipts: Receipt[] = [];
    let seq = 0;
    const t0 = Date.now();
    let lastReport = t0;
    while (Date.now() - t0 < durationMs) {
      if (mode === "load") {
        const from = f.nodes[seq % f.nodes.length]!;
        await ctx.cluster.broadcast(f.gossip, from, bodyPrefix(ctx.cluster.runId, from.nick, "bc", seq));
        for (const n of f.nodes) if (n !== from) expected.push({ receiver: n.nick, sender: from.nick, kind: "bc", seq });
        if (seq % 5 === 0) {
          const to: Node = f.nodes[(seq + 1) % f.nodes.length]!;
          await ctx.cluster.msg(f.gossip, from, to, bodyPrefix(ctx.cluster.runId, from.nick, "dm", seq));
          expected.push({ receiver: to.nick, sender: from.nick, kind: "dm", seq });
        }
        seq++;
        receipts.push(...(await ctx.cluster.poll(f.gossip, f.nodes)));
      }
      if (Date.now() - lastReport > 3600_000) {
        ctx.cluster.log(`soak: ${((Date.now() - t0) / 3600_000).toFixed(1)} h of ${hours} h`);
        lastReport = Date.now();
      }
      await Bun.sleep(Math.min(60_000, Math.max(0, durationMs - (Date.now() - t0))));
    }
    const st = mode === "load" ? await awaitDelivery(ctx, f.gossip, f.nodes, expected, 120_000, receipts) : null;

    // Each node must still run, and still see every other node, at the end: a daemon that died after
    // 2 flat samples left a history that passed every other check, and an idle mesh that fell apart
    // sends nothing that could be lost. An answer with no peers list (an error object) is no answer.
    const endSnaps = await ctx.cluster.snapshot(f.gossip, f.nodes);
    const want = Cluster.allOf(f.nodes);
    const seesAll = new Set(
      endSnaps
        .filter((s) => Array.isArray(s.peers?.peers))
        .filter((s) => {
          const seen = new Set(activePeers(s).map((p) => p.nickname));
          return want(s.nick).every((n) => seen.has(n));
        })
        .map((s) => s.nick),
    );
    const endMs = Date.now();
    const samples: Sample[] = [];
    const kills: string[] = [];
    for (const h of ctx.hosts) {
      const dir = runDir(ctx.cluster.runId);
      const r = await ctx.cluster.exec(h, `cat ${dir}/samples.jsonl 2>/dev/null; echo ==KILLS; cat ${dir}/kills.log 2>/dev/null; true`, 120_000);
      const [rows = "", k = ""] = r.stdout.split("==KILLS");
      ctx.results.file(`samples-${h.tag}.jsonl`, rows.trim() + "\n");
      for (const l of rows.split("\n")) {
        try {
          if (l.startsWith("{")) samples.push(JSON.parse(l) as Sample);
        } catch {}
      }
      kills.push(...k.split("\n").filter(Boolean).map((x) => `${h.tag} ${x}`));
    }

    const table: (string | number)[][] = [];
    let pass = kills.length === 0;
    const notes: string[] = [];
    // The sampler writes a row per daemon each sampleMin: a node with no row in the last 2 periods (and
    // a minute of slack) was gone, or its sampler was.
    const sampleMs = sampleMin * 60_000;
    for (const n of f.nodes) {
      const mine = samples.filter((s) => s.nick === n.nick).sort((a, b) => a.ts - b.ts);
      const hostNow = endMs + ctx.cluster.offsetOfHost(n.host.name);
      const last = mine.at(-1)?.ts ?? 0;
      if (hostNow - last > 2 * sampleMs + 60_000) {
        pass = false;
        notes.push(`${n.nick}: last sample ${((hostNow - last) / 60_000).toFixed(0)} min before the end`);
      }
      if (!seesAll.has(n.nick)) {
        pass = false;
        notes.push(`${n.nick}: at the end of the run, no answer or not every peer seen`);
      }
      if (mine.length < 2) {
        table.push([n.nick, mine.length, "-", "-", "-", "-", "-", "-"]);
        pass = false;
        continue;
      }
      const mb = mine.map((s) => ({ x: (s.ts - mine[0]!.ts) / 3600_000, y: s.rss_kb / 1024 }));
      const sl = slope(mb);
      const cpu = mine.map((s) => s.cpu);
      const pids = new Set(mine.map((s) => s.pid)).size;
      const peersMin = Math.min(...mine.map((s) => (s.peers?.peers ?? []).filter((p) => !p.quiet && p.nickname !== s.nick).length));
      table.push([
        n.nick, mine.length,
        `${mb[0]!.y.toFixed(1)} → ${mb[mb.length - 1]!.y.toFixed(1)}`, sl.toFixed(3),
        `${(cpu.reduce((a, c) => a + c, 0) / cpu.length).toFixed(2)} / ${Math.max(...cpu).toFixed(2)}`,
        `${mine[0]!.fd} → ${mine[mine.length - 1]!.fd}`, `${mine[0]!.threads} → ${mine[mine.length - 1]!.threads}`,
        `${pids - 1} / ${peersMin}`,
      ]);
      if (Math.abs(sl) > LEAK_MB_PER_H) {
        pass = false;
        notes.push(`${n.nick}: RSS slope ${sl.toFixed(3)} MB/h over ${LEAK_MB_PER_H}`);
      }
      if (pids > 1) {
        pass = false;
        notes.push(`${n.nick}: ${pids - 1} restarts`);
      }
    }
    ctx.results.line(`Mode ${mode}, ${hours} h, ${f.nodes.length} nodes, sample every ${sampleMin} min, RSS kill guard ${RSS_KILL_KB / 1024} MB.`);
    ctx.results.line();
    ctx.results.table(["Node", "Samples", "RSS MB start → end", "Slope MB/h", "CPU % mean / max", "fd", "Threads", "Restarts / min peers"], table);
    if (st) {
      ctx.results.table(["Expected msgs", "Delivered", "Lost", "Duplicates", "Latency"], [
        [st.expected, st.delivered, st.lost, st.dupes, "see raw.jsonl (msgs are read once a minute, so latency is coarse)"],
      ]);
      if (st.lost > 0) pass = false;
      notes.push(`${st.delivered}/${st.expected} msgs delivered`);
    }
    for (const k of kills) ctx.results.line(`- kill: ${k}`);
    ctx.results.line(`Baseline: ${BASELINE}. Fail line: |slope| > ${LEAK_MB_PER_H} MB/h, any restart, any kill${mode === "load" ? ", any lost msg" : ""}.`);
    ctx.results.line(`ps RSS counts shared pages too: judge the slope, not the level. Wall time ${fmtMs(Date.now() - t0)} ms.`);
    ctx.results.line();
    return { pass, notes: notes.length ? notes : [`${f.nodes.length} nodes, ${samples.length} samples`] };
  },
};

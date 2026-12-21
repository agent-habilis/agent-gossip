#!/usr/bin/env bun
// Run end-to-end scenarios for agent-gossip on real hosts, or on this machine.
//
//   bun run.ts <scenario|all|smoke> [--local [--bin PATH]] [--installed] [--repeat N] [--option A|B]
//              [--relay-url URL[,URL...]] [--lookup LIST] [--hosts tag,tag]
//              [--ttl SECS] [--period MS] [--force] [--allow-skew]
//              [--allow-personal NAME[,NAME...]] [--heartbeat-min M]
//              [--late-wait SECS] [--hours H] [--sample-min M] [--mode idle|load]
//   bun run.ts preflight [--local] [--hosts tag,tag]
//   bun run.ts cleanup [--local]      stop every suite run on every host
import path from "node:path";
import { parseArgs } from "node:util";
import { buildAll, controllerPlatform } from "./lib/build/build.ts";
import { Cluster, NodeNotReady, RunStopping, type Binaries } from "./lib/cluster/cluster.ts";
import { checkToolPath, loadHosts, localHost, selectHosts, type HostEntry, type ResolvedHost } from "./lib/hosts/hosts.ts";
import { newRunId } from "./lib/ids/ids.ts";
import { resolveHosts } from "./lib/resolve/resolve.ts";
import { Results } from "./lib/results/results.ts";
import { cleanupAllRuns } from "./lib/scripts/scripts.ts";
import { HostUnreachable, LocalTransport, SshTransport, type Transport } from "./lib/transport/transport.ts";
import { cap } from "./scenarios/cap.ts";
import { churn } from "./scenarios/churn.ts";
import type { Args, Scenario, Verdict } from "./scenarios/common.ts";
import { delivery } from "./scenarios/delivery.ts";
import { formation } from "./scenarios/formation.ts";
import { lookup } from "./scenarios/lookup.ts";
import { paths } from "./scenarios/paths.ts";
import { leftovers } from "./scenarios/leftovers.ts";
import { beaconChurn } from "./scenarios/beacon-churn.ts";
import { lateJoiner } from "./scenarios/late-joiner.ts";
import { directedCap } from "./scenarios/directed-cap.ts";
import { largeFile } from "./scenarios/large-file.ts";
import { taskFlow } from "./scenarios/task-flow.ts";
import { soak } from "./scenarios/soak.ts";
import { relayLadder } from "./scenarios/relay-ladder.ts";
import { tmpCleaner } from "./scenarios/tmp-cleaner.ts";

const CORE: Scenario[] = [formation, lookup, paths, delivery, relayLadder, churn, cap];
const EXTRA: Scenario[] = [leftovers, beaconChurn, lateJoiner, directedCap, largeFile, taskFlow, tmpCleaner];
// `smoke` is what CI runs with --local on every change to the app or the suite:
// short, and no lookup but loopback. tmp-cleaner takes about 2.5 min, most of
// it 2 waits past the age limit of its cleaner.
const SMOKE: Scenario[] = [formation, delivery, largeFile, tmpCleaner];
// `all` runs CORE and EXTRA. soak runs only when named: it takes hours.
const SCENARIOS: Scenario[] = [...CORE, ...EXTRA, soak];
const ROOT = import.meta.dir;

const { values: opt, positionals } = parseArgs({
  args: Bun.argv.slice(2),
  allowPositionals: true,
  options: {
    local: { type: "boolean", default: false },
    repeat: { type: "string", default: "1" },
    option: { type: "string", default: "B" },
    "relay-url": { type: "string", default: "" },
    lookup: { type: "string" },
    hosts: { type: "string" },
    "allow-personal": { type: "string", default: "" },
    ttl: { type: "string", default: "1800" },
    "heartbeat-min": { type: "string", default: "5" },
    "late-wait": { type: "string", default: "300" },
    hours: { type: "string", default: "8" },
    "sample-min": { type: "string", default: "10" },
    mode: { type: "string", default: "idle" },
    period: { type: "string", default: "1000" },
    force: { type: "boolean", default: false },
    "allow-skew": { type: "boolean", default: false },
    bin: { type: "string" },
    installed: { type: "boolean", default: false },
  },
});

function usage(): never {
  console.error(`usage: bun run.ts <${SCENARIOS.map((s) => s.name).join("|")}|all|smoke|preflight|cleanup> [options]`);
  for (const s of SCENARIOS) console.error(`  ${s.name.padEnd(13)} ${s.about}`);
  process.exit(64);
}

function pickHosts(): HostEntry[] {
  if (opt.bin !== undefined && !opt.local) throw new Error("--bin is for --local only: the run builds for the platform of each host");
  if (opt.bin !== undefined && opt.installed) throw new Error("--bin and --installed: pass one");
  if (opt.local) return [localHost(undefined)];
  const allowPersonal = opt["allow-personal"] ? opt["allow-personal"].split(",") : [];
  // Only an absent --hosts means the default set: an empty one (an empty shell variable) must not
  // widen a run or a cleanup to every host.
  if (opt.hosts !== undefined && opt.hosts.split(",").some((h) => h.trim() === "")) {
    throw new Error(`--hosts names an empty host: ${JSON.stringify(opt.hosts)}`);
  }
  return selectHosts(loadHosts(ROOT), opt.hosts !== undefined ? opt.hosts.split(",") : null, allowPersonal);
}

const RELAY_URL = /^https?:\/\/[A-Za-z0-9.:/-]+$/;

function scenarioArgs(): Args {
  const option = opt.option === "A" ? "A" : opt.option === "B" ? "B" : usage();
  const relayUrls = opt["relay-url"] ? opt["relay-url"].split(",") : [];
  for (const u of relayUrls) if (!RELAY_URL.test(u)) throw new Error(`bad relay url ${u}`);
  // A zero interval would make the sampler scan the processes with no pause.
  const positive = (flag: string, text: string | undefined) => {
    const value = Number(text);
    if (!Number.isFinite(value) || value <= 0) throw new Error(`${flag} must be a positive number, not ${text}`);
    return value;
  };
  // loopback keeps a --local run off the network.
  const lookup = opt.lookup ?? (opt.local ? "loopback" : "mdns,dht,relay");
  if (!/^[a-z,]+$/.test(lookup)) throw new Error(`bad --lookup ${lookup}`);
  const soakMode = opt.mode === "load" ? "load" : opt.mode === "idle" ? "idle" : usage();
  return {
    option, relayUrls, lookup, soakMode,
    lateWaitSecs: Number(opt["late-wait"]),
    soakHours: Number(opt.hours),
    soakSampleMin: positive("--sample-min", opt["sample-min"]),
  };
}

let active: Cluster | null = null;
let stopping = false;
// Every ssh transport the controller opened. A signal ends the process before their `finally`, and a
// master connection would stay up on this machine after it.
const transports = new Set<Transport>();
function track<T extends Transport>(t: T): T {
  transports.add(t);
  return t;
}

async function onSignal(sig: string) {
  if (stopping) return;
  stopping = true;
  console.error(`\n${sig}: cleanup, then exit`);
  if (active) {
    await active.shutdown();
    const dirty = await active.cleanup();
    if (dirty.length) console.error(`LEFTOVERS: ${dirty.join("; ")}`);
    await active.close();
  }
  await Promise.all([...transports].map((t) => t.close().catch(() => {})));
  process.exit(130);
}
process.on("SIGINT", () => void onSignal("SIGINT"));
process.on("SIGTERM", () => void onSignal("SIGTERM"));

type Outcome = { scenario: string; verdict: Verdict | null; error: string | null; leftovers: string[]; dir: string };

// The agent-gossip that the run tests. By default the tree, built once for each platform among the
// hosts. --bin gives the build for --local (CI passes the one it built). --installed tests what each
// host has.
async function binaries(hosts: ResolvedHost[]): Promise<Binaries> {
  if (opt.installed) return { kind: "installed" };
  if (opt.bin !== undefined) return { kind: "built", byPlatform: new Map([[controllerPlatform(), checkToolPath(path.resolve(opt.bin), "--bin")]]) };
  return { kind: "built", byPlatform: await buildAll(hosts.map((h) => h.platform), path.join(ROOT, ".."), opt.local) };
}

async function runOne(s: Scenario, hosts: ResolvedHost[], args: Args, bins: Binaries): Promise<Outcome> {
  const runId = newRunId();
  const results = new Results(ROOT, s.name);
  const cluster = new Cluster(runId, hosts, results, {
    local: opt.local,
    // A soak runs for hours: its nodes need a longer life limit than the default.
    ttlSecs: s.name === "soak" ? Math.max(Number(opt.ttl), args.soakHours * 3600 + 3600) : Number(opt.ttl),
    heartbeatStaleSecs: heartbeatStaleSecs(),
    periodMs: Number(opt.period),
    force: opt.force,
    allowSkew: opt["allow-skew"],
  }, bins);
  active = cluster;
  results.line(`# ${s.name}`);
  results.line();
  results.line(`${s.about}.`);
  results.line();
  cluster.log(`${s.name}: run ${runId}, hosts ${hosts.map((h) => h.name).join(", ")}`);
  let verdict: Verdict | null = null;
  let error: string | null = null;
  let leftovers: string[] = [];
  try {
    await cluster.preflight();
    results.table(
      ["Host", "Platform", "Version", "Bun", "Clock offset ms", "RTT ms", "/tmp disk"],
      [...cluster.facts.values()].map((f) => [f.host, f.platform, f.version, f.bun, f.offsetMs.toFixed(0), f.rttMs, f.disk]),
    );
    results.line(`Run ${runId}. Lookup ${args.lookup}. Poll period ${cluster.opts.periodMs} ms. Node life limit ${cluster.opts.ttlSecs} s.`);
    results.line();
    verdict = await s.run({ cluster, results, hosts: cluster.hosts, local: opt.local, args });
  } catch (err) {
    error =
      err instanceof HostUnreachable ? `host unreachable: ${err.message}`
      : err instanceof NodeNotReady ? `node not ready: ${err.message}`
      : err instanceof RunStopping ? `stopped: ${err.message}`
      : String(err instanceof Error ? (err.stack ?? err.message) : err);
  } finally {
    try {
      // A stopping run skips it: the signal's cleanup is removing those files meanwhile.
      if (!cluster.isStopping) await cluster.collectErrors();
    } catch (err) {
      error ??= `collecting node errors failed: ${err}`;
    } finally {
      try {
        leftovers = await cluster.cleanup();
      } finally {
        await cluster.close();
        active = null;
      }
    }
  }
  const status = error ? "ERROR" : leftovers.length ? "FAIL (leftovers)" : verdict!.skipped ? "SKIP" : verdict!.pass ? "PASS" : "FAIL";
  results.line(`## Verdict: ${status}`);
  results.line();
  for (const n of verdict?.notes ?? []) results.line(`- ${n}`);
  if (error) results.line(`- error: ${error}`);
  for (const l of leftovers) results.line(`- leftover: ${l}`);
  results.raw("verdict", { status, verdict, error, leftovers });
  cluster.log(`${s.name}: ${status} · ${results.dir}`);
  if (error) console.error(error);
  return { scenario: s.name, verdict, error, leftovers, dir: results.dir };
}

async function cleanupCommand(hosts: HostEntry[]) {
  const runId = newRunId();
  const rows = await Promise.all(
    hosts.map(async (h) => {
      const t = track(opt.local ? new LocalTransport(h) : new SshTransport(h, runId));
      try {
        const r = await t.run(cleanupAllRuns(), 60_000);
        return `${h.name}: ${r.stdout.trim()}`;
      } catch (err) {
        return `${h.name}: ${err}`;
      } finally {
        await t.close();
      }
    }),
  );
  console.log(rows.join("\n"));
}

// Exit 2 when a host is left dirty, as for a scenario run.
async function preflightCommand(hosts: ResolvedHost[], bins: Binaries): Promise<number> {
  const results = new Results(ROOT, "preflight");
  const cluster = new Cluster(newRunId(), hosts, results, {
    local: opt.local, ttlSecs: 60, heartbeatStaleSecs: 120, periodMs: 1000, force: opt.force, allowSkew: opt["allow-skew"],
  }, bins);
  // As in runOne: a Ctrl-C after the wardens start must still clean up.
  active = cluster;
  let dirty: string[] = [];
  try {
    await cluster.preflight();
    for (const f of cluster.facts.values()) console.log(JSON.stringify(f));
  } finally {
    dirty = await cluster.cleanup();
    if (dirty.length) console.error(`LEFTOVERS: ${dirty.join("; ")}`);
    await cluster.close();
    active = null;
  }
  return dirty.length ? 2 : 0;
}

// The controller touches the heartbeat every 60 s and the warden checks it every 30 s, so a stale
// time under 2 min lets the warden clean up a run whose controller is fine.
function heartbeatStaleSecs(): number {
  const minutes = Number(opt["heartbeat-min"]);
  if (!Number.isInteger(minutes) || minutes < 2) {
    throw new Error(`--heartbeat-min must be a whole number of minutes, 2 or more, not ${opt["heartbeat-min"]}`);
  }
  return minutes * 60;
}

async function main(): Promise<number> {
  const what = positionals[0] ?? usage();
  const entries = pickHosts();
  heartbeatStaleSecs();
  if (what === "cleanup") {
    await cleanupCommand(entries);
    return 0;
  }
  const hosts = await resolveHosts(entries, (h) => track(opt.local ? new LocalTransport(h) : new SshTransport(h, newRunId())), opt.installed);
  if (what === "preflight") {
    return preflightCommand(hosts, await binaries(hosts));
  }
  const list = what === "all" ? [...CORE, ...EXTRA] : what === "smoke" ? SMOKE : SCENARIOS.filter((s) => s.name === what);
  if (list.length === 0) usage();
  const args = scenarioArgs();
  const repeat = Math.max(1, Number(opt.repeat) || 1);
  const bins = await binaries(hosts);
  const outcomes: Outcome[] = [];
  for (const s of list) {
    for (let i = 0; i < repeat; i++) {
      if (stopping) break;
      outcomes.push(await runOne(s, hosts, args, bins));
    }
  }
  console.log("\nscenario       status");
  for (const o of outcomes) {
    const status = o.error ? "ERROR" : o.leftovers.length ? "FAIL (leftovers)" : o.verdict!.skipped ? "SKIP" : o.verdict!.pass ? "PASS" : "FAIL";
    console.log(`${o.scenario.padEnd(14)} ${status.padEnd(17)} ${o.dir}`);
  }
  if (outcomes.some((o) => o.error || o.leftovers.length)) return 2;
  return outcomes.every((o) => o.verdict!.pass) ? 0 : 1;
}

// A setup error (no hosts.json, a host with no bun) is one line, not a stack. Exit 2, as for a run
// with an error.
process.exit(
  await main().catch((err: unknown) => {
    console.error(`error: ${err instanceof Error ? err.message : String(err)}`);
    return 2;
  }),
);

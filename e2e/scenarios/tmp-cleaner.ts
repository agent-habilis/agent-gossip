import { mkdirSync } from "node:fs";
import path from "node:path";
import { binFile, runDir } from "../lib/scripts/scripts.ts";
import type { Scenario } from "./common.ts";

// The /tmp cleaner of the host, with 60 s in place of its age limit. macOS runs
// /usr/libexec/tmp_cleaner each day with a limit of 3 days; systemd-tmpfiles on
// Linux has its own limit. A daemon that sleeps (a laptop lid) or that keeps a
// file unread longer than the limit loses that file, and then `session` lists
// nothing and a second `join` starts a twin (issue #126).
//
// The scenario runs on this machine only, in a runtime folder of its own
// (AGENT_GOSSIP_RUNTIME_DIR), so that the cleaner never sees another daemon.
// It does not test the hourly walk of the chunk store: 60 s is too short for
// it.
const AGE_SECS = 60;
// The daemon keeps its files fresh once per tick: 10 s.
const REFRESH_MS = 10_000;
const WAIT_MS = (AGE_SECS + 10) * 1000;
const MSG_TIMEOUT_MS = 30_000;
const TWIN_TIMEOUT_MS = 20_000;
const ANCHOR_SECS = 900;

type Run = { code: number | null; out: string; err: string };
type Member = { anchor: Bun.Subprocess; stateFile: string; nick: string; pubkey: string; gossip: string };
type Check = { name: string; pass: boolean; detail: string };

// The cleaner's own rule: a file goes when its access, change and status times
// are all older than the limit; an empty folder goes when its time is.
// GNU find has no seconds unit, so on Linux the limit is whole minutes.
function cleanerArgs(): string[][] {
  const old = process.platform === "darwin"
    ? (flag: string) => [`-${flag}time`, `+${AGE_SECS}s`]
    : (flag: string) => [`-${flag}min`, `+${AGE_SECS / 60}`];
  return [
    [".", "-type", "f", ...old("a"), ...old("m"), ...old("c"), "-print", "-delete"],
    [".", "!", "-name", ".", "-type", "d", "-empty", ...old("m"), "-print", "-delete"],
  ];
}

// The paths the cleaner deleted, files first, then folders.
async function clean(base: string): Promise<string[]> {
  const gone: string[] = [];
  for (const args of cleanerArgs()) {
    const r = await run("find", args, base, {});
    gone.push(...r.out.split("\n").filter(Boolean));
  }
  return gone;
}

async function run(cmd: string, args: string[], cwd: string, env: Record<string, string>, timeoutMs = 60_000): Promise<Run> {
  const p = Bun.spawn([cmd, ...args], { cwd, env: { ...process.env, ...env }, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const timer = setTimeout(() => p.kill("SIGKILL"), timeoutMs);
  const [out, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
  clearTimeout(timer);
  return { code, out: out.trim(), err: err.trim() };
}

function firstLine(text: string): string {
  return (text.split("\n").find((l) => l.trim()) ?? "").slice(0, 200);
}

export const tmpCleaner: Scenario = {
  name: "tmp-cleaner",
  about: `2 members, ${WAIT_MS / 1000} s idle, then the /tmp cleaner rule with ${AGE_SECS} s; then the same with member 1 stopped (SIGSTOP), as in a sleep`,
  async run(ctx) {
    if (!ctx.local) return { pass: true, skipped: true, notes: ["runs with --local only: it cleans a runtime folder on this machine"] };
    const uid = String(process.getuid!());
    const expand = (shellPath: string) => shellPath.replace("$(id -u)", uid);
    const bin = expand(binFile(ctx.cluster.runId));
    // Inside the run folder: the cleanup of the run removes it, and every daemon's command line
    // holds the run's binary path, so the cleanup finds them too.
    const base = path.join(expand(runDir(ctx.cluster.runId)), "rt");
    mkdirSync(base, { recursive: true, mode: 0o700 });
    const env = { AGENT_GOSSIP_RUNTIME_DIR: base };
    const ag = (args: string[], timeoutMs?: number) => run(bin, args, base, env, timeoutMs);
    const json = (r: Run, what: string) => {
      try {
        return JSON.parse(r.out.split("\n").at(-1) ?? "") as Record<string, unknown>;
      } catch {
        throw new Error(`${what} printed no JSON (exit ${r.code}): ${firstLine(r.err || r.out)}`);
      }
    };
    const checks: Check[] = [];
    const check = (name: string, pass: boolean, detail: string) => {
      checks.push({ name, pass, detail });
      ctx.cluster.log(`${pass ? "ok  " : "FAIL"} ${name}: ${detail}`);
    };
    const members: Member[] = [];

    // As the skill starts a member: the session file of the agent (here a sleep) is the state file.
    async function start(verb: string[]): Promise<Member> {
      const anchor = Bun.spawn(["sleep", String(ANCHOR_SECS)], { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
      const named = await ag(["session-file", "--session-pid", String(anchor.pid)]);
      if (named.code !== 0) throw new Error(`session-file: ${firstLine(named.err)}`);
      const stateFile = named.out;
      mkdirSync(path.dirname(stateFile), { recursive: true, mode: 0o700 });
      const launched = await ag([...verb, "--owner-pid", String(anchor.pid), "--state-file", stateFile]);
      if (launched.code !== 0) throw new Error(`${verb[0]}: ${firstLine(launched.err)}`);
      const ready = json(await ag(["ready", "--state-file", stateFile]), "ready");
      const member = { anchor, stateFile, nick: String(ready.nickname), pubkey: String(ready.pubkey), gossip: String(ready.gossip) };
      members.push(member);
      return member;
    }
    const session = async (m: Member) => json(await ag(["session", "--session-pid", String(m.anchor.pid)]), "session");
    const listed = (report: Record<string, unknown>) => (report.sessions as { nickname?: string; pid?: number; pubkey?: string }[] | undefined) ?? [];

    try {
      const first = await start(["create", "--name", "cleaner", "--lookup", "loopback"]);
      const second = await start(["join", first.gossip]);
      const daemonPid = listed(await session(first))[0]?.pid;
      if (!daemonPid) throw new Error("session does not list member 1 before the cleaner");
      ctx.cluster.log(`members ${first.nick} and ${second.nick}; idle ${WAIT_MS / 1000} s`);

      // Case 1: both daemons run and idle past the age limit.
      await Bun.sleep(WAIT_MS);
      const gone = await clean(base);
      ctx.results.raw("cleaner", { case: "idle", gone });
      // The chunk store is out of scope (see the top of the file): its empty folders go, and the raw
      // record keeps them.
      const files = gone.filter((f) => !f.endsWith(".chunks") && !f.includes(".chunks/"));
      check("idle: no file of a live daemon deleted", files.length === 0, files.join(" ") || "none");
      for (const m of [first, second]) {
        const report = await session(m);
        const names = listed(report).map((s) => s.nickname);
        check(`idle: session lists ${m.nick}`, names.includes(m.nick), JSON.stringify(report).slice(0, 200));
      }
      const text = `cleaner-${ctx.cluster.runId}`;
      const sent = await ag(["a2a", "msg", "--gossip", first.gossip, "--nickname", first.nick, "--to", second.nick, "--text", text]);
      let arrived = false;
      const t0 = Date.now();
      while (sent.code === 0 && !arrived && Date.now() - t0 < MSG_TIMEOUT_MS) {
        const polled = await ag(["poll", "--gossip", first.gossip, "--nickname", second.nick]);
        arrived = polled.out.includes(text);
        if (!arrived) await Bun.sleep(ctx.cluster.opts.periodMs);
      }
      check("idle: a msg arrives", arrived, sent.code === 0 ? `${Date.now() - t0} ms` : `send failed: ${firstLine(sent.err)}`);
      const twin = await ag(["join", "--nickname", first.nick, first.gossip], TWIN_TIMEOUT_MS);
      const refused = twin.code !== 0 && twin.code !== null && twin.err.includes(`another daemon already runs as ${first.nick} on mesh`);
      const why = twin.err.split("\n").find((l) => l.includes("already runs")) ?? firstLine(twin.err || twin.out);
      check("idle: a join with the same nickname is refused", refused, `exit ${twin.code}: ${why.slice(0, 200)}`);

      // Case 2: member 1 sleeps past the age limit, as a laptop with its lid shut.
      process.kill(daemonPid, "SIGSTOP");
      try {
        await Bun.sleep(WAIT_MS);
        ctx.results.raw("cleaner", { case: "sleep", gone: await clean(base) });
      } finally {
        process.kill(daemonPid, "SIGCONT");
      }
      const wake = Date.now();
      const prefix = path.basename(first.stateFile, ".json");
      const needed = [
        path.join("locks", `${first.gossip.slice(0, 16)}-${first.nick}.lock`),
        path.join(path.dirname(path.relative(base, first.stateFile)), `${prefix}.key`),
        path.join(path.dirname(path.relative(base, first.stateFile)), `${prefix}.run`),
      ];
      let missing = needed;
      while (Date.now() - wake < REFRESH_MS + ctx.cluster.opts.periodMs) {
        missing = (await Promise.all(needed.map(async (f) => ((await Bun.file(path.join(base, f)).exists()) ? null : f)))).filter((f) => f !== null);
        if (missing.length === 0) break;
        await Bun.sleep(500);
      }
      check(`sleep: lock, key and run files back within ${REFRESH_MS / 1000} s`, missing.length === 0, missing.length ? `missing ${missing.join(" ")}` : `${Date.now() - wake} ms`);
      const after = listed(await session(first))[0]?.pubkey;
      check("sleep: the pubkey of member 1 is the same", after === first.pubkey, `${first.pubkey.slice(0, 12)} → ${after?.slice(0, 12)}`);
    } finally {
      // The daemons stop with their owner.
      for (const m of members) m.anchor.kill("SIGKILL");
    }

    ctx.results.table(["Check", "Result", "Detail"], checks.map((c) => [c.name, c.pass ? "ok" : "FAIL", c.detail]));
    ctx.results.line(`Cleaner rule: ${cleanerArgs().map((a) => `find ${a.join(" ")}`).join(" ; ")}. The hourly walk of the chunk store is not tested: ${AGE_SECS} s is too short for it.`);
    ctx.results.line();
    return { pass: checks.every((c) => c.pass), notes: checks.filter((c) => !c.pass).map((c) => `${c.name}: ${c.detail}`) };
  },
};

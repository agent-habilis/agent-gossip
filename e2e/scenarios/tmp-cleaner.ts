import { existsSync, mkdirSync, symlinkSync } from "node:fs";
import path from "node:path";
import { eventsOf, taskIdOf, type PollEvent } from "../lib/analysis/analysis.ts";
import { binFile, runDir } from "../lib/scripts/scripts.ts";
import { findUrls, type Scenario } from "./common.ts";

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
// The daemon keeps its files fresh once per tick: 10 s. It writes the state file each 10 s too; the
// check gives it half a tick more.
const REFRESH_MS = 10_000;
const STATE_FILE_MS = 15_000;
const EVENT_TIMEOUT_MS = 60_000;
const BLOB_BYTES = 1 << 20;
const WAIT_MS = (AGE_SECS + 10) * 1000;
const MSG_TIMEOUT_MS = 30_000;
const TWIN_TIMEOUT_MS = 20_000;
const ANCHOR_SECS = 900;
// The watch after SIGCONT looks for the files each 500 ms, so a file can be seen up to 1 step late.
const WATCH_STEP_MS = 500;

type Run = { code: number | null; out: string; err: string };
type Member = { anchor: Bun.Subprocess; stateFile: string; nick: string; pubkey: string; gossip: string };
type Check = { name: string; pass: boolean; detail: string };
type SessionEntry = { nickname?: string; pid?: number; pubkey?: string; gossip?: string; member?: string };

// The cleaner's own rule: a file goes when its access, change and status times
// are all older than the limit; an empty folder goes when its time is. The
// macOS cleaner deletes regular files only (find -type f). This copy deletes
// sockets and links too, so the scenario sees a daemon bind its control socket
// again after another cleaner deletes it.
// GNU find has no seconds unit, so on Linux the limit is whole minutes.
function cleanerArgs(): string[][] {
  const old = process.platform === "darwin"
    ? (flag: string) => [`-${flag}time`, `+${AGE_SECS}s`]
    : (flag: string) => [`-${flag}min`, `+${AGE_SECS / 60}`];
  return [
    [".", "!", "-type", "d", ...old("a"), ...old("m"), ...old("c"), "-print", "-delete"],
    [".", "!", "-name", ".", "-type", "d", "-empty", ...old("m"), "-print", "-delete"],
  ];
}

// The paths the cleaner deleted, files first, then folders.
export async function clean(base: string): Promise<string[]> {
  const gone: string[] = [];
  for (const args of cleanerArgs()) {
    const r = await run("find", args, base, {});
    // A find that fails can print nothing, and an empty list would read as "nothing deleted".
    if (r.code !== 0) throw new Error(`find ${args.join(" ")} exit ${r.code}: ${firstLine(r.err)}`);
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

// Whether each named file was back within `limitMs` of the wake, with 1 watch step for the delay of the
// watch. The poll period of the run is not part of the limit: it must not widen what the check enforces.
export function restoredWithin(back: Map<string, number>, names: string[], limitMs: number): { pass: boolean; detail: string } {
  const late = names.filter((n) => !((back.get(n) ?? Infinity) <= limitMs + WATCH_STEP_MS));
  const times = names.map((n) => `${n} ${back.has(n) ? `${back.get(n)} ms` : "missing"}`).join(", ");
  return { pass: late.length === 0, detail: times };
}

// A measure only, so a host with no lsof skips it and the checks still run.
async function deletedLogHeld(pid: number, cwd: string): Promise<string> {
  const lsof = Bun.which("lsof");
  if (!lsof) return "skipped: lsof is not in PATH";
  const open = await run(lsof, ["+L1", "-a", "-p", String(pid)], cwd, {});
  const held = open.out.split("\n").filter((l) => l.includes(".tracing.log"));
  return held.length ? `yes: ${held.join(" | ").replace(/\s+/g, " ").slice(0, 200)}` : `no (lsof exit ${open.code})`;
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
    // The anchors run `sleep` through a link in the run folder, so that their command line holds the run's
    // path: a SIGTERM to the runner cleans the run before this scenario reaches its `finally`, and the
    // cleanup finds the processes of the run by that path.
    const sleepBin = path.join(path.dirname(base), "sleep");
    symlinkSync(Bun.which("sleep") ?? "/bin/sleep", sleepBin);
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
    // Each anchor is kept from its spawn on, so that a start that fails still has its anchor killed.
    const anchors: Bun.Subprocess[] = [];

    // As the skill starts a member: the session file of the agent (here a sleep) is the state file.
    async function start(verb: string[]): Promise<Member> {
      const anchor = Bun.spawn([sleepBin, String(ANCHOR_SECS)], { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
      anchors.push(anchor);
      const named = await ag(["session-file", "--session-pid", String(anchor.pid)]);
      if (named.code !== 0) throw new Error(`session-file: ${firstLine(named.err)}`);
      const stateFile = named.out;
      mkdirSync(path.dirname(stateFile), { recursive: true, mode: 0o700 });
      const launched = await ag([...verb, "--owner-pid", String(anchor.pid), "--state-file", stateFile]);
      if (launched.code !== 0) throw new Error(`${verb[0]}: ${firstLine(launched.err)}`);
      const ready = json(await ag(["ready", "--state-file", stateFile]), "ready");
      return { anchor, stateFile, nick: String(ready.nickname), pubkey: String(ready.pubkey), gossip: String(ready.gossip) };
    }
    const session = async (m: Member) => json(await ag(["session", "--session-pid", String(m.anchor.pid)]), "session");
    const listed = (report: Record<string, unknown>) => (report.sessions as SessionEntry[] | undefined) ?? [];
    const measures: { name: string; value: string }[] = [];
    const measure = (name: string, value: string) => {
      measures.push({ name, value });
      ctx.cluster.log(`measure ${name}: ${value}`);
    };

    // poll moves a cursor per member, so every event read here stays in this buffer.
    const seen = new Map<string, PollEvent[]>();
    async function waitEvent(m: Member, match: (e: PollEvent) => boolean): Promise<PollEvent | null> {
      const t0 = Date.now();
      for (;;) {
        const hit = (seen.get(m.nick) ?? []).find(match);
        if (hit) return hit;
        if (Date.now() - t0 > EVENT_TIMEOUT_MS) return null;
        const r = await ag(["poll", "--gossip", m.gossip, "--nickname", m.nick]);
        let fresh: PollEvent[] = [];
        try {
          fresh = eventsOf(JSON.parse(r.out || "[]"));
        } catch {
          fresh = [];
        }
        seen.set(m.nick, [...(seen.get(m.nick) ?? []), ...fresh]);
        if (!fresh.length) await Bun.sleep(ctx.cluster.opts.periodMs);
      }
    }

    // `sender` sends a file as the artifact of a task from `receiver`, which fetches it: the cleaner
    // took the chunk store folders of both.
    async function sendFile(receiver: Member, sender: Member): Promise<{ pass: boolean; detail: string }> {
      const file = path.join(base, "..", "blob.bin");
      const bytes = crypto.getRandomValues(new Uint8Array(BLOB_BYTES));
      await Bun.write(file, bytes);
      const call = await ag(["a2a", "call", "--gossip", receiver.gossip, "--nickname", receiver.nick, "--to", sender.nick,
        "--method", "SendMessage", "--label", "tmp-cleaner", "--text", "send a file"]);
      const taskId = call.code === 0 ? taskIdOf(call.out) : "";
      if (!taskId) return { pass: false, detail: `call exit ${call.code}: ${firstLine(call.err || call.out)}` };
      if (!(await waitEvent(sender, (e) => e.task_id === taskId))) return { pass: false, detail: "the task did not reach the sender" };
      const working = await ag(["a2a", "status", "--gossip", sender.gossip, "--nickname", sender.nick, "--task-id", taskId, "--state", "working", "--text", "sending", "--progress", "0"]);
      if (working.code !== 0) return { pass: false, detail: `status exit ${working.code}: ${firstLine(working.err)}` };
      const sent = await ag(["a2a", "artifact", "--gossip", sender.gossip, "--nickname", sender.nick, "--task-id", taskId, "--file", file], 120_000);
      if (sent.code !== 0) return { pass: false, detail: `artifact exit ${sent.code}: ${firstLine(sent.err)}` };
      const artifact = await waitEvent(receiver, (e) => e.task_id === taskId && e.kind === "artifact-update");
      const url = artifact ? findUrls(artifact.payload).at(0) : undefined;
      if (!url) return { pass: false, detail: "no artifact url reached the receiver" };
      const fetch = Bun.spawn([bin, "a2a", "fetch", url], { cwd: base, env: { ...process.env, ...env }, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
      const timer = setTimeout(() => fetch.kill("SIGKILL"), 120_000);
      const [got, err, code] = await Promise.all([new Response(fetch.stdout).arrayBuffer(), new Response(fetch.stderr).text(), fetch.exited]);
      clearTimeout(timer);
      const digest = (data: ArrayBuffer | Uint8Array) => new Bun.CryptoHasher("sha256").update(data).digest("hex");
      const same = got.byteLength === BLOB_BYTES && digest(got) === digest(bytes);
      return { pass: code === 0 && same, detail: `fetch exit ${code}, ${got.byteLength} bytes, sha256 ${same ? "same" : "differs"}${code === 0 ? "" : `: ${firstLine(err)}`}` };
    }

    // A second start of the nickname of `m` must be refused while its daemon runs: no twin.
    async function twinRefused(m: Member): Promise<{ pass: boolean; detail: string }> {
      const twin = await ag(["join", "--nickname", m.nick, m.gossip], TWIN_TIMEOUT_MS);
      const refused = twin.code !== 0 && twin.code !== null && twin.err.includes(`another daemon already runs as ${m.nick} on mesh`);
      const why = twin.err.split("\n").find((l) => l.includes("already runs")) ?? firstLine(twin.err || twin.out);
      return { pass: refused, detail: `exit ${twin.code}: ${why.slice(0, 200)}` };
    }

    // The files that a live daemon keeps fresh: all but its chunk store (see the top of the file) and its
    // control socket, which it binds again on its next tick.
    const keptFresh = (gone: string[]) => gone.filter((f) => !f.endsWith(".chunks") && !f.includes(".chunks/") && !f.endsWith(".ipc.sock"));
    // A path of member `m`: its session files carry the prefix of its state file, its other files its nickname.
    const ownedBy = (m: Member) => (f: string) => f.includes(path.basename(m.stateFile, ".json")) || f.includes(m.nick);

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
      // record keeps them. A daemon does not keep its control socket fresh: it binds it again on its
      // next tick, and the check after this one waits for that.
      const files = keptFresh(gone);
      check("idle: no file of a live daemon deleted", files.length === 0, files.join(" ") || "none");
      const sockets = [first, second].map((m) => path.join(base, m.gossip.slice(0, 16), `${m.nick}.ipc.sock`));
      const cleaned = Date.now();
      while (!sockets.every((p) => existsSync(p)) && Date.now() - cleaned < REFRESH_MS + WATCH_STEP_MS) await Bun.sleep(WATCH_STEP_MS);
      const rebound = sockets.every((p) => existsSync(p));
      check(`idle: the control sockets are back within ${REFRESH_MS / 1000} s`, rebound, rebound ? `${Date.now() - cleaned} ms` : `missing: ${sockets.filter((p) => !existsSync(p)).map((p) => path.basename(p)).join(", ")}`);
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
      const idleTwin = await twinRefused(first);
      check("idle: a join with the same nickname is refused", idleTwin.pass, idleTwin.detail);
      const blob = await sendFile(first, second);
      check("idle: a file from member 2 reaches member 1 whole", blob.pass, blob.detail);

      // Case 2: member 1 sleeps past the age limit, as a laptop with its lid shut.
      const prefix = path.basename(first.stateFile, ".json");
      const sessions = path.dirname(first.stateFile);
      const meshDir = path.join(base, first.gossip.slice(0, 16));
      const watched: Record<string, string> = {
        lock: path.join(base, "locks", `${first.gossip.slice(0, 16)}-${first.nick}.lock`),
        key: path.join(sessions, `${prefix}.key`),
        run: path.join(sessions, `${prefix}.run`),
        state: first.stateFile,
        socket: path.join(meshDir, `${first.nick}.ipc.sock`),
        log: path.join(meshDir, `${first.nick}.tracing.log`),
      };
      // A file that the cleaner kept would count as back at once, and a file that was missing before the
      // cleaner would count as deleted, so each one must exist before the cleaner and be gone after it.
      const checked = ["lock", "key", "run", "socket", "state"];
      const present = async () => {
        const found: string[] = [];
        // existsSync, since Bun.file().exists() is false for a socket.
        for (const [name, file] of Object.entries(watched)) if (existsSync(file)) found.push(name);
        return found;
      };
      let before: string[] = [];
      let kept: string[] = [];
      let sleepGone: string[] = [];
      process.kill(daemonPid, "SIGSTOP");
      try {
        await Bun.sleep(WAIT_MS);
        before = await present();
        sleepGone = await clean(base);
        ctx.results.raw("cleaner", { case: "sleep", gone: sleepGone });
        kept = await present();
      } finally {
        process.kill(daemonPid, "SIGCONT");
      }
      const wake = Date.now();
      const missing = checked.filter((n) => !before.includes(n));
      check("sleep: the lock, key, run, socket and state files exist before the cleaner", missing.length === 0, missing.length ? `missing: ${missing.join(", ")}` : "all 5 present");
      const keptChecked = kept.filter((n) => checked.includes(n));
      check("sleep: the cleaner deleted the lock, key, run, socket and state files", keptChecked.length === 0, keptChecked.length ? `not deleted: ${keptChecked.join(", ")}` : "all 5 gone");
      // The time after SIGCONT at which each file exists again.
      const back = new Map<string, number>();
      while (Date.now() - wake < STATE_FILE_MS + WATCH_STEP_MS && back.size < Object.keys(watched).length) {
        for (const [name, file] of Object.entries(watched)) {
          if (!back.has(name) && existsSync(file)) back.set(name, Date.now() - wake);
        }
        await Bun.sleep(WATCH_STEP_MS);
      }
      const refreshed = restoredWithin(back, ["lock", "key", "run", "socket"], REFRESH_MS);
      check(`sleep: lock, key, run and socket files back within ${REFRESH_MS / 1000} s`, refreshed.pass, refreshed.detail);
      const state = restoredWithin(back, ["state"], STATE_FILE_MS);
      check(`sleep: the state file is back within ${STATE_FILE_MS / 1000} s`, state.pass, state.detail);
      const entry = listed(await session(first)).find((s) => s.nickname === first.nick);
      check("sleep: the pubkey of member 1 is the same", entry?.pubkey === first.pubkey, `${first.pubkey.slice(0, 12)} → ${entry?.pubkey?.slice(0, 12)}`);
      const fields = entry !== undefined && entry.gossip === first.gossip && entry.pid === daemonPid && typeof entry.member === "string";
      check("sleep: session lists member 1 with its fields", fields, JSON.stringify(entry ?? null).slice(0, 200));
      measure(`sleep: tracing log back within ${STATE_FILE_MS / 1000} s`, kept.includes("log") ? "not deleted" : back.has("log") ? `yes, ${back.get("log")} ms` : "no");
      measure("sleep: daemon holds a deleted tracing log (lsof +L1)", await deletedLogHeld(daemonPid, base));
      // Member 2 did not sleep: the cleaner took no file of it that it keeps fresh, and it is still listed.
      const secondGone = keptFresh(sleepGone).filter(ownedBy(second));
      check("sleep: no file of member 2 deleted", secondGone.length === 0, secondGone.join(" ") || "none");
      const secondEntry = listed(await session(second)).find((s) => s.nickname === second.nick);
      check("sleep: session lists member 2", secondEntry?.pubkey === second.pubkey, JSON.stringify(secondEntry ?? null).slice(0, 200));
      // The cleaner took the lock of member 1 while it slept, and the daemon made it again: it still holds
      // the nickname.
      const sleepTwin = await twinRefused(first);
      check("sleep: after the cleaner took the lock, a join with the same nickname is refused", sleepTwin.pass, sleepTwin.detail);
    } finally {
      // The daemons stop with their owner.
      for (const anchor of anchors) anchor.kill("SIGKILL");
    }

    ctx.results.table(["Check", "Result", "Detail"], checks.map((c) => [c.name, c.pass ? "ok" : "FAIL", c.detail]));
    ctx.results.table(["Measure (no assert)", "Value"], measures.map((m) => [m.name, m.value]));
    ctx.results.raw("measures", measures);
    ctx.results.line(`Cleaner rule: ${cleanerArgs().map((a) => `find ${a.join(" ")}`).join(" ; ")}. The hourly walk of the chunk store is not tested: ${AGE_SECS} s is too short for it.`);
    ctx.results.line();
    return { pass: checks.every((c) => c.pass), notes: checks.filter((c) => !c.pass).map((c) => `${c.name}: ${c.detail}`) };
  },
};

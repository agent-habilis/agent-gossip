import { describe, expect, test } from "bun:test";
import { gossipId, safeId } from "../ids/ids.ts";
import { q } from "../shell/shell.ts";
import * as S from "./scripts.ts";

const run = safeId("r251121120000-ab12");
const FOUND: S.Found = { root: true, base: true };
const R = "/tmp/agent-gossip-tests-$(id -u)";
const BASE = `"$(case "\${AGENT_GOSSIP_RUNTIME_DIR:-}" in (/*) printf '%s' "$AGENT_GOSSIP_RUNTIME_DIR" ;; (*) printf '/tmp/agent-gossip-%s' "$(id -u)" ;; esac)"`;

describe("kill patterns", () => {
  const regex = (pattern: string) => new RegExp(pattern);
  test("node pattern matches its own command line", () => {
    const n1 = safeId(`${run}-loc-1`);
    const line = `agent-gossip join X --nickname ${n1} --state-file /tmp/agent-gossip-tests-501/${run}/${n1}.json`;
    expect(regex(S.nodePattern(run, n1)).test(line)).toBe(true);
  });
  test("node 1 does not match node 10", () => {
    const n1 = safeId(`${run}-loc-1`);
    const n10 = safeId(`${run}-loc-10`);
    const line = `agent-gossip join X --state-file /tmp/agent-gossip-tests-501/${run}/${n10}.json`;
    expect(regex(S.nodePattern(run, n1)).test(line)).toBe(false);
  });
  test("pattern does not match the shell that runs pgrep", () => {
    const n1 = safeId(`${run}-loc-1`);
    const pat = S.nodePattern(run, n1);
    expect(regex(pat).test(`sh -c pgrep -f '${pat}'`)).toBe(false);
  });
  test("run pattern does not match another run", () => {
    const other = safeId("r251121120000-ab13");
    expect(regex(S.runPattern(run)).test(`--state-file /tmp/agent-gossip-tests-501/${other}/x.json`)).toBe(false);
  });
  test("any-run pattern does not match the cap test folder /tmp/mx", () => {
    expect(regex(S.ANY_RUN_PATTERN).test("--state-file /tmp/mx/mxB-mm1-0.json")).toBe(false);
    expect(regex(S.ANY_RUN_PATTERN).test(`--state-file /tmp/agent-gossip-tests-501/${run}/x.json`)).toBe(true);
  });
});

describe("scripts", () => {
  test("start script: mode 700 folder, the daemon under a host.ts supervisor", () => {
    const mk = S.mkRunDir(run);
    expect(mk).toContain(`mkdir -m 700 ${R}`);
    expect(mk).toContain(`[ ! -L ${R} ] && [ -O ${R} ]`);
    expect(mk).toEndWith(`chmod 700 ${R} ${R}/${run} ${R}/${run}-bin`);
    const nick = safeId(`${run}-mm1-0`);
    const s = S.startNode("$HOME/.cargo/bin/agent-gossip", run, { verb: "create", nick, lookup: "mdns,dht" }, 900);
    expect(s).toStartWith(`"$AGT_BUN" ${R}/${run}-bin/host.ts start 900 "$HOME"/'.cargo/bin/agent-gossip' create --nickname`);
    expect(s).toContain(`--state-file ${R}/${run}/${nick}.json`);
    expect(s).toEndWith(`2>${R}/${run}/${nick}.err`);
  });
  test("start script: ttl is at least 60 s", () => {
    const s = S.startNode("agent-gossip", run, { verb: "create", nick: safeId(`${run}-loc-0`) }, 1);
    expect(s).toContain("host.ts start 60 'agent-gossip'");
  });
  test("every script gets the host's bun, exported for the warden and sampler", () => {
    expect(S.withBun("$HOME/.bun/bin/bun", "echo hi")).toBe(
      `AGT_BUN="$HOME"/'.bun/bin/bun'; export AGT_BUN\nAGENT_GOSSIP_NO_UPDATE_CHECK=1; export AGENT_GOSSIP_NO_UPDATE_CHECK\necho hi`,
    );
    expect(S.withBun("/tmp/bun tools/bun", "")).toStartWith(`AGT_BUN='/tmp/bun tools/bun';`);
  });
  test("every script exports the update-check opt-out", () => {
    const out = Bun.spawnSync(["sh", "-c", `${S.withBun("/b/bun", "")}\nenv`]).stdout.toString();
    expect(out).toContain("AGENT_GOSSIP_NO_UPDATE_CHECK=1");
  });
  test("the folder of the build under test goes first on PATH", () => {
    const s = S.withBun("/b/bun", "command -v agent-gossip", S.keepDir(run));
    expect(s).toContain(`PATH=${R}/'${run}-bin':"$PATH"; export PATH`);
    const dir = require("node:fs").mkdtempSync(`${require("node:os").tmpdir()}/e2e-path-`);
    require("node:fs").writeFileSync(`${dir}/agent-gossip`, "#!/bin/sh\n", { mode: 0o755 });
    const found = Bun.spawnSync(["sh", "-c", S.withBun("/b/bun", "command -v agent-gossip", dir)]).stdout.toString().trim();
    require("node:fs").rmSync(dir, { recursive: true });
    expect(found).toBe(`${dir}/agent-gossip`);
  });
  test("daemon args refuse shell characters", () => {
    expect(() => S.daemonArgs({ verb: "create", nick: safeId(`${run}-loc-1`), lookup: "mdns;reboot" })).toThrow();
  });
  test("join needs a gossip id", () => {
    expect(() => S.daemonArgs({ verb: "join", nick: safeId(`${run}-loc-1`) })).toThrow();
  });
  test("cleanup removes the run folder and runtime files of this run only", () => {
    const s = S.cleanupRun(run, FOUND);
    expect(s).toContain(`rm -rf ${R}/${run}`);
    expect(s).toContain(`-name '${run}-*'`);
    expect(s).not.toContain(`rm -rf ${R}/\n`);
    // A sweep by another agent-gossip start can refill the folder while rm empties it.
    expect(s).toContain(`while [ -e ${R}/${run} ] && [ $i -lt 5 ]`);
  });
  test("stop skips the supervisor and signals the daemon", () => {
    const s = S.stopNode(run, safeId(`${run}-loc-1`), "TERM");
    expect(s).toContain(`*"host.ts supervise "*) ;;`);
    expect(s).toContain("kill -TERM");
  });
  test("message text is stamped with the host time", () => {
    const s = S.sendBroadcast("agent-gossip", gossipId("43fG41A8Mci12x6cnvyv5vbh"), safeId(`${run}-loc-0`), "agt:x:y:bc:0");
    expect(s).toContain(`--text 'agt:x:y:bc:0:'"$("$AGT_BUN" -e`);
  });
});

describe("warden and sampler", () => {
  test("warden spares itself and its supervisor, and removes the run", () => {
    const s = S.wardenScript(run, 300, FOUND);
    expect(s).toContain(`[ "$p" = "$$" ] || [ "$p" = "$PPID" ] || kill -TERM`);
    expect(s).toContain(`host.ts age ${R}/${run}-bin/run.json`);
    expect(s).toContain(`rm -rf ${R}/${run}`);
    expect(s).toContain("-gt 300");
  });
  test("warden and sampler command lines match the run pattern", () => {
    expect(new RegExp(S.runPattern(run)).test(`sh /tmp/agent-gossip-tests-501/${run}/warden.sh`)).toBe(true);
    expect(new RegExp(S.runPattern(run)).test(`sh /tmp/agent-gossip-tests-501/${run}/sampler.sh`)).toBe(true);
  });
  test("sampler skips the supervisor and sh, and has the rss guard", () => {
    const s = S.samplerScript(run, "agent-gossip", gossipId("43fG41A8Mci12x6cnvyv5vbh"), 600, 2097152);
    expect(s).toContain(`*"host.ts supervise "*|"sh "*|"") continue`);
    expect(s).toContain(`-gt 2097152`);
  });
});

describe("startWarden", () => {
  test("copies host.ts into the kept folder, then starts the warden under it", () => {
    const s = S.startWarden(run, 300, 900, "console.log(1);", FOUND);
    expect(s).toContain(`cat > ${R}/${run}-bin/host.ts <<'AGT_HOST' || exit 1\nconsole.log(1);\nAGT_HOST`);
    expect(s).toContain(`host.ts start --confirm-ms 500 900 sh ${R}/${run}-bin/warden.sh`);
    // A failed launch hands its stderr to the caller, which puts it in its error.
    expect(s).toContain(`|| { cat ${R}/${run}-bin/warden.err >&2; exit 1; }`);
    expect(s.indexOf("host.ts <<")).toBeLessThan(s.indexOf("host.ts start"));
  });
  test("refuses a host.ts that would end the heredoc early", () => {
    expect(() => S.startWarden(run, 300, 900, "a\nAGT_HOST\nb", FOUND)).toThrow();
  });
});

describe("runtime folder names", () => {
  test("cleanup also matches the daemon registry, <mesh prefix>-<nick>.lock", () => {
    const s = S.cleanupRun(run, FOUND);
    expect(s).toContain(`\\( -name '${run}-*' -o -name '*-${run}-*' \\)`);
  });
  test("node leftovers count the node's registry file", () => {
    const nick = safeId(`${run}-loc-1`);
    expect(S.nodeLeftovers(run, nick)).toContain(`-name '*-${nick}.lock'`);
  });
  test("stale removal spares a run that still has its folder or a process", () => {
    const s = S.removeStaleRuns();
    expect(s).toContain(`{ [ -e ${R}/"$id" ] || [ -e ${R}/"$id"-bin ]; } && continue`);
    expect(s).toContain(`pgrep -f "[/]tmp/agent-gossip-tests-[0-9]*/$id[/-]" >/dev/null && continue`);
  });
  test("every runtime-folder script is valid sh", () => {
    const nick = safeId(`${run}-loc-0`);
    for (const script of [S.cleanupRun(run, FOUND), S.leftovers(run, FOUND), S.nodeLeftovers(run, nick), S.removeStaleRuns(), S.cleanupAllRuns(), S.wardenScript(run, 300, FOUND)]) {
      expect(Bun.spawnSync(["sh", "-n"], { stdin: new Blob([script]) }).exitCode).toBe(0);
    }
  });
});

describe("leave the host as found", () => {
  const made: S.Found = { root: false, base: false };
  test("the end of the run removes the build and the folders the run made", () => {
    const s = S.cleanupRun(run, made);
    expect(s).toContain(`rm -rf ${R}/${run}-bin`);
    expect(s).toContain(`find ${BASE} -maxdepth 2 -depth -type d -empty -exec rmdir {} \\; 2>/dev/null`);
    expect(s).toContain(`rmdir ${R} 2>/dev/null`);
  });
  test("a folder the host had stays", () => {
    const s = S.cleanupRun(run, { root: true, base: true });
    expect(s).not.toContain(`rmdir ${R}`);
    expect(s).not.toContain("-empty -exec rmdir");
  });
  test("a reset between cases keeps the build and the folders", () => {
    const s = S.cleanupRun(run, null);
    expect(s).not.toContain(`rm -rf ${R}/${run}-bin`);
    expect(s).not.toContain(`rmdir ${R}`);
  });
  test("the final leftover check counts the build and a made folder with only folders in it", () => {
    const s = S.leftovers(run, made);
    expect(s).toContain(`[ -e ${R}/${run}-bin ] && echo`);
    expect(s).toContain(`dirs_only ${R}`);
    expect(s).toContain(`dirs_only ${BASE}`);
  });
  test("the warden restores the host too", () => {
    const s = S.wardenScript(run, 300, made);
    expect(s).toContain(`rm -rf ${R}/${run}-bin`);
    expect(s).toContain(`rmdir ${R} 2>/dev/null`);
  });
  test("dirs_only names a tree of empty folders, and not one with a file", () => {
    const fs = require("node:fs") as typeof import("node:fs");
    const dir = fs.mkdtempSync(`${require("node:os").tmpdir()}/e2e-dirs-only-`);
    const dirsOnly = () =>
      Bun.spawnSync(["sh", "-c", `${S.leftovers(run, made).split("\n")[0]}\ndirs_only ${q(dir)}`]).stdout.toString().trim();
    try {
      fs.mkdirSync(`${dir}/locks/a`, { recursive: true });
      expect(dirsOnly()).toBe(dir);
      fs.writeFileSync(`${dir}/locks/x.lock`, "");
      expect(dirsOnly()).toBe("");
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("paths with a space", () => {
  test("every binary path is one quoted word", () => {
    const bin = "/tmp/my projects/agent-gossip/target/debug/agent-gossip";
    const g = gossipId("43fG41A8Mci12x6cnvyv5vbh");
    const nick = safeId(`${run}-loc-0`);
    const quoted = `'${bin}'`;
    for (const script of [
      S.toolFacts(bin),
      S.startNode(bin, run, { verb: "create", nick }, 900),
      S.readyNode(bin, run, nick),
      S.snapshotNode(bin, g, nick),
      S.pollNode(bin, g, nick),
      S.sendBroadcast(bin, g, nick, "agt:x"),
      S.sendMsg(bin, g, nick, nick, "agt:x"),
      S.stampedCmd(bin, ["--version"]),
      S.samplerScript(run, bin, g, 600, 2097152),
    ]) {
      expect(script).toContain(quoted);
      expect(script.replaceAll(quoted, "")).not.toContain(bin);
    }
  });
  test("a $HOME path stays expandable", () => {
    expect(S.shellPath("$HOME/.cargo/bin/agent-gossip")).toBe(`"$HOME"/'.cargo/bin/agent-gossip'`);
  });
});

describe("host safety", () => {
  const fs = require("node:fs") as typeof import("node:fs");
  const tmp = (name: string) => fs.mkdtempSync(`${require("node:os").tmpdir()}/${name}`);
  test("the run pattern finds a command run from the kept folder, and no other run", () => {
    const pat = new RegExp(S.runPattern(run));
    expect(pat.test(`/tmp/agent-gossip-tests-501/${run}-bin/agent-gossip a2a fetch x`)).toBe(true);
    expect(pat.test(`/tmp/agent-gossip-tests-501/${run}/n.json`)).toBe(true);
    expect(pat.test(`/tmp/agent-gossip-tests-501/r251121120000-ab13-bin/agent-gossip`)).toBe(false);
  });
  test("a reset keeps the warden, the end of the run stops it", () => {
    expect(S.cleanupRun(run, null)).toContain(`${run}-bin/warden[.]sh`);
    expect(S.leftovers(run, null)).toContain(`${run}-bin/warden[.]sh`);
    expect(S.cleanupRun(run, FOUND)).toContain("run_pids() { w=;");
  });
  test("a reset spares the warden's process group, its short checks too, and counts the rest", async () => {
    const id = safeId("r200101000000-beef");
    const root = "/tmp/agent-gossip-tests-0";
    // A detached warden (a new session, as host.ts start makes) with a child that matches the run
    // pattern but not warden.sh, like its host.ts age check; and a node outside that group.
    const warden = Bun.spawn(["sh", "-c", `sh -c 'sleep 30; true' ${root}/${id}-bin/host.ts & wait`, `${root}/${id}-bin/warden.sh`], { detached: true, stdio: ["ignore", "ignore", "ignore"] });
    const node = Bun.spawn(["sh", "-c", "sleep 30; true", `${root}/${id}/n.json`], { stdio: ["ignore", "ignore", "ignore"] });
    try {
      await Bun.sleep(300);
      const count = (script: string) => /LEFT procs=(\d+)/.exec(Bun.spawnSync(["sh", "-c", script]).stdout.toString())?.[1];
      expect(count(S.leftovers(id, null))).toBe("1");
      expect(count(S.leftovers(id, FOUND))).toBe("3");
    } finally {
      try { process.kill(-warden.pid, "SIGKILL"); } catch {}
      node.kill("SIGKILL");
    }
  });
  test("a relative AGENT_GOSSIP_RUNTIME_DIR is ignored, as agent-gossip ignores it", () => {
    const base = (env: string | undefined) =>
      Bun.spawnSync(["sh", "-c", `printf '%s' ${BASE}`], { env: { ...process.env, AGENT_GOSSIP_RUNTIME_DIR: env ?? "" } }).stdout.toString();
    const uid = String(process.getuid!());
    expect(base(".")).toBe(`/tmp/agent-gossip-${uid}`);
    expect(base(undefined)).toBe(`/tmp/agent-gossip-${uid}`);
    expect(base("/srv/my base")).toBe("/srv/my base");
  });
  test("the cleanup does not remove inside a parent folder that is a link", () => {
    const dir = tmp("e2e-link-");
    fs.mkdirSync(`${dir}/victim/${run}`, { recursive: true });
    fs.symlinkSync(`${dir}/victim`, `${dir}/root`);
    try {
      Bun.spawnSync(["sh", "-c", S.cleanupRun(run, FOUND).replaceAll(R, `${dir}/root`)]);
      expect(fs.existsSync(`${dir}/victim/${run}`)).toBe(true);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
  test("the heartbeat touch has no run path in its command line", () => {
    expect(S.touchHeartbeat(run)).toBe(`${S.ROOT_OK} && cd ${R}/${run}-bin && touch run.json && echo BEAT`);
  });
  test("a path of the kept folder stays expandable", () => {
    expect(S.shellPath(S.binFile(run))).toBe(`${R}/'${run}-bin/agent-gossip'`);
  });
  test("a command arg that is a path of the run stays expandable", () => {
    const file = `${S.runDir(run)}/blob.bin`;
    expect(S.stampedCmd("/a", ["a2a", "artifact", "--file", file])).toContain(`'--file' ${R}/'${run}/blob.bin'`);
  });
  test("the sampler reads daemons only, not the commands of the run", () => {
    expect(S.samplerScript(run, "agent-gossip", gossipId("43fG41A8Mci12x6cnvyv5vbh"), 600, 2097152)).toContain(`*agent-gossip*"--state-file "*) ;;`);
  });
  test("a link planted as the parent of the runs is refused, and its target is not touched", () => {
    const dir = tmp("e2e-root-");
    const target = `${dir}/victim`;
    fs.mkdirSync(target);
    fs.symlinkSync(target, `${dir}/root`);
    try {
      const script = S.mkRunDir(run).replaceAll(R, `${dir}/root`);
      expect(Bun.spawnSync(["sh", "-c", script]).exitCode).not.toBe(0);
      expect(fs.readdirSync(target)).toEqual([]);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
  test("the stale sweep reads AGENT_GOSSIP_RUNTIME_DIR, and a path with a space", () => {
    const dir = tmp("e2e-base dir-");
    fs.mkdirSync(`${dir}/locks`);
    const stale = `${dir}/locks/abcd-r200101000000-0000-loc-0.lock`;
    const other = `${dir}/locks/abcd-mine.lock`;
    fs.writeFileSync(stale, "");
    fs.writeFileSync(other, "");
    try {
      const r = Bun.spawnSync(["sh", "-c", S.removeStaleRuns()], { env: { ...process.env, AGENT_GOSSIP_RUNTIME_DIR: dir } });
      expect(r.stdout.toString()).toContain("STALE 1");
      expect(fs.existsSync(stale)).toBe(false);
      expect(fs.existsSync(other)).toBe(true);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("claimHost", () => {
  const fs = require("node:fs") as typeof import("node:fs");
  const claimIn = (root: string, id: string, force: boolean) =>
    Bun.spawnSync(["sh", "-c", S.claimHost(safeId(id), force).replaceAll(R, root)]).stdout.toString().trim();
  test("takes a free host, refuses a busy one unless forced, and lets go of the lock", () => {
    const dir = fs.mkdtempSync(`${require("node:os").tmpdir()}/e2e-claim-`);
    const root = `${dir}/root`;
    try {
      expect(claimIn(root, "r200101000000-aaaa", false)).toBe("CLAIM ok");
      expect(fs.existsSync(`${root}/r200101000000-aaaa-bin`)).toBe(true);
      expect(claimIn(root, "r200101000000-bbbb", false)).toStartWith("CLAIM busy");
      expect(fs.existsSync(`${root}/r200101000000-bbbb`)).toBe(false);
      expect(claimIn(root, "r200101000000-bbbb", true)).toBe("CLAIM ok");
      expect(fs.existsSync(`${root}/.claim`)).toBe(false);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
  test("two claims at once: one takes the host, the other finds it busy", async () => {
    // Repeated: a lock that races (mkdir under the Rust coreutils) passed this now and then.
    const dir = fs.mkdtempSync(`${require("node:os").tmpdir()}/e2e-claim2-`);
    const root = `${dir}/root`;
    try {
      const run = (id: string) =>
        new Response(Bun.spawn(["sh", "-c", S.claimHost(safeId(id), false).replaceAll(R, root)]).stdout).text();
      for (let round = 0; round < 6; round++) {
        fs.rmSync(root, { recursive: true, force: true });
        const answers = (await Promise.all([run("r200101000000-cccc"), run("r200101000000-dddd")])).map((a) => a.trim().split(" ")[1]);
        expect(answers.sort()).toEqual(["busy", "ok"]);
      }
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  }, 30_000);
  test("refuses a parent folder that is a link", () => {
    const dir = fs.mkdtempSync(`${require("node:os").tmpdir()}/e2e-claim3-`);
    fs.mkdirSync(`${dir}/victim`);
    fs.symlinkSync(`${dir}/victim`, `${dir}/root`);
    try {
      expect(claimIn(`${dir}/root`, "r200101000000-eeee", false)).toBe("CLAIM bad");
      expect(fs.readdirSync(`${dir}/victim`)).toEqual([]);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("claim lock and work scripts", () => {
  const fs = require("node:fs") as typeof import("node:fs");
  const inRoot = (script: string, root: string) => Bun.spawnSync(["sh", "-c", script.replaceAll(R, root)]).stdout.toString().trim();
  test("a lock older than a minute, from a killed claim, is taken over", () => {
    const dir = fs.mkdtempSync(`${require("node:os").tmpdir()}/e2e-stale-`);
    const root = `${dir}/root`;
    fs.mkdirSync(root, { mode: 0o700 });
    fs.writeFileSync(`${root}/.claim`, "r200101000000-0000\n");
    const old = new Date(Date.now() - 5 * 60_000);
    fs.utimesSync(`${root}/.claim`, old, old);
    try {
      expect(inRoot(S.claimHost(safeId("r200101000000-ffff"), false), root)).toBe("CLAIM ok");
      expect(fs.existsSync(`${root}/.claim`)).toBe(false);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
  test("the cleanup removes its own claim lock, and not another run's", () => {
    const dir = fs.mkdtempSync(`${require("node:os").tmpdir()}/e2e-drop-`);
    const root = `${dir}/root`;
    fs.mkdirSync(root, { mode: 0o700 });
    try {
      fs.writeFileSync(`${root}/.claim`, `r200101000000-9999\n`);
      inRoot(S.cleanupRun(run, FOUND), root);
      expect(fs.existsSync(`${root}/.claim`)).toBe(true);
      fs.writeFileSync(`${root}/.claim`, `${run}\n`);
      expect(inRoot(S.leftovers(run, FOUND), root)).toContain(`${root}/.claim`);
      inRoot(S.cleanupRun(run, FOUND), root);
      expect(fs.existsSync(`${root}/.claim`)).toBe(false);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
  test("a work script still at work on the host is counted and stopped by the cleanup", async () => {
    const id = safeId("r200101000000-cafe");
    // What an aborted ssh call leaves: the host's sh, its command line `sh -s <marker>` here.
    const work = Bun.spawn(["sh", "-c", "sleep 30; true", S.workMarker(id)], { stdio: ["ignore", "ignore", "ignore"] });
    try {
      await Bun.sleep(200);
      const count = (script: string) => /LEFT procs=(\d+)/.exec(Bun.spawnSync(["sh", "-c", script]).stdout.toString())?.[1];
      expect(count(S.leftovers(id, FOUND))).toBe("1");
      Bun.spawnSync(["sh", "-c", S.cleanupRun(id, FOUND)]);
      expect(await Promise.race([work.exited.then(() => "ended"), Bun.sleep(3_000).then(() => "running")])).toBe("ended");
    } finally {
      work.kill("SIGKILL");
    }
  }, 30_000);
});

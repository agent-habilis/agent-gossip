import { describe, expect, test } from "bun:test";
import { gossipId, safeId } from "../ids/ids.ts";
import { q } from "../shell/shell.ts";
import * as S from "./scripts.ts";

const run = safeId("r251121120000-ab12");
const FOUND: S.Found = { root: true, base: true };

describe("kill patterns", () => {
  const regex = (pattern: string) => new RegExp(pattern);
  test("node pattern matches its own command line", () => {
    const n1 = safeId(`${run}-loc-1`);
    const line = `agent-gossip join X --nickname ${n1} --state-file /tmp/agent-gossip-tests/${run}/${n1}.json`;
    expect(regex(S.nodePattern(run, n1)).test(line)).toBe(true);
  });
  test("node 1 does not match node 10", () => {
    const n1 = safeId(`${run}-loc-1`);
    const n10 = safeId(`${run}-loc-10`);
    const line = `agent-gossip join X --state-file /tmp/agent-gossip-tests/${run}/${n10}.json`;
    expect(regex(S.nodePattern(run, n1)).test(line)).toBe(false);
  });
  test("pattern does not match the shell that runs pgrep", () => {
    const n1 = safeId(`${run}-loc-1`);
    const pat = S.nodePattern(run, n1);
    expect(regex(pat).test(`sh -c pgrep -f '${pat}'`)).toBe(false);
  });
  test("run pattern does not match another run", () => {
    const other = safeId("r251121120000-ab13");
    expect(regex(S.runPattern(run)).test(`--state-file /tmp/agent-gossip-tests/${other}/x.json`)).toBe(false);
  });
  test("any-run pattern does not match the cap test folder /tmp/mx", () => {
    expect(regex(S.ANY_RUN_PATTERN).test("--state-file /tmp/mx/mxB-mm1-0.json")).toBe(false);
    expect(regex(S.ANY_RUN_PATTERN).test(`--state-file /tmp/agent-gossip-tests/${run}/x.json`)).toBe(true);
  });
});

describe("scripts", () => {
  test("start script: mode 700 folder, the daemon under a host.ts supervisor", () => {
    expect(S.mkRunDir(run)).toBe(`mkdir -p /tmp/agent-gossip-tests/${run} && chmod 700 /tmp/agent-gossip-tests /tmp/agent-gossip-tests/${run}`);
    const nick = safeId(`${run}-mm1-0`);
    const s = S.startNode("$HOME/.cargo/bin/agent-gossip", run, { verb: "create", nick, lookup: "mdns,dht" }, 900);
    expect(s).toStartWith(`"$AGT_BUN" /tmp/agent-gossip-tests/${run}/host.ts start 900 "$HOME"/'.cargo/bin/agent-gossip' create --nickname`);
    expect(s).toContain(`--state-file /tmp/agent-gossip-tests/${run}/${nick}.json`);
    expect(s).toEndWith(`2>/tmp/agent-gossip-tests/${run}/${nick}.err`);
  });
  test("start script: ttl is at least 60 s", () => {
    const s = S.startNode("agent-gossip", run, { verb: "create", nick: safeId(`${run}-loc-0`) }, 1);
    expect(s).toContain("host.ts start 60 'agent-gossip'");
  });
  test("every script gets the host's bun, exported for the warden and sampler", () => {
    expect(S.withBun("$HOME/.bun/bin/bun", "echo hi")).toBe(`AGT_BUN="$HOME"/'.bun/bin/bun'; export AGT_BUN\necho hi`);
    expect(S.withBun("/tmp/bun tools/bun", "")).toStartWith(`AGT_BUN='/tmp/bun tools/bun';`);
  });
  test("the folder of the build under test goes first on PATH", () => {
    const s = S.withBun("/b/bun", "command -v agent-gossip", `/tmp/agent-gossip-tests/${run}-bin`);
    expect(s).toContain(`PATH='/tmp/agent-gossip-tests/${run}-bin':"$PATH"; export PATH`);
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
    expect(s).toContain(`rm -rf /tmp/agent-gossip-tests/${run}`);
    expect(s).toContain(`-name '${run}-*'`);
    expect(s).not.toContain("rm -rf /tmp/agent-gossip-tests/\n");
    // A sweep by another agent-gossip start can refill the folder while rm empties it.
    expect(s).toContain(`while [ -e /tmp/agent-gossip-tests/${run} ] && [ $i -lt 5 ]`);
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
    expect(s).toContain(`host.ts age /tmp/agent-gossip-tests/${run}/run.json`);
    expect(s).toContain(`rm -rf /tmp/agent-gossip-tests/${run}`);
    expect(s).toContain("-gt 300");
  });
  test("warden and sampler command lines match the run pattern", () => {
    expect(new RegExp(S.runPattern(run)).test(`sh /tmp/agent-gossip-tests/${run}/warden.sh`)).toBe(true);
    expect(new RegExp(S.runPattern(run)).test(`sh /tmp/agent-gossip-tests/${run}/sampler.sh`)).toBe(true);
  });
  test("sampler skips the supervisor and sh, and has the rss guard", () => {
    const s = S.samplerScript(run, "agent-gossip", gossipId("43fG41A8Mci12x6cnvyv5vbh"), 600, 2097152);
    expect(s).toContain(`*"host.ts supervise "*|"sh "*|"") continue`);
    expect(s).toContain(`-gt 2097152`);
  });
});

describe("startWarden", () => {
  test("copies host.ts into the run folder, then starts the warden under it", () => {
    const s = S.startWarden(run, 300, 900, "console.log(1);", FOUND);
    expect(s).toContain(`cat > /tmp/agent-gossip-tests/${run}/host.ts <<'AGT_HOST' || exit 1\nconsole.log(1);\nAGT_HOST`);
    expect(s).toContain(`host.ts start 900 sh /tmp/agent-gossip-tests/${run}/warden.sh`);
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
    expect(s).toContain(`[ -e /tmp/agent-gossip-tests/"$id" ] && continue`);
    expect(s).toContain(`pgrep -f "[/]tmp/agent-gossip-tests/$id/" >/dev/null && continue`);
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
    expect(s).toContain(`rm -rf /tmp/agent-gossip-tests/${run}-bin`);
    expect(s).toContain(`find /tmp/agent-gossip-$(id -u) -depth -type d -empty -exec rmdir {} \\; 2>/dev/null`);
    expect(s).toContain(`rmdir /tmp/agent-gossip-tests 2>/dev/null`);
  });
  test("a folder the host had stays", () => {
    const s = S.cleanupRun(run, { root: true, base: true });
    expect(s).not.toContain("rmdir /tmp/agent-gossip-tests");
    expect(s).not.toContain("-empty -exec rmdir");
  });
  test("a reset between cases keeps the build and the folders", () => {
    const s = S.cleanupRun(run, null);
    expect(s).not.toContain(`${run}-bin`);
    expect(s).not.toContain("rmdir /tmp/agent-gossip-tests");
  });
  test("the final leftover check counts the build and a made folder with only folders in it", () => {
    const s = S.leftovers(run, made);
    expect(s).toContain(`[ -e /tmp/agent-gossip-tests/${run}-bin ] && echo`);
    expect(s).toContain("dirs_only /tmp/agent-gossip-tests");
    expect(s).toContain("dirs_only /tmp/agent-gossip-$(id -u)");
  });
  test("the warden restores the host too", () => {
    const s = S.wardenScript(run, 300, made);
    expect(s).toContain(`rm -rf /tmp/agent-gossip-tests/${run}-bin`);
    expect(s).toContain("rmdir /tmp/agent-gossip-tests 2>/dev/null");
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

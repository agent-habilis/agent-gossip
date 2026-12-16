// Pure builders for the sh scripts that run on a host. No I/O here, so the
// unit tests can check every pattern and every quote.
import type { GossipId, SafeId } from "../ids/ids.ts";
import { q } from "../shell/shell.ts";

// All runs live under one parent on each host. The run folder (not only the
// parent) must be mode 700, see mkRunDir.
export const RUNS_ROOT = "/tmp/agent-gossip-tests";
export const runDir = (runId: SafeId) => `${RUNS_ROOT}/${runId}`;
export const stateFile = (runId: SafeId, nick: SafeId) => `${runDir(runId)}/${nick}.json`;

// A pgrep/pkill -f pattern for one node. The `[/]` keeps the pattern from
// matching the sh that runs pgrep. The `[.]json` suffix keeps node n1 from
// matching n10.
export function nodePattern(runId: SafeId, nick: SafeId): string {
  return `[/]tmp/agent-gossip-tests/${runId}/${nick}[.]json`;
}

export function runPattern(runId: SafeId): string {
  return `[/]tmp/agent-gossip-tests/${runId}/`;
}

export const ANY_RUN_PATTERN = "[/]tmp/agent-gossip-tests/r[0-9a-f-]*/";

// Current time in ms on the host, from perl: macOS `date` has no %N.
export const NOW_MS = `perl -MTime::HiRes=time -e 'printf "%d", time*1000'`;

export type DaemonArgs = {
  verb: "create" | "join";
  gossip?: GossipId; // join only
  nick: SafeId;
  lookup?: string; // create only
  transport?: string; // create only
  relayUrl?: string; // create only
  maxConnections?: number;
  name?: SafeId; // create only
};

export function daemonArgs(a: DaemonArgs): string[] {
  const out: string[] = [a.verb];
  if (a.verb === "join") {
    if (!a.gossip) throw new Error("join needs a gossip id");
    out.push(a.gossip);
  }
  out.push("--nickname", a.nick);
  if (a.verb === "create") {
    if (a.name) out.push("--name", a.name);
    if (a.lookup) out.push("--lookup", a.lookup);
    if (a.transport) out.push("--transport", a.transport);
    if (a.relayUrl) out.push("--relay-url", a.relayUrl);
  }
  if (a.maxConnections !== undefined) out.push("--max-connections", String(a.maxConnections));
  // The args go unquoted into an inner `sh -c` word, so each one must be
  // free of shell characters. This also keeps `ps` lines readable.
  for (const x of out) if (!/^[A-Za-z0-9,.:\/_-]+$/.test(x)) throw new Error(`unsafe daemon arg ${JSON.stringify(x)}`);
  return out;
}

// The run folder must be mode 700: agent-gossip refuses a state folder that
// other users can write, and the umask of some hosts gives 775.
export function mkRunDir(runId: SafeId): string {
  const dir = runDir(runId);
  return `mkdir -p ${dir} && chmod 700 ${RUNS_ROOT} ${dir}`;
}

// Start one daemon, detached, with a life limit on the host.
// - The daemon quits when its parent exits, so `sh -c "...; true"` stays as
//   its parent: with `; true`, sh cannot exec the daemon in its own place.
// - perl gives setsid on macOS, which has no setsid command, so an ssh hangup
//   does not reach the node.
// - perl sets alarm(ttl) and then execs sh. The alarm survives the exec, so sh
//   gets SIGALRM after ttl seconds, and the daemon quits with its parent. This
//   stops orphans when the controller dies before its cleanup.
export function startNode(bin: string, runId: SafeId, args: DaemonArgs, ttlSecs: number): string {
  const dir = runDir(runId);
  const daemon = [bin, ...daemonArgs(args), "--state-file", stateFile(runId, args.nick)].join(" ");
  const inner = `${daemon}; true`;
  const ttl = Math.max(60, Math.floor(ttlSecs));
  return (
    `perl -MPOSIX -e 'POSIX::setsid(); alarm(shift @ARGV); exec @ARGV' ${ttl} sh -c ${q(inner)}` +
    ` </dev/null >/dev/null 2>${dir}/${args.nick}.err &`
  );
}

// Print `READY <nick> <ready json>` or `NOTREADY <nick> <tail of stderr>`.
export function readyNode(bin: string, runId: SafeId, nick: SafeId): string {
  const dir = runDir(runId);
  return (
    `if out=$(${bin} ready --state-file ${stateFile(runId, nick)} 2>&1); then ` +
    `printf 'READY %s %s\\n' ${nick} "$(printf '%s' "$out" | tail -n 1)"; ` +
    `else printf 'NOTREADY %s %s\\n' ${nick} "$(tail -c 300 ${dir}/${nick}.err 2>/dev/null | tr '\\n' ' ')"; fi`
  );
}

// One JSON line per node: {"nick","at","peers","topo"}.
export function snapshotNode(bin: string, gossip: GossipId, nick: SafeId): string {
  return (
    `p=$(${bin} peers --gossip ${gossip} --nickname ${nick} 2>/dev/null); ` +
    `t=$(${bin} topology --gossip ${gossip} --nickname ${nick} 2>/dev/null); ` +
    `printf '{"nick":"%s","at":%s,"peers":%s,"topo":%s}\\n' ${nick} "$(${NOW_MS})" "\${p:-null}" "\${t:-null}"`
  );
}

// One JSON line per node: {"nick","at","events"}. Only one reader per node:
// poll moves a cursor per nickname.
export function pollNode(bin: string, gossip: GossipId, nick: SafeId): string {
  return (
    `e=$(${bin} poll --gossip ${gossip} --nickname ${nick} 2>/dev/null); ` +
    `printf '{"nick":"%s","at":%s,"events":%s}\\n' ${nick} "$(${NOW_MS})" "\${e:-[]}"`
  );
}

// The body is `<prefix>:<send time in ms on the sender host>`, so latency
// uses host clocks, not the ssh round trip.
function stampedText(prefix: string): string {
  return `${q(prefix + ":")}"$(${NOW_MS})"`;
}

export function sendBroadcast(bin: string, gossip: GossipId, nick: SafeId, prefix: string): string {
  return `${bin} a2a broadcast --gossip ${gossip} --nickname ${nick} --text ${stampedText(prefix)} >/dev/null 2>&1 && echo SENT || echo SENDFAIL`;
}

export function sendMsg(bin: string, gossip: GossipId, nick: SafeId, to: SafeId, prefix: string): string {
  return `${bin} a2a msg --gossip ${gossip} --nickname ${nick} --to ${to} --text ${stampedText(prefix)} >/dev/null 2>&1 && echo SENT || echo SENDFAIL`;
}

// Signal the daemon of one node, then wait, then SIGKILL what is left.
// `leave` does not find a daemon started with --state-file (agent-gossip
// 0.16.0), so the suite signals the process. The `case` skips the sh wrapper,
// whose command line also holds the pattern: the daemon gets the signal, and
// sh exits after it.
export function stopNode(runId: SafeId, nick: SafeId, signal: "TERM" | "KILL", waitSecs = 10): string {
  const pat = q(nodePattern(runId, nick));
  return [
    `for p in $(pgrep -f ${pat}); do`,
    `  case "$(ps -o args= -p "$p" 2>/dev/null)" in "sh "*|perl*) ;; *agent-gossip*) kill -${signal} "$p" 2>/dev/null ;; esac`,
    `done`,
    `i=0; while pgrep -f ${pat} >/dev/null && [ $i -lt ${waitSecs} ]; do sleep 1; i=$((i+1)); done`,
    `pkill -9 -f ${pat} 2>/dev/null; true`,
  ].join("\n");
}

// Files a node leaves behind: <nick>.* beside its state file (lock files),
// and <nick>.* in the runtime folder /tmp/agent-gossip-<uid>/<gossip prefix>/
// (ipc socket, tracing log, and a <nick>.chunks folder that stays even after
// a clean SIGTERM stop in 0.16.0). Every nick starts with the run id, so
// one glob finds them all and nothing else.
function leftoverFind(runId: SafeId): string {
  return `find /tmp/agent-gossip-$(id -u) \${XDG_RUNTIME_DIR:+"$XDG_RUNTIME_DIR"} -maxdepth 3 -name ${q(`${runId}-*`)} 2>/dev/null`;
}

// Stop every node of the run and remove all its files. Safe to run twice.
export function cleanupRun(runId: SafeId): string {
  const pat = q(runPattern(runId));
  return [
    `pkill -TERM -f ${pat} 2>/dev/null`,
    `i=0; while pgrep -f ${pat} >/dev/null && [ $i -lt 10 ]; do sleep 1; i=$((i+1)); done`,
    `pkill -9 -f ${pat} 2>/dev/null; sleep 1`,
    `${leftoverFind(runId)} | while IFS= read -r f; do rm -rf "$f"; rmdir "$(dirname "$f")" 2>/dev/null; done`,
    `rm -rf ${runDir(runId)}`,
    `true`,
  ].join("\n");
}

// Print `LEFT procs=<n> files=<n>` and the names of what is left.
export function leftovers(runId: SafeId): string {
  const pat = q(runPattern(runId));
  return [
    `procs=$(pgrep -f ${pat} | wc -l | tr -d ' ')`,
    `files=$( { ${leftoverFind(runId)}; [ -e ${runDir(runId)} ] && echo ${runDir(runId)}; } | wc -l | tr -d ' ')`,
    `echo "LEFT procs=$procs files=$files"`,
    `pgrep -fl ${pat} 2>/dev/null | head -5`,
    `{ ${leftoverFind(runId)}; [ -e ${runDir(runId)} ] && echo ${runDir(runId)}; } | head -5`,
    `true`,
  ].join("\n");
}

// Stop every suite run on the host, even one from a dead controller.
export function cleanupAllRuns(): string {
  const pat = q(ANY_RUN_PATTERN);
  return [
    `pkill -TERM -f ${pat} 2>/dev/null; sleep 2; pkill -9 -f ${pat} 2>/dev/null; sleep 1`,
    `find /tmp/agent-gossip-$(id -u) \${XDG_RUNTIME_DIR:+"$XDG_RUNTIME_DIR"} -maxdepth 3 -name 'r[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-*' 2>/dev/null | while IFS= read -r f; do rm -rf "$f"; rmdir "$(dirname "$f")" 2>/dev/null; done`,
    `for d in ${RUNS_ROOT}/r*; do [ -d "$d" ] && rm -rf "$d"; done`,
    `echo CLEAN`,
  ].join("\n");
}

// Facts the run needs before it starts. One `KEY value` line each.
export function preflight(bin: string): string {
  return [
    `echo "PERL $(command -v perl >/dev/null && echo yes || echo no)"`,
    `echo "VERSION $(${bin} --version 2>/dev/null | head -n 1)"`,
    `echo "RELAYURL $(${bin} create --help 2>/dev/null | grep -q -- '--relay-url' && echo yes || echo no)"`,
    `echo "BUSY $( { ls -d ${RUNS_ROOT}/r* /tmp/mx 2>/dev/null; } | tr '\\n' ' ')"`,
    `echo "DISK $(df -P /tmp | awk 'NR==2 {print $5}')"`,
    `echo "NOW $(${NOW_MS})"`,
  ].join("\n");
}

// Run one agent-gossip command for a node. Print `T <host ms before> <host ms
// after>` and then the command output, so a step time uses the host clock.
export function stampedCmd(bin: string, args: string[]): string {
  return [
    `s=$(${NOW_MS})`,
    `out=$(${bin} ${args.map(q).join(" ")} 2>&1); rc=$?`,
    `printf 'T %s %s %s\\n' "$s" "$(${NOW_MS})" "$rc"`,
    `printf '%s\\n' "$out"`,
  ].join("\n");
}

// Leftovers of one node: its processes, and its files beside the state file
// and in the runtime folder. <nick>.err is the stderr file of the suite, not
// of agent-gossip, so it does not count.
export function nodeLeftovers(runId: SafeId, nick: SafeId): string {
  const pat = q(nodePattern(runId, nick));
  const files = `{ find /tmp/agent-gossip-$(id -u) \${XDG_RUNTIME_DIR:+"$XDG_RUNTIME_DIR"} -maxdepth 3 -name ${q(`${nick}.*`)} 2>/dev/null; ls -d ${runDir(runId)}/${nick}.* 2>/dev/null | grep -v '[.]err$'; }`;
  return [
    `procs=$(pgrep -f ${pat} | wc -l | tr -d ' ')`,
    `files=$(${files} | wc -l | tr -d ' ')`,
    `echo "LEFT procs=$procs files=$files"`,
    `${files} | head -10`,
    `true`,
  ].join("\n");
}

export const heartbeatFile = (runId: SafeId) => `${runDir(runId)}/run.json`;

// The warden: one per host and run. If the runner stops touching run.json
// (laptop asleep or dead, ssh dropped, runner killed with SIGKILL), the warden
// stops every process of the run, removes every file of the run, and exits.
// It is a child of the run like every node: no launchd, systemd or cron.
// Its command line holds the run folder, so the normal cleanup stops it too.
export function wardenScript(runId: SafeId, staleSecs: number, checkSecs = 30): string {
  const pat = q(runPattern(runId));
  const hb = heartbeatFile(runId);
  return [
    `while :; do`,
    `  sleep ${checkSecs}`,
    `  age=$(perl -e 'my @s = stat shift; print @s ? time - $s[9] : 999999' ${hb})`,
    `  [ "$age" -gt ${staleSecs} ] || continue`,
    `  for p in $(pgrep -f ${pat}); do [ "$p" = "$$" ] || kill -TERM "$p" 2>/dev/null; done`,
    `  sleep 10`,
    `  for p in $(pgrep -f ${pat}); do [ "$p" = "$$" ] || kill -9 "$p" 2>/dev/null; done`,
    `  sleep 1`,
    `  ${leftoverFind(runId)} | while IFS= read -r f; do rm -rf "$f"; rmdir "$(dirname "$f")" 2>/dev/null; done`,
    `  rm -rf ${runDir(runId)}`,
    `  exit 0`,
    `done`,
  ].join("\n");
}

// Write the warden script into the run folder and start it detached, with
// the same life limit as a node.
export function startWarden(runId: SafeId, staleSecs: number, ttlSecs: number): string {
  const file = `${runDir(runId)}/warden.sh`;
  return [
    mkRunDir(runId),
    `touch ${heartbeatFile(runId)}`,
    `cat > ${file} <<'AGT_WARDEN'\n${wardenScript(runId, staleSecs)}\nAGT_WARDEN`,
    `perl -MPOSIX -e 'POSIX::setsid(); alarm(shift @ARGV); exec @ARGV' ${Math.max(60, Math.floor(ttlSecs))} sh ${file} </dev/null >/dev/null 2>&1 &`,
    `echo WARDEN`,
  ].join("\n");
}

export const touchHeartbeat = (runId: SafeId) => `touch ${heartbeatFile(runId)} && echo BEAT`;

// The soak sampler: one per host and run, a child of the run like a node.
// Every `everySecs` it writes 1 JSON line per daemon of the run to
// samples.jsonl: cpu %, rss, fd count, thread count, and the peers answer.
// Ported from the resident runbook sampler, with its RSS kill guard: a
// daemon over `rssKillKb` gets SIGTERM, then SIGKILL, and a line in kills.log.
export function samplerScript(runId: SafeId, bin: string, gossip: GossipId, everySecs: number, rssKillKb: number): string {
  const dir = runDir(runId);
  const pat = q(runPattern(runId));
  return [
    `while :; do`,
    `  ts=$(${NOW_MS})`,
    `  for p in $(pgrep -f ${pat}); do`,
    `    a=$(ps -o args= -p "$p" 2>/dev/null)`,
    `    case "$a" in "sh "*|perl*|"") continue ;; *agent-gossip*) ;; *) continue ;; esac`,
    `    nick=$(printf '%s\\n' "$a" | sed -n 's/.*--nickname \\([^ ]*\\).*/\\1/p')`,
    `    set -- $(ps -o pcpu=,rss= -p "$p" 2>/dev/null)`,
    `    cpu=\${1:-0}; rss=\${2:-0}`,
    `    if [ -d /proc/"$p"/fd ]; then fd=$(ls /proc/"$p"/fd 2>/dev/null | wc -l | tr -d ' '); th=$(awk '/^Threads:/ {print $2}' /proc/"$p"/status 2>/dev/null)`,
    `    else fd=$(lsof -p "$p" 2>/dev/null | tail -n +2 | wc -l | tr -d ' '); th=$(ps -M -p "$p" 2>/dev/null | tail -n +2 | wc -l | tr -d ' '); fi`,
    `    peers=$(${bin} peers --gossip ${gossip} --nickname "$nick" 2>/dev/null | tr -d '\\n')`,
    `    printf '{"ts":%s,"nick":"%s","pid":%s,"cpu":%s,"rss_kb":%s,"fd":%s,"threads":%s,"peers":%s}\\n' "$ts" "$nick" "$p" "$cpu" "$rss" "\${fd:-0}" "\${th:-0}" "\${peers:-null}" >> ${dir}/samples.jsonl`,
    `    if [ "$rss" -gt ${rssKillKb} ]; then`,
    `      echo "$ts KILL reason=rss pid=$p nick=$nick rss_kb=$rss" >> ${dir}/kills.log`,
    `      kill -TERM "$p" 2>/dev/null; sleep 5`,
    `      kill -0 "$p" 2>/dev/null && { echo "$ts KILL9 pid=$p (survived SIGTERM)" >> ${dir}/kills.log; kill -9 "$p" 2>/dev/null; }`,
    `    fi`,
    `  done`,
    `  sleep ${everySecs}`,
    `done`,
  ].join("\n");
}

export function startSampler(runId: SafeId, bin: string, gossip: GossipId, everySecs: number, rssKillKb: number, ttlSecs: number): string {
  const file = `${runDir(runId)}/sampler.sh`;
  return [
    `cat > ${file} <<'AGT_SAMPLER'\n${samplerScript(runId, bin, gossip, everySecs, rssKillKb)}\nAGT_SAMPLER`,
    `perl -MPOSIX -e 'POSIX::setsid(); alarm(shift @ARGV); exec @ARGV' ${Math.max(60, Math.floor(ttlSecs))} sh ${file} </dev/null >/dev/null 2>${runDir(runId)}/sampler.err &`,
    `echo SAMPLER`,
  ].join("\n");
}

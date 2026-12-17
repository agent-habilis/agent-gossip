// Pure builders for the sh scripts that run on a host. No I/O here, so the
// unit tests can check every pattern and every quote.
import type { GossipId, SafeId } from "../ids/ids.ts";
import { q } from "../shell/shell.ts";

// All runs of one user live under one parent on each host: per uid, so that two users of a host do
// not lock each other out, and so that the parent can be checked to be the user's own (mkRunDir).
// Shell text, not a path: the host's sh expands the uid, in every script, with nothing to set first.
// The run folder (not only the parent) must be mode 700, see mkRunDir.
export const RUNS_ROOT = "/tmp/agent-gossip-tests-$(id -u)";
export const runDir = (runId: SafeId) => `${RUNS_ROOT}/${runId}`;
export const stateFile = (runId: SafeId, nick: SafeId) => `${runDir(runId)}/${nick}.json`;

// The folder of the run that a reset between the cases of a scenario keeps: the agent-gossip under
// test, host.ts, and the warden with its heartbeat. A reset removes the run folder; only the end of
// the run removes this one. The agent-gossip here is the build copied to the host, or a link to the
// one the run tests in place (--local, --installed): every command of the run then starts from a path
// of the run, and the run pattern finds it.
export const keepDir = (runId: SafeId) => `${RUNS_ROOT}/${runId}-bin`;
export const binFile = (runId: SafeId) => `${keepDir(runId)}/agent-gossip`;

// What the host had before the run, so that the end of the run leaves it so:
// the suite's parent folder and agent-gossip's runtime folder.
export type Found = { root: boolean; base: boolean };
// The runtime base of agent-gossip, as agent-gossip picks it (runtime_base_with): an absolute
// AGENT_GOSSIP_RUNTIME_DIR, else /tmp/agent-gossip-<uid>. agent-gossip ignores a relative one, and
// so must the suite: it would search, and rmdir in, the folder the script runs in. Quoted: the
// variable can hold a space. The `(pattern)` form of case: a bare `)` would end the $( early.
const BASE = `"$(case "\${AGENT_GOSSIP_RUNTIME_DIR:-}" in (/*) printf '%s' "$AGENT_GOSSIP_RUNTIME_DIR" ;; (*) printf '/tmp/agent-gossip-%s' "$(id -u)" ;; esac)"`;

// Run folders as ps shows them, the uid expanded. `[/]` keeps a pattern from matching the sh that
// runs pgrep. BRE and ERE read it the same, so grep and pgrep take it alike.
const ROOT_PATTERN = "[/]tmp/agent-gossip-tests-[0-9]*";

// A pgrep/pkill -f pattern for one node. The `[/]` keeps the pattern from
// matching the sh that runs pgrep. The `[.]json` suffix keeps node n1 from
// matching n10.
export function nodePattern(runId: SafeId, nick: SafeId): string {
  return `${ROOT_PATTERN}/${runId}/${nick}[.]json`;
}

// Every process of the run: in the run folder (nodes, sampler) or the kept folder (warden, commands).
export function runPattern(runId: SafeId): string {
  return `${ROOT_PATTERN}/${runId}[/-]`;
}

export const ANY_RUN_PATTERN = `${ROOT_PATTERN}/r[0-9a-z-]*/`;

// The argument every script of the scenario's work runs under (sh -s <marker>), so that it shows in
// ps. Aborting a call over ssh ends only the ssh client here: the host's sh may have read the whole
// script and go on, starting nodes behind the cleanup. Its command line is otherwise only `sh -s`.
// The cleanup scripts run without it, so they never match themselves.
export const workMarker = (runId: SafeId) => `agt-work-${runId}`;
const workPattern = (runId: SafeId) => `[a]gt-work-${runId}`;

// Every script starts with this, so the builders below can call the host's bun. Exported: the
// warden and sampler files run in a child sh, and the supervisor runs them.
// A path as one word of a host script: quoted, so that a space in it (a
// checkout under "My Projects") stays one word. A leading `$HOME/` or RUNS_ROOT stays outside the
// quotes so that the host's sh expands it.
export function shellPath(p: string): string {
  if (p.startsWith("$HOME/")) return `"$HOME"/${q(p.slice("$HOME/".length))}`;
  if (p.startsWith(`${RUNS_ROOT}/`)) return `${RUNS_ROOT}/${q(p.slice(RUNS_ROOT.length + 1))}`;
  return q(p);
}

// `ready` runs the update check, and the suite reaches nothing outside the hosts it runs on. Every
// script exports the opt-out, so no agent-gossip a script starts can reach agent-gossip.com.
const OFFLINE = "AGENT_GOSSIP_NO_UPDATE_CHECK=1; export AGENT_GOSSIP_NO_UPDATE_CHECK\n";

// `binDir` is the folder of the agent-gossip the run tests. It goes first on PATH, so that whatever
// runs a bare `agent-gossip` during the run (a child, a skill) gets that build, not one the host has
// installed.
export function withBun(bun: string, script: string, binDir?: string): string {
  const path = binDir === undefined ? "" : `PATH=${shellPath(binDir)}:"$PATH"; export PATH\n`;
  return `AGT_BUN=${shellPath(bun)}; export AGT_BUN\n${OFFLINE}${path}${script}`;
}

const BUN = `"$AGT_BUN"`;

// lib/host/host.ts, copied into the kept folder by startWarden.
export const hostTs = (runId: SafeId) => `${keepDir(runId)}/host.ts`;
const host = (runId: SafeId) => `${BUN} ${hostTs(runId)}`;

// Current time in ms on the host: macOS `date` has no %N. Inline, not host.ts: the preflight and the
// clock offset run before the run folder exists.
export const NOW_MS = `${BUN} -e 'process.stdout.write(String(Date.now()))'`;

export const sha256 = (runId: SafeId, file: string) => `${host(runId)} sha256 ${file}`;

// An option may be undefined: scenarios pass their CLI options through as they are.
export type DaemonArgs = {
  verb: "create" | "join";
  gossip?: GossipId | undefined; // join only
  nick: SafeId;
  lookup?: string | undefined; // create only
  transport?: string | undefined; // create only
  relayUrl?: string | undefined; // create only
  maxConnections?: number | undefined;
  name?: SafeId | undefined; // create only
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
  // The args go unquoted into the script, so each one must be free of shell
  // characters. This also keeps `ps` lines readable.
  for (const x of out) if (!/^[A-Za-z0-9,.:\/_-]+$/.test(x)) throw new Error(`unsafe daemon arg ${JSON.stringify(x)}`);
  return out;
}

// Remove one run folder, again until it is gone. Any agent-gossip start on the
// host sweeps the shared registry in /tmp/agent-gossip-<uid> and recreates
// <nick>.key.lock for each dead member it lists, ours too. One that lands while
// rm empties the folder makes the last rmdir fail. Once the folder is gone, the
// sweep cannot recreate it (it needs the parent folder).
function removeDir(dir: string): string {
  return `i=0; while [ -e ${dir} ] && [ $i -lt 5 ]; do rm -rf ${dir} 2>/dev/null; [ -e ${dir} ] && sleep 1; i=$((i+1)); done`;
}

// The parent of the runs is the user's own folder, not a link: /tmp is open to every user, and a link
// planted there would point the mkdir, the chmod and every rm of the suite into another folder.
export const ROOT_OK = `[ -d ${RUNS_ROOT} ] && [ ! -L ${RUNS_ROOT} ] && [ -O ${RUNS_ROOT} ]`;

// The run folders must be mode 700: agent-gossip refuses a state folder that other users can write,
// and the umask of some hosts gives 775.
export function mkRunDir(runId: SafeId): string {
  const dirs = `${runDir(runId)} ${keepDir(runId)}`;
  return `{ [ -e ${RUNS_ROOT} ] || [ -L ${RUNS_ROOT} ] || mkdir -m 700 ${RUNS_ROOT}; } && ${ROOT_OK} && mkdir -p ${dirs} && chmod 700 ${RUNS_ROOT} ${dirs}`;
}

const lifeSecs = (ttlSecs: number) => Math.max(60, Math.floor(ttlSecs));

// Start one daemon, detached, under a host.ts supervisor with a life limit (see host.ts). The
// supervisor's command line holds the state file too, so the node and run patterns match it.
export function startNode(bin: string, runId: SafeId, args: DaemonArgs, ttlSecs: number): string {
  const dir = runDir(runId);
  const daemon = [shellPath(bin), ...daemonArgs(args), "--state-file", stateFile(runId, args.nick)].join(" ");
  return `${host(runId)} start ${lifeSecs(ttlSecs)} ${daemon} </dev/null >/dev/null 2>${dir}/${args.nick}.err`;
}

// How long a warden or a sampler must run before host.ts start confirms it: a script that cannot
// start (a missing file, a bad line) has ended by then. The stderr of a failed launch goes on to the
// caller, which puts it in its error.
const CONFIRM_MS = 500;

// A `case` arm that skips a supervisor, whose command line also holds the pattern.
const SUPERVISOR = `*"host.ts supervise "*`;

// Print `READY <nick> <ready json>` or `NOTREADY <nick> <tail of stderr>`.
export function readyNode(bin: string, runId: SafeId, nick: SafeId): string {
  const dir = runDir(runId);
  return (
    `if out=$(${shellPath(bin)} ready --state-file ${stateFile(runId, nick)} 2>&1); then ` +
    `printf 'READY %s %s\\n' ${nick} "$(printf '%s' "$out" | tail -n 1)"; ` +
    `else printf 'NOTREADY %s %s\\n' ${nick} "$(tail -c 300 ${dir}/${nick}.err 2>/dev/null | tr '\\n' ' ')"; fi`
  );
}

// One JSON line per node: {"nick","at","peers","topo"}.
export function snapshotNode(bin: string, gossip: GossipId, nick: SafeId): string {
  return (
    `p=$(${shellPath(bin)} peers --gossip ${gossip} --nickname ${nick} 2>/dev/null); ` +
    `t=$(${shellPath(bin)} topology --gossip ${gossip} --nickname ${nick} 2>/dev/null); ` +
    `printf '{"nick":"%s","at":%s,"peers":%s,"topo":%s}\\n' ${nick} "$(${NOW_MS})" "\${p:-null}" "\${t:-null}"`
  );
}

// One JSON line per node: {"nick","at","events"}. Only one reader per node:
// poll moves a cursor per nickname.
export function pollNode(bin: string, gossip: GossipId, nick: SafeId): string {
  return (
    `e=$(${shellPath(bin)} poll --gossip ${gossip} --nickname ${nick} 2>/dev/null); ` +
    `printf '{"nick":"%s","at":%s,"events":%s}\\n' ${nick} "$(${NOW_MS})" "\${e:-[]}"`
  );
}

// The body is `<prefix>:<send time in ms on the sender host>`, so latency
// uses host clocks, not the ssh round trip.
function stampedText(prefix: string): string {
  return `${q(prefix + ":")}"$(${NOW_MS})"`;
}

export function sendBroadcast(bin: string, gossip: GossipId, nick: SafeId, prefix: string): string {
  return `${shellPath(bin)} a2a broadcast --gossip ${gossip} --nickname ${nick} --text ${stampedText(prefix)} >/dev/null 2>&1 && echo SENT || echo SENDFAIL`;
}

export function sendMsg(bin: string, gossip: GossipId, nick: SafeId, to: SafeId, prefix: string): string {
  return `${shellPath(bin)} a2a msg --gossip ${gossip} --nickname ${nick} --to ${to} --text ${stampedText(prefix)} >/dev/null 2>&1 && echo SENT || echo SENDFAIL`;
}

// Signal the daemon of one node, then wait, then SIGKILL what is left.
// `leave` does not find a daemon started with --state-file (agent-gossip
// 0.16.0), so the suite signals the process. The `case` skips the supervisor:
// the daemon gets the signal, and the supervisor exits after it.
export function stopNode(runId: SafeId, nick: SafeId, signal: "TERM" | "KILL", waitSecs = 10): string {
  const pat = q(nodePattern(runId, nick));
  return [
    `for p in $(pgrep -f ${pat}); do`,
    `  case "$(ps -o args= -p "$p" 2>/dev/null)" in ${SUPERVISOR}) ;; *agent-gossip*) kill -${signal} "$p" 2>/dev/null ;; esac`,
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
// The runtime folder of agent-gossip on the host: shared with every other
// agent-gossip of the same user, so the suite removes only names of its runs.
const RUNTIME_DIRS = BASE;

// A name of one run: `<nick>.*` in a mesh folder (socket, log, chunks), and
// `<mesh prefix>-<nick>.lock` in locks/, the daemon registry. The engine
// keeps a registry file after its daemon ends, until the runtime folder goes.
const namedFor = (glob: string) => `\\( -name ${q(`${glob}*`)} -o -name ${q(`*-${glob}*`)} \\)`;

function leftoverFind(runId: SafeId): string {
  return `find ${RUNTIME_DIRS} -maxdepth 3 ${namedFor(`${runId}-`)} 2>/dev/null`;
}

// Any run id, as a find glob: r<12 digits>-<4 hex>.
const RUN_ID_GLOB = `r${"[0-9]".repeat(12)}-${"[0-9a-f]".repeat(4)}`;

// Stop every node of the run and remove all its files. Safe to run twice.
// `found` is given at the end of the run: then the build goes too, and the
// host gets back what it had. A reset between cases gives null.
// A reset keeps the warden: it guards the host between the cases too.
export function cleanupRun(runId: SafeId, found: Found | null): string {
  return [
    runPids(runId, found !== null),
    // The work scripts first: one still at work (its call was aborted) could start a node behind this.
    `pkill -9 -f ${q(workPattern(runId))} 2>/dev/null`,
    `kill -TERM $(run_pids) 2>/dev/null`,
    `i=0; while [ -n "$(run_pids)" ] && [ $i -lt 10 ]; do sleep 1; i=$((i+1)); done`,
    `kill -9 $(run_pids) 2>/dev/null; sleep 1`,
    `${leftoverFind(runId)} | while IFS= read -r f; do rm -rf "$f"; rmdir "$(dirname "$f")" 2>/dev/null; done`,
    // Only in the user's own parent folder: the cleanup also runs after a preflight that refused it.
    `if ${ROOT_OK}; then`,
    `  ${removeDir(runDir(runId))}`,
    ...(found ? [`  ${removeDir(keepDir(runId))}`] : []),
    `  ${dropClaim(runId)}`,
    `fi`,
    ...(found ? [restoreHost(found)] : []),
    `true`,
  ].join("\n");
}

// A sh function that prints the live pids of the run. Without `withWarden`, it spares the process
// group of the warden: host.ts start makes the supervisor a session leader, so the group holds the
// supervisor, the warden and its short `host.ts age` checks, and nothing else. A pid with no group
// left has exited since pgrep.
function runPids(runId: SafeId, withWarden: boolean): string {
  const pat = q(runPattern(runId));
  const pgid = `ps -o pgid= -p "$p" 2>/dev/null | tr -d ' '`;
  const warden = withWarden
    ? `w=`
    : `w=$(for p in $(pgrep -f ${q(`${ROOT_PATTERN}/${runId}-bin/warden[.]sh`)}); do ${pgid}; done)`;
  return `run_pids() { ${warden}; for p in $(pgrep -f ${pat}; pgrep -f ${q(workPattern(runId))}); do g=$(${pgid}); [ -n "$g" ] || continue; [ -n "$w" ] && printf '%s\\n' "$w" | grep -qx "$g" && continue; echo "$p"; done; }`;
}

// Print `LEFT procs=<n> files=<n>` and the names of what is left. With
// `found` (the end of the run), also the build and a folder the run made.
export function leftovers(runId: SafeId, found: Found | null): string {
  const list = [
    leftoverFind(runId),
    `[ -e ${runDir(runId)} ] && echo ${runDir(runId)}`,
    ...(found
      ? [
          `[ -e ${keepDir(runId)} ] && echo ${keepDir(runId)}`,
          `[ "$(cat ${claimFile} 2>/dev/null)" = ${runId} ] && echo ${claimFile}`,
          found.root ? "" : `dirs_only ${RUNS_ROOT}`,
          found.base ? "" : `dirs_only ${BASE}`,
        ]
      : []),
  ].filter(Boolean);
  const names = `{ ${list.join("; ")}; }`;
  return [
    dirsOnly,
    runPids(runId, found !== null),
    `procs=$(run_pids | wc -l | tr -d ' ')`,
    `files=$(${names} | wc -l | tr -d ' ')`,
    `echo "LEFT procs=$procs files=$files"`,
    `for p in $(run_pids | head -5); do ps -o pid=,args= -p "$p"; done`,
    `${names} | head -5`,
    `true`,
  ].join("\n");
}

// Stop every suite run on the host, even one from a dead controller.
// Files of earlier runs that are over: a run id with no run folder and no
// process. A run that still goes keeps both, so it is never touched, and the
// other agent-gossip of the user never have a run id in their names.
// One name per line, read whole: a path can hold a space. The loop runs in a subshell, so it prints
// a line per file it removes and the count is taken outside.
export function removeStaleRuns(): string {
  return [
    `n=$(find ${RUNTIME_DIRS} -maxdepth 3 ${namedFor(`${RUN_ID_GLOB}-`)} 2>/dev/null | while IFS= read -r f; do`,
    `  id=$(basename "$f" | grep -oE 'r[0-9]{12}-[0-9a-f]{4}' | head -n 1)`,
    `  [ -n "$id" ] || continue`,
    `  { [ -e ${RUNS_ROOT}/"$id" ] || [ -e ${RUNS_ROOT}/"$id"-bin ]; } && continue`,
    `  pgrep -f "${ROOT_PATTERN}/$id[/-]" >/dev/null && continue`,
    `  rm -rf "$f"; rmdir "$(dirname "$f")" 2>/dev/null; echo x`,
    `done | wc -l | tr -d ' ')`,
    `echo "STALE $n"`,
  ].join("\n");
}

// Not knowing what the host had, it removes the empty folders of the runtime base: agent-gossip makes
// them again on its next start, and rmdir leaves any folder with a file in it.
export function cleanupAllRuns(): string {
  const pat = q(ANY_RUN_PATTERN);
  return [
    `pkill -TERM -f ${pat} 2>/dev/null; sleep 2; pkill -9 -f ${pat} 2>/dev/null; sleep 1`,
    `find ${RUNTIME_DIRS} -maxdepth 3 ${namedFor(`${RUN_ID_GLOB}-`)} 2>/dev/null | while IFS= read -r f; do rm -rf "$f"; rmdir "$(dirname "$f")" 2>/dev/null; done`,
    `if ${ROOT_OK}; then`,
    `  for d in ${RUNS_ROOT}/r*; do [ -d "$d" ] && { ${removeDir(`"$d"`)}; }; done`,
    `  rm -f ${RUNS_ROOT}/.claim`,
    // Only the suite uses it, so an empty one goes too.
    `  rmdir ${RUNS_ROOT} 2>/dev/null`,
    `elif [ -e ${RUNS_ROOT} ] || [ -L ${RUNS_ROOT} ]; then echo "NOTOWN ${RUNS_ROOT}"; fi`,
    `find ${BASE} -maxdepth 2 -depth -type d -empty -exec rmdir {} \\; 2>/dev/null`,
    `echo CLEAN`,
  ].join("\n");
}

// Where agent-gossip and bun are on a host whose hosts.json entry leaves them
// out. ssh runs a plain sh, whose PATH often misses both, so this also asks the
// user's login shell and then looks in the usual install folders. Prints `BIN
// <path>`, `BUN <path>` (empty when nothing was found), and `OS`/`ARCH` from
// uname, which pick the build the host gets.
export function findTools(): string {
  return [
    `found() { case "$1" in /*) [ -x "$1" ] && printf '%s' "$1" ;; esac; }`,
    `find_tool() {`,
    `  p=$(found "$(command -v "$1" 2>/dev/null)")`,
    `  [ -n "$p" ] || p=$(found "$("\${SHELL:-/bin/sh}" -lc "command -v $1" </dev/null 2>/dev/null | tail -n 1)")`,
    `  if [ -z "$p" ]; then`,
    `    for d in /opt/homebrew/bin /home/linuxbrew/.linuxbrew/bin /usr/local/bin "$HOME/.cargo/bin" "$HOME/.bun/bin" "$HOME/.local/bin"; do`,
    `      [ -x "$d/$1" ] && { p="$d/$1"; break; }`,
    `    done`,
    `  fi`,
    `  printf '%s' "$p"`,
    `}`,
    `echo "BIN $(find_tool agent-gossip)"`,
    `echo "BUN $(find_tool bun)"`,
    `echo "OS $(uname -s)"`,
    `echo "ARCH $(uname -m)"`,
  ].join("\n");
}

const claimFile = `${RUNS_ROOT}/.claim`;

// A claim killed while it held the lock leaves it: the run removes its own, by the run id in it.
const dropClaim = (runId: SafeId) => `[ "$(cat ${claimFile} 2>/dev/null)" = ${runId} ] && rm -f ${claimFile}`;

// Take the host for one run: check that no other run is on it, and make the run's folders, as one
// step. The check and the mkdir alone let two runs that start together both find the host free.
// The lock around them is the file .claim, made by the shell with noclobber (set -C), which opens
// it O_EXCL: the shell does it, so it holds whatever coreutils the host has. (mkdir was the lock,
// and the Rust coreutils of Ubuntu 26.04 let two racing mkdirs of one folder both succeed.) Held for
// a few ms, so a lock older than a minute is from a claim that was killed, and the next claim takes it
// over. With `force`, a run takes a host that another run uses. Prints `CLAIM ok`, `CLAIM busy
// <runs>`, `CLAIM bad` (the parent is a link or another user's) or `CLAIM locked`.
export function claimHost(runId: SafeId, force: boolean): string {
  const lock = claimFile;
  return [
    `mkdir -m 700 ${RUNS_ROOT} 2>/dev/null; ${ROOT_OK} || { echo "CLAIM bad"; exit 0; }`,
    `i=0; until ( set -C; printf '%s\\n' ${runId} > ${lock} ) 2>/dev/null; do`,
    `  [ -n "$(find ${lock} -mmin +1 2>/dev/null)" ] && rm -f ${lock} && continue`,
    `  i=$((i+1)); [ $i -ge 10 ] && { echo "CLAIM locked"; exit 0; }; sleep 1`,
    `done`,
    `busy=$( { ls -d ${RUNS_ROOT}/r* /tmp/mx 2>/dev/null; } | tr '\\n' ' ')`,
    `if ${force ? "true" : `[ -z "$busy" ]`}; then ${mkRunDir(runId)} && echo "CLAIM ok"; else echo "CLAIM busy $busy"; fi`,
    `rm -f ${lock}`,
  ].join("\n");
}

// Facts the run needs before it starts. One `KEY value` line each.
export function preflight(): string {
  return [
    `echo "BUN $(${BUN} --version 2>/dev/null || echo no)"`,
    `echo "ROOT $(if ${ROOT_OK}; then echo yes; elif [ -e ${RUNS_ROOT} ] || [ -L ${RUNS_ROOT} ]; then echo bad; else echo no; fi)"`,
    `echo "BASE $([ -e ${BASE} ] && echo yes || echo no)"`,
    `echo "DISK $(df -P /tmp | awk 'NR==2 {print $5}')"`,
    `echo "NOW $(${NOW_MS})"`,
  ].join("\n");
}

// Facts of the agent-gossip that the run tests, once it is on the host.
export function toolFacts(bin: string): string {
  return [
    `echo "VERSION $(${shellPath(bin)} --version 2>/dev/null | head -n 1)"`,
    `echo "RELAYURL $(${shellPath(bin)} create --help 2>/dev/null | grep -q -- '--relay-url' && echo yes || echo no)"`,
  ].join("\n");
}

// The host end of a copy: gzip comes in on stdin (Transport.send). The .part
// name keeps a broken copy from looking like a build.
export function receiveBinary(runId: SafeId): string {
  const file = binFile(runId);
  return `umask 077 && ${mkRunDir(runId)} && gunzip -c > ${file}.part && chmod 700 ${file}.part && mv ${file}.part ${file} && echo RECEIVED`;
}

// The agent-gossip that the run tests in place (--local, --installed), linked into the kept folder.
export function linkBinary(runId: SafeId, bin: string): string {
  return `${mkRunDir(runId)} && ln -sf ${shellPath(bin)} ${binFile(runId)} && echo LINKED`;
}

// Remove what the run made and the host did not have: the suite's parent
// folder, and the runtime folder of agent-gossip with its empty subfolders.
// rmdir removes only empty folders, so whatever another agent-gossip wrote
// meanwhile stays.
function restoreHost(found: Found): string {
  return [
    // Depth 2: a mesh folder or locks/, and a .chunks folder in a mesh folder.
    found.base ? "" : `find ${BASE} -maxdepth 2 -depth -type d -empty -exec rmdir {} \\; 2>/dev/null`,
    found.root ? "" : `rmdir ${RUNS_ROOT} 2>/dev/null`,
    `true`,
  ].filter(Boolean).join("\n");
}

// A folder the run made that holds nothing but folders: it is the run's.
const dirsOnly = `dirs_only() { [ -d "$1" ] && [ -z "$(find "$1" ! -type d 2>/dev/null | head -n 1)" ] && echo "$1"; }`;

// Run one agent-gossip command for a node. Print `T <host ms before> <host ms
// after>` and then the command output, so a step time uses the host clock. Its stderr stays apart:
// a warning line in the output would break the JSON a caller parses.
export function stampedCmd(bin: string, args: string[]): string {
  return [
    `s=$(${NOW_MS})`,
    // shellPath, not q: an arg can be a path of the run (an artifact file), whose uid sh expands.
    `out=$(${shellPath(bin)} ${args.map(shellPath).join(" ")}); rc=$?`,
    `printf 'T %s %s %s\\n' "$s" "$(${NOW_MS})" "$rc"`,
    `printf '%s\\n' "$out"`,
  ].join("\n");
}

// Leftovers of one node: its processes, and its files beside the state file
// and in the runtime folder. <nick>.err is the stderr file of the suite, not
// of agent-gossip, so it does not count.
export function nodeLeftovers(runId: SafeId, nick: SafeId): string {
  const pat = q(nodePattern(runId, nick));
  const files = `{ find ${RUNTIME_DIRS} -maxdepth 3 \\( -name ${q(`${nick}.*`)} -o -name ${q(`*-${nick}.lock`)} \\) 2>/dev/null; ls -d ${runDir(runId)}/${nick}.* 2>/dev/null | grep -v '[.]err$'; }`;
  return [
    `procs=$(pgrep -f ${pat} | wc -l | tr -d ' ')`,
    `files=$(${files} | wc -l | tr -d ' ')`,
    `echo "LEFT procs=$procs files=$files"`,
    `${files} | head -10`,
    `true`,
  ].join("\n");
}

export const heartbeatFile = (runId: SafeId) => `${keepDir(runId)}/run.json`;

// The warden: one per host and run. If the runner stops touching run.json
// (laptop asleep or dead, ssh dropped, runner killed with SIGKILL), the warden
// stops every process of the run, removes every file of the run, and exits.
// It is a child of the run like every node: no launchd, systemd or cron.
// Its command line holds the run folder, so the normal cleanup stops it too.
// It spares itself and its parent, the supervisor: a SIGTERM to the
// supervisor would stop the warden halfway through the cleanup.
export function wardenScript(runId: SafeId, staleSecs: number, found: Found, checkSecs = 30): string {
  const pat = q(runPattern(runId));
  const hb = heartbeatFile(runId);
  return [
    `while :; do`,
    `  sleep ${checkSecs}`,
    `  age=$(${host(runId)} age ${hb})`,
    `  [ "$age" -gt ${staleSecs} ] || continue`,
    // The work scripts first: one still at work could start a node after this loop.
    `  pkill -9 -f ${q(workPattern(runId))} 2>/dev/null`,
    `  for p in $(pgrep -f ${pat}); do [ "$p" = "$$" ] || [ "$p" = "$PPID" ] || kill -TERM "$p" 2>/dev/null; done`,
    `  sleep 10`,
    `  for p in $(pgrep -f ${pat}); do [ "$p" = "$$" ] || [ "$p" = "$PPID" ] || kill -9 "$p" 2>/dev/null; done`,
    `  sleep 1`,
    `  ${leftoverFind(runId)} | while IFS= read -r f; do rm -rf "$f"; rmdir "$(dirname "$f")" 2>/dev/null; done`,
    `  if ${ROOT_OK}; then ${removeDir(runDir(runId))}; ${removeDir(keepDir(runId))}; ${dropClaim(runId)}; fi`,
    `  ${restoreHost(found).split("\n").join("\n  ")}`,
    `  exit 0`,
    `done`,
  ].join("\n");
}

// Write host.ts and the warden script into the kept folder, and start the
// warden detached, with a life limit. The warden is the first process of a
// run, so this is where host.ts reaches the host.
export function startWarden(runId: SafeId, staleSecs: number, ttlSecs: number, hostSource: string, found: Found): string {
  if (hostSource.split("\n").includes("AGT_HOST")) throw new Error("host.ts holds the heredoc delimiter AGT_HOST");
  const file = `${keepDir(runId)}/warden.sh`;
  // WARDEN only when every step worked: the cluster takes it as a running warden.
  return [
    `${mkRunDir(runId)} || exit 1`,
    `touch ${heartbeatFile(runId)} || exit 1`,
    `cat > ${hostTs(runId)} <<'AGT_HOST' || exit 1\n${hostSource}\nAGT_HOST`,
    `cat > ${file} <<'AGT_WARDEN' || exit 1\n${wardenScript(runId, staleSecs, found)}\nAGT_WARDEN`,
    `${host(runId)} start --confirm-ms ${CONFIRM_MS} ${lifeSecs(ttlSecs)} sh ${file} </dev/null >/dev/null 2>${keepDir(runId)}/warden.err || { cat ${keepDir(runId)}/warden.err >&2; exit 1; }`,
    `echo WARDEN`,
  ].join("\n");
}

// From inside the kept folder: a `touch` with the path in its command line would match the run
// pattern, and a cleanup at that moment would count it as a leftover. Once the folder is gone, cd
// fails, and the beat makes no new file.
export const touchHeartbeat = (runId: SafeId) => `${ROOT_OK} && cd ${keepDir(runId)} && touch run.json && echo BEAT`;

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
    // Daemons only: a command of the run (this loop's own peers call, too) matches the pattern.
    `    case "$a" in ${SUPERVISOR}|"sh "*|"") continue ;; *agent-gossip*"--state-file "*) ;; *) continue ;; esac`,
    `    nick=$(printf '%s\\n' "$a" | sed -n 's/.*--nickname \\([^ ]*\\).*/\\1/p')`,
    `    set -- $(ps -o pcpu=,rss= -p "$p" 2>/dev/null)`,
    `    cpu=\${1:-0}; rss=\${2:-0}`,
    `    if [ -d /proc/"$p"/fd ]; then fd=$(ls /proc/"$p"/fd 2>/dev/null | wc -l | tr -d ' '); th=$(awk '/^Threads:/ {print $2}' /proc/"$p"/status 2>/dev/null)`,
    `    else fd=$(lsof -p "$p" 2>/dev/null | tail -n +2 | wc -l | tr -d ' '); th=$(ps -M -p "$p" 2>/dev/null | tail -n +2 | wc -l | tr -d ' '); fi`,
    `    peers=$(${shellPath(bin)} peers --gossip ${gossip} --nickname "$nick" 2>/dev/null | tr -d '\\n')`,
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
    `cat > ${file} <<'AGT_SAMPLER' || exit 1\n${samplerScript(runId, bin, gossip, everySecs, rssKillKb)}\nAGT_SAMPLER`,
    `${host(runId)} start --confirm-ms ${CONFIRM_MS} ${lifeSecs(ttlSecs)} sh ${file} </dev/null >/dev/null 2>${runDir(runId)}/sampler.err || { cat ${runDir(runId)}/sampler.err >&2; exit 1; }`,
    `echo SAMPLER`,
  ].join("\n");
}

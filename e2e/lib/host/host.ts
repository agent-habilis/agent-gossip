// Runs on a test host, under that host's bun. The controller copies this file into the run folder
// (startWarden), so a host needs nothing but bun and agent-gossip. Only node: and Bun APIs: no import
// of the suite, which is not on the host.
//
//   bun host.ts start <ttl secs> <cmd> [args...]   start cmd detached, with a life limit
//   bun host.ts age <file>                          seconds since the file changed, 999999 if missing
//   bun host.ts sha256 <file>                       hex SHA-256 of the file
import { spawn } from "node:child_process";
import { statSync } from "node:fs";

const KILL_GRACE_MS = 10_000;

// `start` spawns `supervise` in a new session (detached is setsid) and exits, so the caller's ssh
// channel closes and neither an ssh hangup nor a Ctrl-C on the controller reaches the run. Only the
// controller's cleanup, the warden, or the life limit stop it.
function start(args: string[]): void {
  const child = spawn(process.execPath, [import.meta.path, "supervise", ...args], { detached: true, stdio: "inherit" });
  child.on("spawn", () => {
    child.unref();
    process.exit(0);
  });
  child.on("error", (err) => {
    console.error(`start: ${err.message}`);
    process.exit(1);
  });
}

// The parent of cmd for its whole life. agent-gossip quits when its parent exits, so killing the
// supervisor also stops the daemon. After ttl seconds, SIGTERM, then SIGKILL: this stops an orphan
// when the controller dies before its cleanup. A SIGTERM to the supervisor goes on to cmd.
function supervise([ttlText, cmd, ...rest]: string[]): void {
  const ttlSecs = Number(ttlText);
  if (!cmd || !Number.isFinite(ttlSecs) || ttlSecs <= 0) {
    console.error("usage: host.ts start <ttl secs> <cmd> [args...]");
    process.exit(2);
  }
  const child = spawn(cmd, rest, { stdio: "inherit" });
  for (const signal of ["SIGTERM", "SIGINT"] as const) process.on(signal, () => child.kill(signal));
  const limit = setTimeout(() => {
    child.kill("SIGTERM");
    setTimeout(() => child.kill("SIGKILL"), KILL_GRACE_MS).unref();
  }, ttlSecs * 1000);
  child.on("exit", (code) => {
    clearTimeout(limit);
    process.exit(code ?? 1);
  });
  child.on("error", (err) => {
    console.error(`supervise: ${cmd}: ${err.message}`);
    process.exit(127);
  });
}

function age([file]: string[]): void {
  let secs = 999999;
  try {
    secs = Math.floor((Date.now() - statSync(file!).mtimeMs) / 1000);
  } catch {}
  console.log(secs);
}

async function sha256([file]: string[]): Promise<void> {
  const hasher = new Bun.CryptoHasher("sha256");
  for await (const chunk of Bun.file(file!).stream()) hasher.update(chunk);
  console.log(hasher.digest("hex"));
}

const [command, ...args] = process.argv.slice(2);
switch (command) {
  case "start":
    start(args);
    break;
  case "supervise":
    supervise(args);
    break;
  case "age":
    age(args);
    break;
  case "sha256":
    await sha256(args);
    break;
  default:
    console.error(`host.ts: unknown command ${JSON.stringify(command)}`);
    process.exit(2);
}

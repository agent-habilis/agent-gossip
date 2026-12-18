// Only node: and Bun APIs: startWarden copies this one file to the host, and the rest of the suite
// is not there.
import { spawn } from "node:child_process";
import { closeSync, statSync, writeSync } from "node:fs";

const KILL_GRACE_MS = 10_000;

// `start` spawns `supervise` in a new session (detached is setsid) and exits, so the caller's ssh
// channel closes and neither an ssh hangup nor a Ctrl-C on the controller reaches the run. Only the
// controller's cleanup, the warden, or the life limit stop it.
//
// It exits 0 only once the supervisor confirms, on fd 3, that cmd started and, with --confirm-ms,
// that cmd still runs that long after: a warden or a sampler that dies at once must not pass for a
// running one. A supervisor that does not confirm in time is stopped, with its cmd.
const CONFIRM_DEADLINE_MS = 15_000;

function start(args: string[]): void {
  let confirmMs = 0;
  if (args[0] === "--confirm-ms") {
    confirmMs = Number(args[1]);
    args = args.slice(2);
  }
  const child = spawn(process.execPath, [import.meta.path, "supervise", String(confirmMs), ...args], {
    detached: true,
    stdio: ["inherit", "inherit", "inherit", "pipe"],
  });
  const fail = (why: string) => {
    console.error(`start: ${why}`);
    try {
      process.kill(-child.pid!, "SIGKILL");
    } catch {}
    process.exit(1);
  };
  const deadline = setTimeout(() => fail(`no confirmation from the supervisor in ${CONFIRM_DEADLINE_MS} ms`), CONFIRM_DEADLINE_MS + confirmMs);
  let answer = "";
  const confirm = child.stdio[3] as NodeJS.ReadableStream;
  confirm.on("data", (chunk) => (answer += String(chunk)));
  confirm.on("end", () => {
    clearTimeout(deadline);
    if (answer.trim() !== "ok") fail(answer.trim() || "the supervisor ended before it confirmed");
    child.unref();
    process.exit(0);
  });
  child.on("error", (err) => fail(err.message));
}

// The parent of cmd for its whole life. agent-gossip quits when its parent exits, so killing the
// supervisor also stops the daemon. After ttl seconds, SIGTERM, then SIGKILL: this stops an orphan
// when the controller dies before its cleanup. A SIGTERM to the supervisor goes on to cmd.
function supervise([confirmText, ttlText, cmd, ...rest]: string[]): void {
  const confirmMs = Number(confirmText);
  const ttlSecs = Number(ttlText);
  // Once only: after the close, fd 3 can be reused by another file.
  let reported = false;
  const report = (text: string) => {
    if (reported) return;
    reported = true;
    try {
      writeSync(3, `${text}\n`);
      closeSync(3);
    } catch {}
  };
  if (!cmd || !Number.isFinite(ttlSecs) || ttlSecs <= 0 || !Number.isFinite(confirmMs) || confirmMs < 0) {
    report("usage: host.ts start [--confirm-ms MS] <ttl secs> <cmd> [args...]");
    process.exit(2);
  }
  // fd 3 is the confirmation channel only: cmd must not hold it open.
  const child = spawn(cmd, rest, { stdio: ["inherit", "inherit", "inherit", "ignore"] });
  let exited = false;
  for (const signal of ["SIGTERM", "SIGINT"] as const) process.on(signal, () => child.kill(signal));
  const limit = setTimeout(() => {
    child.kill("SIGTERM");
    setTimeout(() => child.kill("SIGKILL"), KILL_GRACE_MS).unref();
  }, ttlSecs * 1000);
  child.on("spawn", () => setTimeout(() => report(exited ? `${cmd} exited at once` : "ok"), confirmMs));
  child.on("exit", (code) => {
    exited = true;
    report(`${cmd} exited with ${code ?? "a signal"} before it was confirmed`);
    clearTimeout(limit);
    process.exit(code ?? 1);
  });
  child.on("error", (err) => {
    report(`${cmd}: ${err.message}`);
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

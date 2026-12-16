import path from "node:path";

// `uname -s` and `uname -m` on a host, or process.platform and process.arch on the controller, as
// one name: `darwin-aarch64`, `linux-x86_64`.
export function platformOf(os: string, arch: string): string {
  const system = os.toLowerCase();
  const machine = { arm64: "aarch64", x64: "x86_64", amd64: "x86_64" }[arch.toLowerCase()] ?? arch.toLowerCase();
  return `${system}-${machine}`;
}

export const controllerPlatform = () => platformOf(process.platform, process.arch);

export type BuildPlan = { command: string[]; output: string; env: Record<string, string> };

// The cargo command that builds agent-gossip for `platform` on this controller, and the file it
// writes, relative to the cargo target folder. A debug build: it compiles fast, and a run tests the
// tree, not its speed. The controller itself (--local) gets its native build. A Linux host gets
// `cargo task build --arch` (the pinned zig, glibc 2.31 floor) even from a Linux controller of the
// same platform: a native build links against the controller's glibc, which the host may not have.
export function buildPlan(platform: string, controller: string, local: boolean): BuildPlan {
  const linux = /^linux-(aarch64|x86_64)$/.exec(platform);
  if (local || (platform === controller && !linux)) {
    return { command: ["cargo", "build", "-p", "agent-gossip"], output: "debug/agent-gossip", env: {} };
  }
  if (linux) {
    const arch = linux[1]!;
    // No debug info: on Linux it sits inside the binary, 708 MB for a debug build (184 MB gzipped),
    // where macOS keeps it apart. Symbols stay, so a backtrace still names functions. Only this
    // target's folder sees the setting; the plain debug build of the controller keeps its cache.
    return {
      command: ["cargo", "task", "build", "--arch", arch],
      output: `${arch}-unknown-linux-gnu/debug/agent-gossip`,
      env: { CARGO_PROFILE_DEV_DEBUG: "0" },
    };
  }
  throw new Error(
    `cannot build agent-gossip for ${platform} on this ${controller} controller. ` +
      `Pass --installed to test the agent-gossip installed on each host`,
  );
}

// Build once for each platform, in turn (cargo locks the target folder anyway). Returns the absolute
// path of each build. cargo writes its progress to this terminal.
// Where cargo writes: CARGO_TARGET_DIR when set (relative to the repo root, as for cargo), else target/.
export function targetDir(repoRoot: string, env: Record<string, string | undefined> = process.env): string {
  const dir = env.CARGO_TARGET_DIR;
  return dir ? path.resolve(repoRoot, dir) : path.join(repoRoot, "target");
}

export async function buildAll(platforms: Iterable<string>, repoRoot: string, local: boolean): Promise<Map<string, string>> {
  const controller = controllerPlatform();
  const plans = [...new Set(platforms)].map((p) => [p, buildPlan(p, controller, local)] as const);
  const built = new Map<string, string>();
  for (const [platform, plan] of plans) {
    console.log(`building agent-gossip for ${platform}: ${plan.command.join(" ")}`);
    const proc = Bun.spawn(plan.command, {
      cwd: repoRoot,
      env: { ...process.env, ...plan.env },
      stdin: "ignore",
      stdout: "inherit",
      stderr: "inherit",
    });
    if ((await proc.exited) !== 0) {
      // The usual cause on a Mac: Homebrew's cargo first on PATH. It ignores rust-toolchain.toml and
      // has no std for another target ("can't find crate for `core`").
      const hint = plan.command.includes("--arch")
        ? ". A cross build needs rustup's cargo first on PATH, so that rust-toolchain.toml and `rustup target add` apply"
        : "";
      throw new Error(`build for ${platform} failed: ${plan.command.join(" ")}${hint}`);
    }
    built.set(platform, path.join(targetDir(repoRoot), plan.output));
  }
  return built;
}

export async function sha256File(file: string): Promise<string> {
  const hasher = new Bun.CryptoHasher("sha256");
  for await (const chunk of Bun.file(file).stream()) hasher.update(chunk);
  return hasher.digest("hex");
}

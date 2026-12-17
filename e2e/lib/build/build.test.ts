import { describe, expect, test } from "bun:test";
import { buildPlan, platformOf, targetDir } from "./build.ts";

describe("platformOf", () => {
  test("uname and node names give one platform name", () => {
    expect(platformOf("Darwin", "arm64")).toBe("darwin-aarch64");
    expect(platformOf("darwin", "arm64")).toBe("darwin-aarch64");
    expect(platformOf("Linux", "aarch64")).toBe("linux-aarch64");
    expect(platformOf("linux", "x64")).toBe("linux-x86_64");
    expect(platformOf("Linux", "x86_64")).toBe("linux-x86_64");
  });
});

const NATIVE = { command: ["cargo", "build", "-p", "agent-gossip"], output: "debug/agent-gossip", env: {} };
const linux = (arch: string) => ({
  command: ["cargo", "task", "build", "--arch", arch],
  output: `${arch}-unknown-linux-gnu/debug/agent-gossip`,
  env: { CARGO_PROFILE_DEV_DEBUG: "0" },
});

describe("buildPlan", () => {
  test("--local is the controller's native build", () => {
    expect(buildPlan("darwin-aarch64", "darwin-aarch64", true)).toEqual(NATIVE);
    expect(buildPlan("linux-x86_64", "linux-x86_64", true)).toEqual(NATIVE);
  });
  test("a Mac host like the controller gets the native build", () => {
    expect(buildPlan("darwin-aarch64", "darwin-aarch64", false)).toEqual(NATIVE);
  });
  test("a Linux host gets the portable build, even from a Linux controller of its platform", () => {
    expect(buildPlan("linux-aarch64", "darwin-aarch64", false)).toEqual(linux("aarch64"));
    expect(buildPlan("linux-x86_64", "linux-x86_64", false)).toEqual(linux("x86_64"));
  });
  test("a platform with no cross build points at --installed", () => {
    expect(() => buildPlan("darwin-x86_64", "darwin-aarch64", false)).toThrow(/--installed/);
    expect(() => buildPlan("freebsd-x86_64", "linux-x86_64", false)).toThrow(/--installed/);
  });
});

describe("targetDir", () => {
  test("CARGO_TARGET_DIR wins, relative to the repo root as for cargo", () => {
    expect(targetDir("/repo", {})).toBe("/repo/target");
    expect(targetDir("/repo", { CARGO_TARGET_DIR: "/tmp/t" })).toBe("/tmp/t");
    expect(targetDir("/repo", { CARGO_TARGET_DIR: "out" })).toBe("/repo/out");
  });
});

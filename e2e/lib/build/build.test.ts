import { describe, expect, test } from "bun:test";
import { buildPlan, platformOf } from "./build.ts";

describe("platformOf", () => {
  test("uname and node names give one platform name", () => {
    expect(platformOf("Darwin", "arm64")).toBe("darwin-aarch64");
    expect(platformOf("darwin", "arm64")).toBe("darwin-aarch64");
    expect(platformOf("Linux", "aarch64")).toBe("linux-aarch64");
    expect(platformOf("linux", "x64")).toBe("linux-x86_64");
    expect(platformOf("Linux", "x86_64")).toBe("linux-x86_64");
  });
});

describe("buildPlan", () => {
  test("the controller's own platform is a plain debug build", () => {
    expect(buildPlan("darwin-aarch64", "darwin-aarch64")).toEqual({
      command: ["cargo", "build", "-p", "agent-gossip"],
      output: "target/debug/agent-gossip",
      env: {},
    });
  });
  test("a Linux host is a cross build through cargo task", () => {
    expect(buildPlan("linux-aarch64", "darwin-aarch64")).toEqual({
      command: ["cargo", "task", "build", "--arch", "aarch64"],
      output: "target/aarch64-unknown-linux-gnu/debug/agent-gossip",
      env: { CARGO_PROFILE_DEV_DEBUG: "0" },
    });
  });
  test("a platform with no cross build points at --installed", () => {
    expect(() => buildPlan("darwin-x86_64", "darwin-aarch64")).toThrow(/--installed/);
    expect(() => buildPlan("freebsd-x86_64", "linux-x86_64")).toThrow(/--installed/);
  });
});

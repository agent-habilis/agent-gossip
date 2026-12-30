import { expect, test } from "bun:test";

const gate = (...features: string[]) =>
  Bun.spawnSync(["bun", `${import.meta.dir}/release-graph.ts`, ...features]);

test("the release build has no arbitrary", () => {
  expect(gate().exitCode).toBe(0);
}, 120_000);

test("a release build with the adversarial feature is red", () => {
  const run = gate("--features", "adversarial");

  expect(run.stderr.toString()).toContain("The release build gets `arbitrary`");
  expect(run.exitCode).toBe(1);
}, 120_000);

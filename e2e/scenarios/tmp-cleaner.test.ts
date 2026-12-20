import { describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { clean, restoredWithin } from "./tmp-cleaner.ts";

describe("clean", () => {
  // A find that cannot read a folder exits non-zero. An empty list would then pass the check that no
  // file of a live daemon was deleted.
  test("a find that fails throws, and gives no list", async () => {
    const base = mkdtempSync(path.join(tmpdir(), "tmp-cleaner-test-"));
    const shut = path.join(base, "shut");
    mkdirSync(shut);
    chmodSync(shut, 0o000);
    try {
      await expect(clean(base)).rejects.toThrow("find");
    } finally {
      chmodSync(shut, 0o700);
      rmSync(base, { recursive: true, force: true });
    }
  });
});

describe("restoredWithin", () => {
  // The run passed --period 60000 once into the limit, and a lock file back after 65 s passed "back within 10 s".
  test("a file back after the limit and 1 watch step fails, whatever the poll period of the run", () => {
    const back = new Map([["lock", 65_000], ["key", 400], ["run", 400]]);
    expect(restoredWithin(back, ["lock", "key", "run"], 10_000).pass).toBe(false);
  });

  test("a file back within the limit and 1 watch step passes, and a missing file fails", () => {
    const back = new Map([["state", 15_400]]);
    expect(restoredWithin(back, ["state"], 15_000)).toEqual({ pass: true, detail: "state 15400 ms" });
    expect(restoredWithin(back, ["log"], 15_000)).toEqual({ pass: false, detail: "log missing" });
  });
});

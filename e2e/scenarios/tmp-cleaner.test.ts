import { describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { clean } from "./tmp-cleaner.ts";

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

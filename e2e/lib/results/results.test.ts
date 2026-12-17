import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { Results, markdownTable, runDirName } from "./results.ts";

const roots: string[] = [];
function root(): string {
  const dir = mkdtempSync(path.join(tmpdir(), "e2e-results-"));
  roots.push(dir);
  return dir;
}
afterEach(() => {
  for (const dir of roots.splice(0)) rmSync(dir, { recursive: true, force: true });
});

const NOW = new Date(2026, 11, 15, 9, 5, 7);

describe("runDirName", () => {
  test("pads the date and the time", () => {
    expect(runDirName("formation", NOW)).toBe("2026-12-15-formation-090507");
  });
});

describe("markdownTable", () => {
  test("writes a header, a rule, and the rows", () => {
    expect(markdownTable(["A", "B"], [[1, "x"]])).toBe("| A | B |\n| --- | --- |\n| 1 | x |\n\n");
  });

  test("escapes a pipe and flattens a newline", () => {
    expect(markdownTable(["A"], [["a|b\nc"]])).toContain("| a\\|b c |");
  });

  test("shows a missing cell as -", () => {
    expect(markdownTable(["A", "B"], [[null, undefined]])).toContain("| - | - |");
  });
});

describe("Results", () => {
  test("writes summary.md, raw.jsonl, and named files in the run folder", () => {
    const r = new Results(root(), "delivery", NOW);
    expect(path.basename(r.dir)).toBe("2026-12-15-delivery-090507");
    r.line("# delivery");
    r.line();
    r.table(["N"], [[3]]);
    r.raw("receipts", { count: 2 });
    r.file("node-errors-mac.txt", "boom\n");
    expect(readFileSync(path.join(r.dir, "summary.md"), "utf8")).toBe("# delivery\n\n| N |\n| --- |\n| 3 |\n\n");
    const rec = JSON.parse(readFileSync(path.join(r.dir, "raw.jsonl"), "utf8"));
    expect(rec.kind).toBe("receipts");
    expect(rec.data).toEqual({ count: 2 });
    expect(readFileSync(path.join(r.dir, "node-errors-mac.txt"), "utf8")).toBe("boom\n");
  });

  test("two runs in the same second get separate folders", () => {
    const dir = root();
    const a = new Results(dir, "paths", NOW);
    const b = new Results(dir, "paths", NOW);
    expect(b.dir).toBe(`${a.dir}-2`);
  });

  test("refuses a file name with a path in it", () => {
    const r = new Results(root(), "soak", NOW);
    expect(() => r.file("../x.txt", "")).toThrow();
    expect(() => r.file(".hidden", "")).toThrow();
  });
});

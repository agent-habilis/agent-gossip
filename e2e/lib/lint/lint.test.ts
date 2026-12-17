import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import path from "node:path";

const ROOT = path.join(import.meta.dir, "..", "..");

// tsc has no flag against an explicit `any`; strict mode only refuses an implicit one. The JSON
// answers of agent-gossip have types in lib/analysis: use them, or `unknown`.
describe("no explicit any", () => {
  test("in the suite's source", () => {
    const files = ["run.ts", "lib/**/*.ts", "scenarios/**/*.ts"]
      .flatMap((pattern) => [...new Bun.Glob(pattern).scanSync(ROOT)])
      .filter((f) => !f.endsWith(".test.ts"));
    expect(files.length).toBeGreaterThan(10);
    const found = files.flatMap((file) =>
      readFileSync(path.join(ROOT, file), "utf8")
        .split("\n")
        .map((line, i) => ({ file, line: i + 1, text: line }))
        .filter(({ text }) => /(:\s*any\b|<any>|\bas any\b|\bany\[\])/.test(text.replace(/\/\/.*$/, ""))),
    );
    expect(found.map((f) => `${f.file}:${f.line}: ${f.text.trim()}`)).toEqual([]);
  });
});

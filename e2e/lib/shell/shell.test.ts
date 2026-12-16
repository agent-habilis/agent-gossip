import { describe, expect, test } from "bun:test";
import { q } from "./shell.ts";

describe("q", () => {
  test("q makes one literal word", () => {
    expect(q("a'b")).toBe(`'a'\\''b'`);
  });
});

import { describe, expect, test } from "bun:test";
import { gossipId, newRunId, safeId } from "./ids.ts";

const run = safeId("r251121120000-ab12");

describe("safeId", () => {
  test("accepts run ids and nicks", () => {
    expect(String(newRunId())).toMatch(/^r\d{12}-[0-9a-f]{4}$/);
    expect(String(safeId(`${run}-mm1-0`))).toBe(`${run}-mm1-0`);
  });
  for (const bad of ["", "abc", "ABCD", "a b c d", "../etc", "/tmp", "abcd*", "-abcd", "abcd-", "a".repeat(33), "abcd;rm"]) {
    test(`refuses ${JSON.stringify(bad)}`, () => expect(() => safeId(bad)).toThrow());
  }
  test("gossip id refuses shell characters", () => {
    expect(() => gossipId("43fG41A8Mci12x6c;rm -rf")).toThrow();
    expect(String(gossipId("43fG41A8Mci12x6cnvyv5vbh"))).toBe("43fG41A8Mci12x6cnvyv5vbh");
  });
});

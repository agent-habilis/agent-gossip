import { describe, expect, test } from "bun:test";
import type { Host } from "../lib/hosts/hosts.ts";
import { layout, MIN_ROUND, type Ctx } from "./common.ts";

const host = (n: number): Host => ({ name: `h${n}`, tag: `h${n}`, site: "lan", personal: false, bun: "/b", platform: "linux-aarch64", bin: "/a" }) as Host;
const ctxOf = (hosts: number) => ({ hosts: Array.from({ length: hosts }, (_, i) => host(i)) }) as Ctx;

describe("layout", () => {
  test("a round has at least MIN_ROUND nodes, on any number of hosts", () => {
    // Two hosts once gave a churn round of 2 nodes: the victim and a sender with no receiver.
    for (const hosts of [1, 2, 3, 5]) expect(layout(ctxOf(hosts), 1).length).toBeGreaterThanOrEqual(MIN_ROUND);
    expect(layout(ctxOf(2), 1).length).toBe(4);
    expect(layout(ctxOf(3), 2).length).toBe(6);
  });
});

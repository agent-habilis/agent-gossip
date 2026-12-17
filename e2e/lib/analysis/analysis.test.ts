import { describe, expect, test } from "bun:test";
import { safeId } from "../ids/ids.ts";
import { activePeers, bodyPrefix, deliveryStats, eventsOf, isFormed, parseBody, percentile, slope, type Snap, taskIdOf } from "./analysis.ts";

const run = safeId("r251121120000-ab12");

describe("analysis", () => {
  const snap = (nick: string, peers: { nickname: string; quiet?: boolean }[] | null): Snap => ({
    host: "h", nick, at: 0, peers: peers ? { peers } : null, topo: null,
  });
  test("activePeers drops self and quiet peers", () => {
    const s = snap("a", [{ nickname: "a" }, { nickname: "b" }, { nickname: "c", quiet: true }]);
    expect(activePeers(s).map((p) => p.nickname)).toEqual(["b"]);
  });
  test("isFormed needs every expected peer on every node, and a peers answer", () => {
    const all = (n: string) => ["a", "b"].filter((x) => x !== n);
    expect(isFormed([snap("a", [{ nickname: "b" }]), snap("b", [{ nickname: "a" }])], all)).toBe(true);
    expect(isFormed([snap("a", [{ nickname: "b" }]), snap("b", [])], all)).toBe(false);
    expect(isFormed([snap("a", [{ nickname: "b" }]), snap("b", null)], all)).toBe(false);
  });
  test("body round trip", () => {
    const b = parseBody(`${bodyPrefix(run, "n1-x", "dm", 7)}:1795295525139`);
    expect(b).toEqual({ run, sender: "n1-x", kind: "dm", seq: 7, sendMs: 1795295525139 });
    expect(parseBody("hello")).toBeNull();
  });
  test("delivery counts loss, duplicates, order, and corrects clocks", () => {
    const exp = [0, 1, 2].map((seq) => ({ receiver: "r", sender: "s", kind: "bc" as const, seq }));
    const body = (seq: number) => ({ run, sender: "s", kind: "bc" as const, seq, sendMs: 1000 });
    const receipts = [
      { receiver: "r", body: body(1), recvMs: 1600 },
      { receiver: "r", body: body(0), recvMs: 1600 },
      { receiver: "r", body: body(0), recvMs: 1700 },
      { receiver: "x", body: body(0), recvMs: 1700 }, // not expected: ignored
    ];
    // Receiver clock runs 500 ms ahead of the controller, sender is exact.
    const st = deliveryStats(exp, receipts, (n) => (n === "r" ? 500 : 0));
    expect(st).toMatchObject({ expected: 3, delivered: 2, lost: 1, dupes: 1, outOfOrder: 1 });
    expect(st.latencyMs).toEqual([100, 100]);
    expect(st.lostKeys).toEqual(["r|s|bc|2"]);
  });
  test("percentile", () => {
    expect(percentile([5, 1, 3], 50)).toBe(3);
    expect(percentile([5, 1, 3], 100)).toBe(5);
    expect(Number.isNaN(percentile([], 50))).toBe(true);
  });
  test("slope", () => {
    expect(slope([{ x: 0, y: 30 }, { x: 1, y: 30.5 }, { x: 2, y: 31 }])).toBeCloseTo(0.5);
    expect(Number.isNaN(slope([{ x: 0, y: 1 }]))).toBe(true);
  });
});

describe("taskIdOf", () => {
  test("the task id of an a2a call answer", () => {
    expect(taskIdOf(`{"result":{"task":{"id":"355c27d6","status":{"state":"TASK_STATE_SUBMITTED"}}}}`)).toBe("355c27d6");
  });
  test("no task, an empty answer, or null give an empty id", () => {
    expect(taskIdOf(`{"result":{}}`)).toBe("");
    expect(taskIdOf("")).toBe("");
    expect(taskIdOf("null")).toBe("");
    // A warning line or an error text is no task, not a crash of the scenario.
    expect(taskIdOf("error: no such peer")).toBe("");
  });
});

describe("eventsOf", () => {
  test("a poll answer that is not a list has no events", () => {
    expect(eventsOf([{ event: "message" }])).toEqual([{ event: "message" }]);
    expect(eventsOf({ ok: false, error: "no daemon" })).toEqual([]);
    expect(eventsOf(null)).toEqual([]);
  });
});

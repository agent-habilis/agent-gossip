import { describe, expect, test } from "bun:test";
import { parseHosts, selectHosts } from "./hosts.ts";

describe("hosts", () => {
  test("parses the example", async () => {
    const text = await Bun.file(new URL("../../hosts.example.json", import.meta.url)).text();
    expect(parseHosts(text, "example").length).toBe(4);
  });
  test("a personal host is not in the default set", async () => {
    const all = parseHosts(await Bun.file(new URL("../../hosts.example.json", import.meta.url)).text(), "example");
    expect(selectHosts(all, null, []).map((h) => h.tag)).toEqual(["mac", "pi", "far"]);
    expect(() => selectHosts(all, ["lap"], [])).toThrow(/personal/);
    expect(selectHosts(all, ["lap"], ["my-laptop"]).map((h) => h.tag)).toEqual(["lap"]);
    expect(selectHosts(all, null, ["lap"]).length).toBe(4);
  });
  test("refuses a relative or ~ bin", () => {
    expect(() => parseHosts(`[{"name":"h","tag":"hh","site":"s","bin":"~/x"}]`, "t")).toThrow();
  });
  test("refuses duplicate tags", () => {
    const h = `{"name":"h","tag":"hh","site":"s","bin":"/x"}`;
    expect(() => parseHosts(`[${h},${h}]`, "t")).toThrow();
  });
});

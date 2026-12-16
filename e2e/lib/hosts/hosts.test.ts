import { describe, expect, test } from "bun:test";
import { DEFAULT_SITE, parseHosts, selectHosts, tagOf } from "./hosts.ts";

const example = () => Bun.file(new URL("../../hosts.example.json", import.meta.url)).text();

describe("hosts", () => {
  test("parses the example", async () => {
    expect(parseHosts(await example(), "example").map((h) => h.tag)).toEqual(["macm", "pi", "farh", "myla"]);
  });
  test("only name is required: tag from the name, one shared site, tools found later", () => {
    const [h] = parseHosts(`[{"name":"mac-mini"}]`, "t");
    expect(h).toEqual({ name: "mac-mini", tag: "macm", site: DEFAULT_SITE, bin: undefined, bun: undefined, personal: false });
  });
  test("tag from an ssh name drops the user and the punctuation", () => {
    expect(tagOf("me@Pi-4.lan")).toBe("pi4l");
  });
  test("a name too short for a tag asks for one", () => {
    expect(() => parseHosts(`[{"name":"x"}]`, "t")).toThrow(/needs a "tag"/);
    expect(parseHosts(`[{"name":"x","tag":"xx"}]`, "t")[0]!.tag).toBe("xx");
  });
  test("two names with the same tag ask for a tag on one", () => {
    expect(() => parseHosts(`[{"name":"mini-1"},{"name":"mini-2"}]`, "t")).toThrow(/mini-1 and mini-2 both have the tag "mini": set "tag" on one/);
  });
  test("a personal host is not in the default set", async () => {
    const all = parseHosts(await example(), "example");
    expect(selectHosts(all, null, []).map((h) => h.tag)).toEqual(["macm", "pi", "farh"]);
    expect(() => selectHosts(all, ["myla"], [])).toThrow(/personal/);
    expect(selectHosts(all, ["myla"], ["my-laptop"]).map((h) => h.tag)).toEqual(["myla"]);
  });
  test("refuses a relative tool path, or one with a shell character", () => {
    expect(() => parseHosts(`[{"name":"hh","bun":"bun"}]`, "t")).toThrow(/absolute/);
    expect(() => parseHosts(`[{"name":"hh","bin":"~/x"}]`, "t")).toThrow(/absolute/);
    expect(() => parseHosts(`[{"name":"hh","bun":"/x;reboot"}]`, "t")).toThrow(/shell character/);
    expect(parseHosts(`[{"name":"hh","bun":"$HOME/.bun/bin/bun"}]`, "t")[0]!.bun).toBe("$HOME/.bun/bin/bun");
  });
  test("a host with no name is refused", () => {
    expect(() => parseHosts(`[{"tag":"hh"}]`, "t")).toThrow(/needs a name/);
  });
});

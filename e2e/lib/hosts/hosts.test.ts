import { describe, expect, test } from "bun:test";
import { DEFAULT_SITE, parseHosts, selectHosts, tagOf } from "./hosts.ts";

const example = () => Bun.file(new URL("../../hosts.example.json", import.meta.url)).text();

describe("hosts", () => {
  test("parses the example", async () => {
    expect(parseHosts(await example(), "example").map((h) => h.tag)).toEqual(["mmin", "pi", "fhos", "mlap"]);
  });
  test("only name is required: tag from the name, one shared site, tools found later", () => {
    const [h] = parseHosts(`[{"name":"mac-mini"}]`, "t");
    expect(h).toEqual({ name: "mac-mini", tag: "mmin", site: DEFAULT_SITE, bin: undefined, bun: undefined, personal: false });
  });
  test("tag: initials of the leading parts, then the last part", () => {
    expect(tagOf("lab-pi3")).toBe("lpi3");
    expect(tagOf("lab-pi4")).toBe("lpi4");
    expect(tagOf("me@Pi-4.lan")).toBe("p4");
    expect(tagOf("far-host")).toBe("fhos");
  });
  test("a name too short for a tag asks for one", () => {
    expect(() => parseHosts(`[{"name":"x"}]`, "t")).toThrow(/needs a "tag"/);
    expect(parseHosts(`[{"name":"x","tag":"xx"}]`, "t")[0]!.tag).toBe("xx");
  });
  test("two names with the same tag ask for a tag on one", () => {
    expect(() => parseHosts(`[{"name":"a-pi3"},{"name":"b-pi3"}]`, "t")).not.toThrow();
    expect(() => parseHosts(`[{"name":"lab-pi3"},{"name":"lan-pi3"}]`, "t")).toThrow(/lab-pi3 and lan-pi3 both have the tag "lpi3": set "tag" on one/);
  });
  test("a personal host is not in the default set", async () => {
    const all = parseHosts(await example(), "example");
    expect(selectHosts(all, null, []).map((h) => h.tag)).toEqual(["mmin", "pi", "fhos"]);
    expect(() => selectHosts(all, ["mlap"], [])).toThrow(/personal/);
    expect(selectHosts(all, ["mlap"], ["my-laptop"]).map((h) => h.tag)).toEqual(["mlap"]);
  });
  test("refuses a relative tool path, or one with a line break; a space is quoted", () => {
    expect(() => parseHosts(`[{"name":"hh","bun":"bun"}]`, "t")).toThrow(/absolute/);
    expect(() => parseHosts(`[{"name":"hh","bin":"~/x"}]`, "t")).toThrow(/absolute/);
    expect(() => parseHosts(`[{"name":"hh","bun":"/x\\nreboot"}]`, "t")).toThrow(/line break/);
    expect(parseHosts(`[{"name":"hh","bun":"/home/a user/bun"}]`, "t")[0]!.bun).toBe("/home/a user/bun");
    expect(parseHosts(`[{"name":"hh","bun":"$HOME/.bun/bin/bun"}]`, "t")[0]!.bun).toBe("$HOME/.bun/bin/bun");
  });
  test("personal must be true or false: a string would read as false", () => {
    expect(() => parseHosts(`[{"name":"hh","personal":"true"}]`, "t")).toThrow(/must be true or false/);
    expect(parseHosts(`[{"name":"hh","personal":true}]`, "t")[0]!.personal).toBe(true);
  });
  test("a host named twice in --hosts is refused, by name and tag too", async () => {
    const all = parseHosts(await example(), "example");
    expect(() => selectHosts(all, ["pi", "pi"], [])).toThrow(/names pi twice/);
    expect(() => selectHosts(all, ["mac-mini", "mmin"], [])).toThrow(/names mac-mini twice/);
  });
  test("a host name that ssh would read as an option is refused", () => {
    expect(() => parseHosts(`[{"name":"-oProxyCommand=x","tag":"bad"}]`, "t")).toThrow(/cannot start with "-"/);
  });
  test("a host with no name is refused", () => {
    expect(() => parseHosts(`[{"tag":"hh"}]`, "t")).toThrow(/needs a name/);
  });
});

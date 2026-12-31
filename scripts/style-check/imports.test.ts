// Tests of scripts/style-check/imports.ts. The expected counts follow `rustfmt` with
// `imports_granularity = "Module"` and `group_imports = "StdExternalCrate"`.

import { expect, test } from "bun:test";

import { countImportGranularity, countImportGroups } from "./imports.ts";

const groups = (text: string, count: number) => expect(countImportGroups(text), text).toBe(count);
const granularity = (text: string, count: number) => expect(countImportGranularity(text), text).toBe(count);

test("groups: std, external and crate with 1 blank line between are clean", () => {
  groups("use std::fmt;\nuse core::mem;\n\nuse serde::Serialize;\n\nuse self::child::A;\nuse super::B;\nuse crate::C;\n", 0);
});
test("groups: a later group before an earlier one", () => {
  groups("use crate::C;\n\nuse std::fmt;\n", 1);
  groups("use serde::Serialize;\n\nuse std::fmt;\n", 1);
});
test("groups: no blank line between 2 groups", () => {
  groups("use std::fmt;\nuse serde::Serialize;\n", 1);
});
test("groups: a blank line inside a group", () => {
  groups("use std::fmt;\n\nuse std::mem;\n", 1);
});
test("groups: 2 blank lines between 2 groups", () => {
  groups("use std::fmt;\n\n\nuse serde::Serialize;\n", 1);
});
test("groups: a path that starts with :: is external", () => {
  groups("use std::fmt;\n\nuse ::serde::Serialize;\n", 0);
  groups("use std::fmt;\nuse ::serde::Serialize;\n", 1);
  // rustfmt puts `::std` with the external crates too.
  groups("use std::mem;\n\nuse ::std::fmt;\nuse serde::Serialize;\n", 0);
});
test("groups: a crate whose name starts like a keyword is external", () => {
  groups("use std::fmt;\n\nuse stdx::A;\nuse crates::B;\n", 0);
});
test("groups: pub, attributes and comments do not end a run", () => {
  groups("use std::fmt;\n\n#[cfg(unix)]\npub(crate) use crate::A;\n// Why.\nuse std::mem;\n", 1);
});
test("groups: another item ends a run", () => {
  groups("use crate::A;\n\nmod b;\n\nuse std::fmt;\n", 0);
});
test("groups: a nested module and a function body are runs of their own", () => {
  groups("mod a {\n    use std::fmt;\n    use super::B;\n}\n", 1);
  groups("fn a() {\n    use crate::B;\n    use std::fmt;\n}\n", 1);
  groups("use crate::A;\nmod a {\n    use std::fmt;\n}\n", 0);
});
test("groups: a use in a comment or in a string is no import", () => {
  groups("// use crate::A;\n// use std::fmt;\n", 0);
  groups('const A: &str = "\nuse crate::A;\nuse std::fmt;\n";\n', 0);
});
test("groups: a nested block comment ends at its own close", () => {
  groups("/* outer /* inner */\nuse crate::A;\nuse std::fmt;\n*/\n", 0);
  groups("/* outer /* inner */ */\nuse crate::A;\nuse std::fmt;\n", 1);
  groups('/* a " quote */\nuse crate::A;\nuse std::fmt;\nconst B: &str = "";\n', 1);
  groups("/*/ one comment */\nuse crate::A;\nuse std::fmt;\n", 1);
});

test("granularity: 1 use for each module is clean", () => {
  granularity("use std::fmt::{self, Debug};\nuse std::{io, mem};\nuse serde::Serialize;\nuse tokio;\nuse bytes;\n", 0);
});
test("granularity: 2 uses of 1 module", () => {
  granularity("use std::fmt;\nuse std::mem;\n", 1);
  granularity("use std::fmt::{self, Debug};\nuse std::fmt::Display;\n", 1);
  granularity("use a::*;\nuse a::b;\n", 1);
});
test("granularity: a blank line ends a block, and the groups rule counts that line", () => {
  granularity("use std::fmt;\n\nuse std::mem;\n", 0);
  groups("use std::fmt;\n\nuse std::mem;\n", 1);
});
test("granularity: rustfmt merges no use that has a doc comment", () => {
  granularity("/// Why.\nuse a::B;\nuse a::C;\n", 0);
});
test("granularity: a path inside braces", () => {
  granularity("use std::{fmt::Debug, mem};\n", 1);
  granularity("use std::{\n    collections::{HashMap, HashSet},\n    mem,\n};\n", 1);
});
test("granularity: another visibility is another use", () => {
  granularity("pub use a::B;\nuse a::C;\npub(crate) use a::D;\n", 0);
  granularity("pub use a::B;\npub use a::C;\n", 1);
});
test("granularity: rustfmt merges no use that has an attribute or a comment", () => {
  granularity("#[cfg(unix)]\nuse a::B;\nuse a::C;\n", 0);
  granularity("use a::A;\n// Why.\nuse a::B;\n", 0);
  granularity("use a::B; // why\nuse a::C;\n", 0);
  granularity("use a::{B /* why */, D};\nuse a::C;\n", 0);
});
test("granularity: a skipped use ends the block on both sides", () => {
  granularity("use a::B;\n#[rustfmt::skip]\nuse a::C;\nuse a::D;\n", 0);
  granularity("use a::B;\n#[cfg(unix)]\n#[rustfmt::skip]\nuse a::C;\nuse a::D;\nuse a::E;\n", 1);
  // A comment above the first use of the next block pins nothing.
  granularity("#[rustfmt::skip]\nuse a::B;\n// Why.\nuse a::C;\nuse a::D;\n", 1);
  // Any other attribute pins its use and ends nothing.
  granularity("use a::B;\n#[cfg(unix)]\nuse a::C;\nuse a::D;\n", 1);
});
test("a skipped item: its imports are not counted, and the imports around it are", () => {
  const pair = "use a::B;\nuse a::C;\n";
  granularity(`#[rustfmt::skip]\nmod child {\n${pair}}\n`, 0);
  granularity(`#[rustfmt::skip]\n#[cfg(unix)]\npub(crate) mod child {\n${pair}mod deep {\n${pair}}\n${pair}}\n`, 0);
  granularity(`#[cfg(unix)]\n#[rustfmt::skip]\nfn a(b: [u8; 2]) {\n${pair}}\n`, 0);
  // A bracket inside an attribute does not end it.
  granularity(`#[rustfmt::skip]\n#[cfg_attr(any(), custom([tokens]))]\nfn a() {}\n${pair}`, 1);
  groups("#[rustfmt::skip]\n#[custom([a], #[b])]\nfn a() {}\nuse crate::A;\nuse std::fmt;\n", 1);
  granularity(`#[custom([a])]\n#[rustfmt::skip]\nmod child {\n${pair}}\n`, 0);
  // A brace in a string or in a comment closes nothing.
  granularity(`#[rustfmt::skip]\nmod child {\nconst A: &str = "}";\n// }\n${pair}}\n`, 0);
  granularity(`mod child {\n${pair}}\n`, 1);
  granularity(`#[rustfmt::skip]\nmod child {\n${pair}}\nmod next {\n${pair}}\n`, 1);
  granularity(`#[rustfmt::skip]\nmod child;\nmod next {\n${pair}}\n`, 1);
  granularity(`#[rustfmt::skip]\nconst A: [u8; 1] = [1];\n${pair}`, 1);
  groups("#[rustfmt::skip]\nmod child {\nuse crate::B;\nuse std::fmt;\n}\n", 0);
  groups("use crate::A;\n#[rustfmt::skip]\nmod child {\nuse crate::B;\n}\nuse std::fmt;\n", 0);
});

type Line = "plain" | "skip" | "cfg" | "comment";
const LINES: Line[] = ["plain", "skip", "cfg", "comment"];

function sequences(length: number): Line[][] {
  if (length === 0) return [[]];
  return sequences(length - 1).flatMap((shorter) => LINES.map((line) => [...shorter, line]));
}

const source = (lines: Line[]) =>
  lines
    .map((line, index) => {
      if (line === "comment") return "// Why.\n";
      const attribute = { plain: "", skip: "#[rustfmt::skip]\n", cfg: "#[cfg(unix)]\n" }[line];
      return `${attribute}use a::N${index};\n`;
    })
    .join("");

/** The uses of module `a` that rustfmt merges into an earlier one, by the rule in words. */
function mergedUses(lines: Line[]): number {
  let merged = 0;
  let isFirstOfRun = true;
  let hasTarget = false;
  lines.forEach((line, index) => {
    if (line === "comment") return;
    // A skipped use is a run of its own, so the next use starts a run.
    if (line === "skip") {
      isFirstOfRun = true;
      hasTarget = false;
      return;
    }
    // A comment above a use pins it, but not above the first use of a run. A cfg pins its use and ends no run.
    const isPinned = line === "cfg" || (!isFirstOfRun && lines[index - 1] === "comment");
    isFirstOfRun = false;
    if (isPinned) return;
    if (hasTarget) merged++;
    hasTarget = true;
  });
  return merged;
}

test("granularity: each sequence of up to 4 plain, skipped, cfg and comment lines follows the rule", () => {
  for (const lines of [1, 2, 3, 4].flatMap(sequences)) granularity(source(lines), mergedUses(lines));
});
test("groups: a skipped use ends the block on both sides", () => {
  groups("use crate::z::Z;\n#[rustfmt::skip]\nuse std::fs;\nuse b::Y;\n", 0);
  groups("#[rustfmt::skip]\nfn a() {}\nuse b::Y;\nuse std::fs;\n", 1);
});
test("granularity: a comment above the first use pins nothing", () => {
  granularity("//! The module.\n\nuse a::B;\nuse a::C;\n", 1);
  granularity("// Why.\nuse a::B;\nuse a::C;\n", 1);
});
test("granularity: an alias is a name of its module", () => {
  granularity("use a::b as c;\nuse a::d as _;\n", 1);
});
test("granularity: a use inside a function counts", () => {
  granularity("fn a() {\n    use std::fmt;\n    use std::mem;\n}\n", 1);
  granularity("fn a() {\n    use std::fmt;\n}\nfn b() {\n    use std::mem;\n}\n", 0);
});

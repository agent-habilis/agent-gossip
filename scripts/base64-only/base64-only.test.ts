import { expect, test } from "bun:test";
import { findings } from "./base64-only";

test("finds the crate and the encoding, by line and by file name", () => {
  expect(findings("Cargo.lock", 'a\nname = "bs58"\n')).toEqual(["Cargo.lock:2"]);
  expect(findings("src/Base58.rs", "// Base58Check")).toEqual(["src/Base58.rs: the file name", "src/Base58.rs:1"]);
});

test("the history of the change may name it", () => {
  for (const file of ["CHANGELOG.md", "WIRE-CHANGES.md", ".changeset/ids.md"]) {
    expect(findings(file, "not Base58")).toEqual([]);
  }
});

#!/usr/bin/env bun
// Ids, tickets and sealed bytes are URL-safe Base64. This fails when Base58, or the crate for it,
// comes back into a tracked file or a file name. The history of the change keeps the word.

import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";

const BANNED = /base58|bs58/i;
const HISTORY = [/^CHANGELOG\.md$/, /^WIRE-CHANGES\.md$/, /^\.changeset\//, /^scripts\/base64-only\//];

export function findings(file: string, text: string): string[] {
  if (HISTORY.some((pattern) => pattern.test(file))) {
    return [];
  }
  const inName = BANNED.test(file) ? [`${file}: the file name`] : [];
  const inText = text.split("\n").flatMap((line, index) => (BANNED.test(line) ? [`${file}:${index + 1}`] : []));
  return [...inName, ...inText];
}

if (import.meta.main) {
  const root = path.resolve(import.meta.dirname, "..", "..");
  const listed = spawnSync("git", ["ls-files", "-z"], { cwd: root, encoding: "utf8", maxBuffer: 1 << 26 });
  if (listed.status !== 0) {
    console.error(`base64-only: git ls-files failed: ${listed.stderr}`);
    process.exit(1);
  }
  const found = listed.stdout
    .split("\0")
    .filter((file) => file !== "")
    .flatMap((file) => findings(file, readFileSync(path.join(root, file), "utf8")));
  if (found.length > 0) {
    console.error(`base64-only: use protocol::base64url, not Base58:\n  ${found.join("\n  ")}`);
    process.exit(1);
  }
  console.log("base64-only: no other text form of bytes");
}

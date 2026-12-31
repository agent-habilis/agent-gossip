// The 2 import rules that only a nightly rustfmt can check: `group_imports = "StdExternalCrate"`
// and `imports_granularity = "Module"`. The toolchain is a beta, whose rustfmt ignores both.
// habilis-network and agent-gossip hold the same copy of this file. habilis-network uses only
// `countImportGranularity`, and agent-gossip uses both rules.

import { replaceLexemes } from "./lexeme.ts";

type Import = {
  visibility: string;
  /** The path before the braces, or before the last name. Empty for `use tokio;`. */
  module: string;
  /** The names in the braces, or the last name. */
  names: string[];
  /** 0 for std, core and alloc, 1 for an external crate, 2 for self, super and crate. */
  group: number;
  /** An attribute or a comment is on the item, so rustfmt neither merges nor splits it. */
  isPinned: boolean;
  /** rustfmt leaves the item as it is, and starts a new block after it. */
  isSkipped: boolean;
  /** The blank lines between this import and the one before it. */
  blankLines: number;
};

const USE = /^[ \t]*(pub(?:\([^)]*\))?\s+)?use\s+([^;$]+);/gm;
const ATTRIBUTE = /#\[[^\]]*\]/g;
/** `#[rustfmt::skip]` with the other attributes of its item. */
const SKIPPED = /#\[rustfmt::skip\]\s*(?:#\[[^\]]*\]\s*)*/g;
const OWN_ATTRIBUTES = /(?:#\[[^\]]*\]\s*)+$/;

/** `text` with each comment and string blanked, and each bracket inside an attribute. The length and the line breaks stay. */
function mask(text: string): string {
  const code = replaceLexemes(text, (lexeme) => lexeme.replace(/[^\n]/g, " "));
  let depth = 0;
  // So an attribute ends at its first `]`, and the patterns above need no balance.
  return code.replace(/#\[|[[\]]/g, (found) => {
    if (depth === 0 && found !== "#[") return found;
    const isInside = depth > 0;
    depth += found === "]" ? -1 : 1;
    return isInside && depth > 0 ? " ".repeat(found.length) : found;
  });
}

function groupOf(path: string): number {
  const root = /^\w*/.exec(path)?.[0] ?? "";
  if (["std", "core", "alloc"].includes(root)) return 0;
  return ["self", "super", "crate"].includes(root) ? 2 : 1;
}

/** `a::b::{c, d}` as the module `a::b` and the names `c` and `d::e`. */
function split(tree: string): { module: string; names: string[] } {
  const path = tree.replace(/\s+/g, " ").trim();
  const open = path.indexOf("{");
  if (open < 0) {
    const last = path.lastIndexOf("::");
    return { module: path.slice(0, Math.max(last, 0)), names: [path.slice(last < 0 ? 0 : last + 2)] };
  }
  const inner = path.slice(open + 1, path.lastIndexOf("}"));
  return { module: path.slice(0, open).replace(/::\s*$/, ""), names: inner.split(",").map((name) => name.trim()) };
}

/** The end of the item that starts at `start`: its `;`, or the bracket that closes its body. */
function endOfItem(masked: string, start: number): number {
  let depth = 0;
  for (let at = start; at < masked.length; at++) {
    const char = masked[at] ?? "";
    if ("([{".includes(char)) depth++;
    if (")]}".includes(char)) depth--;
    if (depth === 0 && (char === "}" || char === ";")) return at + 1;
  }
  return masked.length;
}

/** The items with `#[rustfmt::skip]`, from start to end. A `use` is none of them: it has rules of its own. */
function skippedItems(masked: string): [number, number][] {
  return [...masked.matchAll(SKIPPED)]
    .map((found) => found.index + found[0].length)
    .filter((start) => !/^(?:pub(?:\([^)]*\))?\s+)?use\s/.test(masked.slice(start)))
    .map((start) => [start, endOfItem(masked, start)]);
}

/**
 * The runs of imports: only blank space, comments and attributes are between 2 imports of a run. An import with
 * `#[rustfmt::skip]` is a run of its own. rustfmt leaves any other item with it alone, so its imports are in no run.
 */
function runsOf(text: string): Import[][] {
  const masked = mask(text);
  const skipped = skippedItems(masked);
  const runs: Import[][] = [];
  let end = -1;
  for (const found of masked.matchAll(USE)) {
    const start = found.index;
    if (skipped.some(([from, to]) => from <= start && start < to)) continue;
    const between = masked.slice(Math.max(end, 0), start);
    const attributes = OWN_ATTRIBUTES.exec(between)?.[0] ?? "";
    const isSkipped = attributes.includes("#[rustfmt::skip]");
    const isBoundary = isSkipped || runs.at(-1)?.at(-1)?.isSkipped;
    const continues = end >= 0 && !isBoundary && between.replace(ATTRIBUTE, "").trim() === "";
    const { module, names } = split(found[2] ?? "");
    const after = start + found[0].length;
    // A doc comment is an attribute.
    const hasAttribute =
      attributes !== "" || /^[ \t]*\/\/\/[^\n]*\n$/m.test(text.slice(0, start).split(/(?<=\n)/).at(-1) ?? "");
    // A comment above the first import of a run belongs to no import.
    const hasLeadComment = continues && text.slice(end, start) !== between;
    const hasInnerComment = text.slice(start, after) !== masked.slice(start, after);
    const hasTrailComment = /^[ \t]*\/[/*]/.test(text.slice(after));
    const next: Import = {
      visibility: (found[1] ?? "").trim(),
      module,
      names,
      group: groupOf((found[2] ?? "").trim()),
      isPinned: hasAttribute || hasLeadComment || hasInnerComment || hasTrailComment,
      isSkipped,
      blankLines: text.slice(Math.max(end, 0), start).split("\n").slice(1, -1).filter((line) => line.trim() === "").length,
    };
    const run = runs.at(-1);
    if (continues && run) run.push(next);
    else runs.push([next]);
    end = after;
  }
  return runs;
}

/** The imports that are out of the order of the groups, or that a wrong count of blank lines comes before. */
export function countImportGroups(text: string): number {
  let count = 0;
  for (const run of runsOf(text)) {
    run.slice(1).forEach((item, index) => {
      const before = run[index]?.group ?? item.group;
      const blankLines = item.group === before ? 0 : 1;
      if (item.group < before || item.blankLines !== blankLines) count++;
    });
  }
  return count;
}

/** The imports of a module that the run imports already, and the imports with a path inside the braces. */
export function countImportGranularity(text: string): number {
  let count = 0;
  for (const run of runsOf(text)) {
    const seen = new Set<string>();
    for (const item of run) {
      // rustfmt joins no import across a blank line. With 3 groups, `countImportGroups` counts that line.
      if (item.blankLines > 0) seen.clear();
      if (item.isPinned) continue;
      const key = `${item.visibility} ${item.module}`;
      const isRepeated = item.module !== "" && seen.has(key);
      if (isRepeated || item.names.some((name) => name.includes("::"))) count++;
      seen.add(key);
    }
  }
  return count;
}

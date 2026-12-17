// The output folder of one run: `results/<YYYY-MM-DD>-<scenario>-<HHMMSS>/` under the suite root.
//
// - `summary.md`: the lines and tables a scenario writes, in order.
// - `raw.jsonl`: 1 JSON record per measure, `{ at, kind, data }`.
// - any other file by name, e.g. `node-errors-<tag>.txt` or `samples-<tag>.jsonl`.
//
// Every write goes to disk at once, so a run that dies midway still leaves what it measured.

import { appendFileSync, existsSync, mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";

export type Cell = string | number | boolean | null | undefined;

function pad(n: number): string {
  return String(n).padStart(2, "0");
}

// The folder name of a run that starts at `now`, in local time.
export function runDirName(scenario: string, now: Date): string {
  const day = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
  const time = `${pad(now.getHours())}${pad(now.getMinutes())}${pad(now.getSeconds())}`;
  return `${day}-${scenario}-${time}`;
}

// One Markdown table, with a blank line after it. A `|` or a newline in a cell would break the
// row, so both are escaped.
export function markdownTable(headers: Cell[], rows: Cell[][]): string {
  const cell = (c: Cell) => String(c ?? "-").replace(/\|/g, "\\|").replace(/\r?\n/g, " ");
  const row = (cells: Cell[]) => `| ${cells.map(cell).join(" | ")} |`;
  return [row(headers), row(headers.map(() => "---")), ...rows.map(row), ""].join("\n") + "\n";
}

export class Results {
  readonly dir: string;
  private readonly summary: string;
  private readonly rawFile: string;

  constructor(root: string, scenario: string, now = new Date()) {
    const base = path.join(root, "results", runDirName(scenario, now));
    // Two runs in the same second (`--repeat` of a scenario that skips) get `-2`, `-3`, ...
    let dir = base;
    for (let n = 2; existsSync(dir); n++) dir = `${base}-${n}`;
    mkdirSync(dir, { recursive: true });
    this.dir = dir;
    this.summary = path.join(dir, "summary.md");
    this.rawFile = path.join(dir, "raw.jsonl");
  }

  // 1 line of summary.md. No argument writes a blank line.
  line(text = ""): void {
    appendFileSync(this.summary, `${text}\n`);
  }

  table(headers: Cell[], rows: Cell[][]): void {
    appendFileSync(this.summary, markdownTable(headers, rows));
  }

  raw(kind: string, data: unknown): void {
    appendFileSync(this.rawFile, `${JSON.stringify({ at: new Date().toISOString(), kind, data })}\n`);
  }

  // A whole file beside summary.md. The name must be a plain file name.
  file(name: string, content: string): void {
    if (name !== path.basename(name) || name.startsWith(".")) throw new Error(`bad result file name ${JSON.stringify(name)}`);
    writeFileSync(path.join(this.dir, name), content);
  }
}

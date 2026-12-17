// Pure functions over the JSON that agent-gossip prints. No I/O.

// The JSON answers of agent-gossip that the suite reads. Each type names only the fields the suite
// uses: raw.jsonl keeps the whole answer. A field is optional when some answers leave it out.
export type PeerRow = { nickname: string; quiet?: boolean; reach?: string; path?: string };
export type PeersAnswer = { peers?: PeerRow[] };
export type Topology = { cap?: { used?: number; max_connections?: number; over_ceiling?: number } };
export type Snap = { host: string; nick: string; at: number; peers: PeersAnswer | null; topo: Topology | null };

// One event of `agent-gossip poll`. `event` says which: a chat "message" (with `self` and `body`),
// a "task" (with `task_id`, `kind`, `state`, `body`, `payload`), presence, and others.
export type PollEvent = {
  event: string;
  self?: boolean;
  body?: string;
  task_id?: string;
  kind?: string;
  state?: string;
  payload?: unknown;
};
// One poll of one node: the events since its last poll, and the host time of the poll. `events` is
// what poll printed: a list, or an error object when the daemon refused the poll.
export type PollRow = { nick: string; at: number; events: unknown };

// The events of a poll answer: none when it is not a list (an error object, or nothing).
export function eventsOf(answer: unknown): PollEvent[] {
  return Array.isArray(answer) ? (answer as PollEvent[]) : [];
}

// The answer of `a2a call`: its task id, or "" when the call made no task or printed no JSON.
export function taskIdOf(callOutput: string): string {
  try {
    const answer = JSON.parse(callOutput || "{}") as { result?: { task?: { id?: string } } } | null;
    return String(answer?.result?.task?.id ?? "");
  } catch {
    return "";
  }
}

// peer_count counts the node itself, so the suite counts the peers list.
export function activePeers(s: Snap): PeerRow[] {
  return (s.peers?.peers ?? []).filter((p) => !p.quiet && p.nickname !== s.nick);
}

// True when each node sees every node that `expected` names for it.
export function isFormed(snaps: Snap[], expected: (nick: string) => string[]): boolean {
  return snaps.every((s) => {
    if (!s.peers) return false;
    const seen = new Set(activePeers(s).map((p) => p.nickname));
    return expected(s.nick).every((n) => seen.has(n));
  });
}

// Body of a test message: agt:<run>:<sender>:<kind>:<seq>:<sendMs>
export type Body = { run: string; sender: string; kind: "bc" | "dm"; seq: number; sendMs: number };

export function bodyPrefix(run: string, sender: string, kind: "bc" | "dm", seq: number): string {
  return `agt:${run}:${sender}:${kind}:${seq}`;
}

export function parseBody(text: string): Body | null {
  const m = /^agt:([a-z0-9-]+):([a-z0-9-]+):(bc|dm):(\d+):(\d+)$/.exec(text.trim());
  if (!m) return null;
  return { run: m[1]!, sender: m[2]!, kind: m[3] as "bc" | "dm", seq: Number(m[4]), sendMs: Number(m[5]) };
}

export type Receipt = { receiver: string; body: Body; recvMs: number };

export type DeliveryStats = {
  expected: number;
  delivered: number;
  lost: number;
  dupes: number;
  outOfOrder: number;
  latencyMs: number[];
  lostKeys: string[]; // receiver|sender|kind|seq of each lost message
};

// `expected` lists each (receiver, sender, kind, seq) that must arrive.
// Clock offsets (host time minus controller time) correct the latency.
export function deliveryStats(
  expected: { receiver: string; sender: string; kind: "bc" | "dm"; seq: number }[],
  receipts: Receipt[],
  offsetOf: (nick: string) => number,
): DeliveryStats {
  const key = (r: string, s: string, k: string, n: number) => `${r}|${s}|${k}|${n}`;
  const want = new Set(expected.map((e) => key(e.receiver, e.sender, e.kind, e.seq)));
  const seen = new Map<string, number>();
  const latencyMs: number[] = [];
  const lastSeq = new Map<string, number>();
  let outOfOrder = 0;
  for (const r of receipts) {
    const k = key(r.receiver, r.body.sender, r.body.kind, r.body.seq);
    if (!want.has(k)) continue;
    const count = (seen.get(k) ?? 0) + 1;
    seen.set(k, count);
    if (count > 1) continue;
    latencyMs.push(r.recvMs - offsetOf(r.receiver) - (r.body.sendMs - offsetOf(r.body.sender)));
    const stream = `${r.receiver}|${r.body.sender}|${r.body.kind}`;
    const prev = lastSeq.get(stream) ?? -1;
    if (r.body.seq < prev) outOfOrder++;
    else lastSeq.set(stream, r.body.seq);
  }
  const delivered = seen.size;
  const dupes = [...seen.values()].reduce((a, c) => a + c - 1, 0);
  const lostKeys = [...want].filter((k) => !seen.has(k));
  return { expected: want.size, delivered, lost: want.size - delivered, dupes, outOfOrder, latencyMs, lostKeys };
}

export function percentile(values: number[], p: number): number {
  if (values.length === 0) return NaN;
  const sorted = [...values].sort((a, b) => a - b);
  const i = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return sorted[i]!;
}

export const fmtS = (ms: number) => (Number.isFinite(ms) ? (ms / 1000).toFixed(1) : "-");
export const fmtMs = (ms: number) => (Number.isFinite(ms) ? ms.toFixed(0) : "-");

// Least-squares slope of y over x. Used for RSS MB per hour.
export function slope(points: { x: number; y: number }[]): number {
  const n = points.length;
  if (n < 2) return NaN;
  const mx = points.reduce((a, p) => a + p.x, 0) / n;
  const my = points.reduce((a, p) => a + p.y, 0) / n;
  let num = 0;
  let den = 0;
  for (const p of points) {
    num += (p.x - mx) * (p.y - my);
    den += (p.x - mx) ** 2;
  }
  return den === 0 ? NaN : num / den;
}

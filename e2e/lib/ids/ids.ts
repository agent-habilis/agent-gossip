// Every value that goes into a kill pattern or an `rm -rf` path must pass
// one of these parsers first. A bad value stops the run before a script exists.

declare const brand: unique symbol;
export type SafeId = string & { readonly [brand]: "SafeId" };
export type GossipId = string & { readonly [brand]: "GossipId" };

const SAFE_ID = /^[a-z0-9-]{4,32}$/;
const GOSSIP_ID = /^[A-Za-z0-9][A-Za-z0-9_-]{15,}$/;

export function safeId(value: string): SafeId {
  if (!SAFE_ID.test(value) || value.startsWith("-") || value.endsWith("-")) {
    throw new Error(`unsafe id ${JSON.stringify(value)}: need [a-z0-9-]{4,32}, no leading or trailing -`);
  }
  return value as SafeId;
}

export function gossipId(value: string): GossipId {
  if (!GOSSIP_ID.test(value)) throw new Error(`bad gossip id ${JSON.stringify(value)}`);
  return value as GossipId;
}

export function newRunId(now = new Date()): SafeId {
  const stamp = now.toISOString().replace(/[-:T]/g, "").slice(2, 14);
  const rand = Math.floor(Math.random() * 0xffff).toString(16).padStart(4, "0");
  return safeId(`r${stamp}-${rand}`);
}

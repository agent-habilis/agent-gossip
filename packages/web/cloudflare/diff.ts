// Pure helpers that compare the desired Cloudflare config (zone.ts) with what
// the API returns. No I/O: scripts/cloudflare.ts reads and writes.

export type Json = null | boolean | number | string | Json[] | { [key: string]: Json }

export interface Rule {
  ref: string
  description: string
  expression: string
  action: string
  action_parameters?: unknown
  ratelimit?: unknown
  enabled: boolean
}

export type FieldChange = { field: string; live: unknown; desired: unknown }

export type RuleChange =
  | { kind: 'added'; ref: string }
  | { kind: 'removed'; ref: string }
  | { kind: 'changed'; ref: string; fields: FieldChange[] }
  // The rules are the same but not in the same order, which matters for
  // firewall rules.
  | { kind: 'reordered'; ref: string }

export type SettingChange = { key: string; live: unknown; desired: unknown }

const KEPT = ['ref', 'description', 'expression', 'action', 'action_parameters', 'ratelimit', 'enabled'] as const

/** The fields of a rule that the config manages: drops id, version, last_updated and the like. */
export function normalizeRule(rule: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = {}
  for (const key of KEPT) if (rule[key] !== undefined) out[key] = rule[key]
  return out
}

/** Deep equality of JSON values, whatever the order of the object keys. */
export function same(a: unknown, b: unknown): boolean {
  if (a === b) return true
  if (Array.isArray(a) || Array.isArray(b)) {
    return Array.isArray(a) && Array.isArray(b) && a.length === b.length && a.every((v, i) => same(v, b[i]))
  }
  if (typeof a === 'object' && typeof b === 'object' && a !== null && b !== null) {
    const keys = new Set([...Object.keys(a), ...Object.keys(b)])
    const x = a as Record<string, unknown>
    const y = b as Record<string, unknown>
    return [...keys].every((k) => same(x[k], y[k]))
  }
  return false
}

/**
 * Whether everything in `desired` is in `live`: objects by key (live may have
 * more keys, such as the defaults the API fills in), arrays by position, the
 * rest exactly.
 */
export function subset(desired: unknown, live: unknown): boolean {
  if (desired === undefined) return true
  if (Array.isArray(desired)) {
    return Array.isArray(live) && live.length === desired.length && desired.every((v, i) => subset(v, live[i]))
  }
  if (typeof desired === 'object' && desired !== null) {
    if (typeof live !== 'object' || live === null || Array.isArray(live)) return false
    const l = live as Record<string, unknown>
    return Object.entries(desired).every(([k, v]) => subset(v, l[k]))
  }
  return desired === live
}

// The fields where the API fills in defaults that the config does not repeat.
const SUBSET_FIELDS = new Set<string>(['action_parameters', 'ratelimit'])

/** The changes that turn `live` into `desired`, by ref; an empty list when they match. */
export function diffPhase(desired: readonly Record<string, unknown>[], live: readonly Record<string, unknown>[]): RuleChange[] {
  const want = desired.map(normalizeRule)
  const have = live.map(normalizeRule)
  const haveByRef = new Map(have.map((r) => [String(r['ref']), r]))
  const wantRefs = new Set(want.map((r) => String(r['ref'])))
  const changes: RuleChange[] = []

  for (const rule of want) {
    const ref = String(rule['ref'])
    const current = haveByRef.get(ref)
    if (current === undefined) {
      changes.push({ kind: 'added', ref })
      continue
    }
    const fields = KEPT.filter((k) => !(SUBSET_FIELDS.has(k) ? subset(rule[k], current[k]) : same(rule[k], current[k]))).map((field) => ({
      field,
      live: current[field],
      desired: rule[field],
    }))
    if (fields.length > 0) changes.push({ kind: 'changed', ref, fields })
  }
  for (const rule of have) {
    const ref = String(rule['ref'])
    if (!wantRefs.has(ref)) changes.push({ kind: 'removed', ref })
  }

  if (changes.length === 0) {
    const wantOrder = want.map((r) => String(r['ref']))
    const haveOrder = have.map((r) => String(r['ref']))
    wantOrder.forEach((ref, i) => {
      if (haveOrder[i] !== ref) changes.push({ kind: 'reordered', ref })
    })
  }
  return changes
}

/** The settings whose live value is not the desired one. */
export function diffSettings(desired: Record<string, unknown>, live: Record<string, unknown>): SettingChange[] {
  return Object.entries(desired)
    .filter(([key, value]) => !same(value, live[key]))
    .map(([key, value]) => ({ key, live: live[key], desired: value }))
}

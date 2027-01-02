import { describe, expect, test } from 'bun:test'
import { HOST } from './allowlist.ts'
import { ZONES } from './zone.ts'

// What the Free plan allows per phase.
const LIMITS: Record<string, number> = {
  http_request_firewall_custom: 5,
  http_ratelimit: 1,
  http_request_cache_settings: 10,
  http_request_transform: 10,
  http_response_headers_transform: 10,
  http_request_dynamic_redirect: 10,
}

const zone = ZONES[HOST]!

// The expression of a rule, by phase and ref.
function expressionOf(phase: string, ref: string): string {
  const rule = zone.phases[phase]?.find((candidate) => candidate.ref === ref)
  if (rule === undefined) throw new Error(`no rule ${ref} in ${phase}`)
  return rule.expression
}

test('the zones', () => {
  expect(Object.keys(ZONES)).toEqual(['agent-gossip.com'])
})

test('every phase is known and within the Free plan count', () => {
  for (const [phase, rules] of Object.entries(zone.phases)) {
    expect(LIMITS[phase]).toBeDefined()
    expect(rules.length).toBeLessThanOrEqual(LIMITS[phase] ?? 0)
  }
})

test('expressions fit in 4096 characters and have no **', () => {
  for (const rules of Object.values(zone.phases)) {
    for (const rule of rules) {
      expect(rule.expression.length).toBeLessThan(4096)
      expect(rule.expression).not.toContain('**')
    }
  }
})

test('refs are unique per phase', () => {
  for (const rules of Object.values(zone.phases)) {
    const refs = rules.map((rule) => rule.ref)
    expect(new Set(refs).size).toBe(refs.length)
  }
})

// The words of an expression that are not fields: operators, keywords and
// literals. A function name is followed by "(", which the match below skips.
const NOT_FIELDS = new Set([
  'and', 'or', 'not', 'in', 'eq', 'ne', 'lt', 'le', 'gt', 'ge', 'contains', 'wildcard',
  'strict', 'matches', 'xor', 'true', 'false',
])
const ALLOWED_RATELIMIT_FIELDS = ['http.request.uri.path', 'cf.bot_management.verified_bot']

// Every identifier outside string literals that is neither a keyword nor a
// function call, so a bare one-word field such as `ssl` is found too.
function fieldsOf(expression: string): string[] {
  const outsideStrings = expression.replace(/"[^"]*"/g, '""')
  const identifiers = outsideStrings.match(/[a-z_][a-z_0-9]*(?:\.[a-z_][a-z_0-9]*)*(?![a-z_0-9]|\s*\()/g) ?? []
  return identifiers.filter((identifier) => !NOT_FIELDS.has(identifier))
}

test('fieldsOf finds a bare field and a dotted one', () => {
  expect(fieldsOf('ssl and http.request.uri.path ne ""')).toEqual(['ssl', 'http.request.uri.path'])
  expect(fieldsOf('not starts_with(http.request.uri.path, "/app")')).toEqual(['http.request.uri.path'])
})

test('a rate-limit expression references only the fields the Free plan allows', () => {
  for (const rule of zone.phases['http_ratelimit'] ?? []) {
    const fields = fieldsOf(rule.expression)
    expect(fields.length).toBeGreaterThan(0)
    for (const field of fields) expect(ALLOWED_RATELIMIT_FIELDS).toContain(field)
  }
})

test('a rate-limit expression with a bare field fails the check', () => {
  expect(fieldsOf('ssl and http.request.uri.path ne ""').every((field) => ALLOWED_RATELIMIT_FIELDS.includes(field))).toBe(
    false,
  )
})

test('every rule is enabled', () => {
  for (const rules of Object.values(zone.phases)) for (const rule of rules) expect(rule.enabled).toBe(true)
})

test('the firewall rules are in order', () => {
  expect(zone.phases['http_request_firewall_custom']?.map((rule) => rule.ref)).toEqual([
    'site-paths',
    'site-methods',
    'other-hosts',
  ])
})

// The edge strips the trailing dot from http.host, so no rule lists it: one
// that did would let a dotted Host skip the site rules.
test('no rule names the dotted host', () => {
  expect(expressionOf('http_request_firewall_custom', 'other-hosts')).toBe('not http.host in {"agent-gossip.com"}')
  for (const rules of Object.values(zone.phases)) {
    for (const rule of rules) expect(rule.expression).not.toContain('"agent-gossip.com."')
  }
})

test('the rate limit is what the Free plan takes', () => {
  const rule = zone.phases['http_ratelimit']?.[0]
  expect(rule?.expression).toBe('http.request.uri.path ne ""')
  expect(rule?.ratelimit).toEqual({
    characteristics: ['cf.colo.id', 'ip.src'],
    period: 10,
    requests_per_period: 120,
    mitigation_timeout: 10,
  })
})

test('settings', () => {
  expect(zone.settings).toEqual({
    browser_cache_ttl: 0,
    min_tls_version: '1.2',
    ssl: 'strict',
    always_use_https: 'off',
  })
  expect(zone.smartTieredCache).toBe(true)
})

test('the zone relies on URL normalization of the incoming URL', () => {
  expect(zone.urlNormalization).toEqual({ scope: 'incoming', type: 'cloudflare' })
})

test('HSTS has no includeSubDomains', () => {
  const rule = zone.phases['http_response_headers_transform']?.[0]
  expect(JSON.stringify(rule?.action_parameters)).toContain('"max-age=31536000"')
  expect(JSON.stringify(rule?.action_parameters)).not.toContain('includeSubDomains')
})

describe('the query strip', () => {
  test('is written as the rule says', () => {
    expect(expressionOf('http_request_transform', 'site-strip-query')).toBe(
      '(http.host eq "agent-gossip.com" and http.request.uri.query ne "" and http.request.uri.path ne "/app" ' +
        'and not starts_with(http.request.uri.path, "/cdn-cgi/"))',
    )
  })

  // The intent, case by case, for the reader of the expression above:
  // - /app?mesh=abc keeps its query, because server.ts copies it into the 308.
  // - /app/?mesh=abc is stripped at the edge (a rewrite: the browser URL keeps
  //   the query, and the page reads `mesh` there).
  // - /app/x.wasm?x=1 is stripped, so a random query cannot bypass the cache.
  // - /cdn-cgi/trace?x is Cloudflare's own endpoint and is left alone.
  test('exempts exactly /app and /cdn-cgi/', () => {
    const expression = expressionOf('http_request_transform', 'site-strip-query')
    expect(expression).toContain('http.request.uri.path ne "/app"')
    expect(expression).not.toContain('starts_with(http.request.uri.path, "/app")')
    expect(expression).toContain('not starts_with(http.request.uri.path, "/cdn-cgi/")')
  })
})

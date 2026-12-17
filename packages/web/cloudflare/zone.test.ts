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

test('a rate-limit expression references only the fields the Free plan allows', () => {
  for (const rule of zone.phases['http_ratelimit'] ?? []) {
    const outsideStrings = rule.expression.replace(/"[^"]*"/g, '""')
    const fields = outsideStrings.match(/\b[a-z_]+(\.[a-z_]+)+\b/g) ?? []
    expect(fields.length).toBeGreaterThan(0)
    for (const field of fields) expect(['http.request.uri.path', 'cf.bot_management.verified_bot']).toContain(field)
  }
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

test('the site host is dotted in other-hosts only', () => {
  expect(expressionOf('http_request_firewall_custom', 'other-hosts')).toBe(
    'not http.host in {"agent-gossip.com" "agent-gossip.com."}',
  )
  for (const ref of ['site-paths', 'site-methods']) {
    const expression = expressionOf('http_request_firewall_custom', ref)
    expect(expression).toContain('"agent-gossip.com"')
    expect(expression).not.toContain('"agent-gossip.com."')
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

// A tiny evaluator of the one expression that decides it: the strip rule
// matches a request when the query is not empty and the path does not start
// with "/app".
describe('the query strip', () => {
  const expression = expressionOf('http_request_transform', 'site-strip-query')
  const matches = (path: string, query: string): boolean => query !== '' && !path.startsWith('/app')

  test('is written as the rule says', () => {
    expect(expression).toBe(
      '(http.host eq "agent-gossip.com" and http.request.uri.query ne "" and not starts_with(http.request.uri.path, "/app"))',
    )
  })

  test('never matches a room', () => {
    expect(matches('/app/', 'mesh=abc')).toBe(false)
    expect(matches('/app', 'mesh=abc')).toBe(false)
    expect(matches('/app/app.js', 'v=1')).toBe(false)
  })

  test('matches a cache buster on a page', () => {
    expect(matches('/docs/', 'x=1')).toBe(true)
    expect(matches('/', 'x=1')).toBe(true)
  })
})

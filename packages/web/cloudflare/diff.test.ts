import { describe, expect, test } from 'bun:test'
import { diffPhase, diffSettings, normalizeRule, same, subset } from './diff.ts'

const rule = (ref: string, extra: Record<string, unknown> = {}) => ({
  ref,
  description: `rule ${ref}`,
  expression: 'true',
  action: 'block',
  enabled: true,
  ...extra,
})

describe('normalizeRule', () => {
  test('keeps the managed fields and drops the rest', () => {
    const live = { ...rule('a', { action_parameters: { x: 1 } }), id: 'abc', version: '3', last_updated: 'now', categories: [] }
    expect(normalizeRule(live)).toEqual(rule('a', { action_parameters: { x: 1 } }))
  })
})

describe('same', () => {
  test('ignores key order, not array order', () => {
    expect(same({ a: 1, b: { c: 2, d: 3 } }, { b: { d: 3, c: 2 }, a: 1 })).toBe(true)
    expect(same([1, 2], [2, 1])).toBe(false)
    expect(same({ a: 1 }, { a: 1, b: 2 })).toBe(false)
  })
})

describe('diffPhase', () => {
  test('no change when only the server fields differ', () => {
    expect(diffPhase([rule('a')], [{ ...rule('a'), id: '1', version: '2', last_updated: 'x' }])).toEqual([])
  })

  test('added and removed', () => {
    expect(diffPhase([rule('a'), rule('b')], [rule('a'), rule('c')])).toEqual([
      { kind: 'added', ref: 'b' },
      { kind: 'removed', ref: 'c' },
    ])
  })

  test('everything is added when the phase has no entrypoint yet', () => {
    expect(diffPhase([rule('a')], [])).toEqual([{ kind: 'added', ref: 'a' }])
  })

  test('changed lists the fields that differ', () => {
    const changes = diffPhase([rule('a', { expression: 'new' })], [rule('a', { expression: 'old' })])
    expect(changes).toEqual([
      { kind: 'changed', ref: 'a', fields: [{ field: 'expression', live: 'old', desired: 'new' }] },
    ])
  })

  test('a field missing live counts as changed', () => {
    const changes = diffPhase([rule('a', { ratelimit: { period: 10 } })], [rule('a')])
    expect(changes).toEqual([
      { kind: 'changed', ref: 'a', fields: [{ field: 'ratelimit', live: undefined, desired: { period: 10 } }] },
    ])
  })

  test('a disabled live rule is changed', () => {
    const changes = diffPhase([rule('a')], [rule('a', { enabled: false })])
    expect(changes[0]).toMatchObject({ kind: 'changed', ref: 'a' })
  })

  test('a different order is reported', () => {
    expect(diffPhase([rule('a'), rule('b')], [rule('b'), rule('a')])).toEqual([
      { kind: 'reordered', ref: 'a' },
      { kind: 'reordered', ref: 'b' },
    ])
  })
})

describe('diffSettings', () => {
  test('lists only what differs', () => {
    expect(diffSettings({ ssl: 'strict', min_tls_version: '1.2' }, { ssl: 'full', min_tls_version: '1.2' })).toEqual([
      { key: 'ssl', live: 'full', desired: 'strict' },
    ])
  })

  test('a setting missing live differs', () => {
    expect(diffSettings({ ssl: 'strict' }, {})).toEqual([{ key: 'ssl', live: undefined, desired: 'strict' }])
  })

  test('empty when equal', () => {
    expect(diffSettings({ browser_cache_ttl: 0 }, { browser_cache_ttl: 0 })).toEqual([])
  })
})

describe('subset', () => {
  test('live may have more keys, at any depth', () => {
    expect(subset({ a: 1 }, { a: 1, b: 2 })).toBe(true)
    expect(subset({ a: { b: 1 } }, { a: { b: 1, c: 2 } })).toBe(true)
    expect(subset({ a: 1 }, { a: 2 })).toBe(false)
    expect(subset({ a: 1 }, {})).toBe(false)
  })

  test('arrays match by position and length', () => {
    expect(subset(['a', 'b'], ['a', 'b'])).toBe(true)
    expect(subset(['a', 'b'], ['a', 'b', 'c'])).toBe(false)
    expect(subset([{ x: 1 }], [{ x: 1, y: 2 }])).toBe(true)
  })

  test('nothing desired matches anything', () => {
    expect(subset(undefined, { a: 1 })).toBe(true)
  })
})

describe('diffPhase with API defaults', () => {
  test('defaults in action_parameters and ratelimit are not a diff', () => {
    const desired = rule('a', { action_parameters: { cache: true }, ratelimit: { period: 10 } })
    const live = rule('a', { action_parameters: { cache: true, origin_error_page_passthru: false }, ratelimit: { period: 10, counting_expression: '' } })
    expect(diffPhase([desired], [live])).toEqual([])
  })

  test('a different value there is still a diff', () => {
    const desired = rule('a', { ratelimit: { period: 10 } })
    const live = rule('a', { ratelimit: { period: 60, counting_expression: '' } })
    expect(diffPhase([desired], [live])).toHaveLength(1)
  })

  test('the other fields stay exact', () => {
    expect(diffPhase([rule('a')], [rule('a', { description: 'x' })])).toHaveLength(1)
  })
})

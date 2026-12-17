import { describe, expect, test } from 'bun:test'
import { ZONES } from '../cloudflare/zone.ts'
import {
  ALLOWLIST_TEST,
  APPLY_ORDER,
  backupPath,
  isMissingEntrypoint,
  orderPhases,
  parseArgs,
  pollChecks,
  newState,
  restoreLines,
  rollbackLines,
  runSmoke,
  restoreSettingCommand,
  settingArgs,
  runCheck,
  smokeChecks,
} from './cloudflare.ts'

test('the allowlist test runs with the build required', () => {
  expect([...ALLOWLIST_TEST]).toEqual(['bun', 'test', 'cloudflare'])
})

describe('parseArgs', () => {
  test('plan takes no --yes and one --zone only', () => {
    expect(parseArgs(['plan', '--yes'])).toEqual({ ok: false, error: '--yes only goes with apply' })
    expect(parseArgs(['apply', '--zone', 'a.com', '--zone', 'b.com', '--yes'])).toEqual({ ok: false, error: '--zone given twice' })
  })

  test('plan needs no zone and takes no gate', () => {
    expect(parseArgs(['plan'])).toEqual({ ok: true, args: { command: 'plan', zone: undefined, yes: false } })
    expect(parseArgs(['plan', '--zone', 'agent-gossip.com'])).toEqual({
      ok: true,
      args: { command: 'plan', zone: 'agent-gossip.com', yes: false },
    })
  })

  test('apply needs --zone', () => {
    expect(parseArgs(['apply'])).toMatchObject({ ok: false })
    expect(parseArgs(['apply', '--yes'])).toMatchObject({ ok: false })
  })

  test('the --yes gate', () => {
    expect(parseArgs(['apply', '--zone', 'a.com'])).toEqual({ ok: true, args: { command: 'apply', zone: 'a.com', yes: false } })
    expect(parseArgs(['apply', '--zone', 'a.com', '--yes'])).toEqual({ ok: true, args: { command: 'apply', zone: 'a.com', yes: true } })
  })

  test('an unknown flag, command or argument', () => {
    expect(parseArgs(['plan', '--force'])).toEqual({ ok: false, error: 'unknown flag: --force' })
    expect(parseArgs(['destroy'])).toMatchObject({ ok: false })
    expect(parseArgs([])).toMatchObject({ ok: false })
    expect(parseArgs(['plan', 'extra'])).toMatchObject({ ok: false })
  })

  test('a flag missing its value', () => {
    expect(parseArgs(['plan', '--zone'])).toEqual({ ok: false, error: '--zone needs a value' })
    expect(parseArgs(['apply', '--zone', '--yes'])).toEqual({ ok: false, error: '--zone needs a value' })
  })
})

describe('orderPhases', () => {
  test('the firewall goes last, the unknown after the known', () => {
    expect(orderPhases(['http_request_firewall_custom', 'http_ratelimit', 'http_request_transform'])).toEqual([
      'http_request_transform',
      'http_ratelimit',
      'http_request_firewall_custom',
    ])
    expect(orderPhases(['other_b', 'http_request_firewall_custom', 'other_a'])).toEqual([
      'http_request_firewall_custom',
      'other_b',
      'other_a',
    ])
  })

  test('every phase zone.ts manages has a place in the order', () => {
    for (const zone of Object.values(ZONES)) for (const phase of Object.keys(zone.phases)) expect(APPLY_ORDER).toContain(phase)
  })
})

describe('isMissingEntrypoint', () => {
  test('only the 10003 error', () => {
    expect(isMissingEntrypoint('┌ APIError\n│ [10003] could not find entrypoint ruleset in the http_ratelimit phase\n│ 404 Not Found')).toBe(true)
    expect(isMissingEntrypoint('│ 404 Not Found · HTTP /zones/x/rulesets/phases/p/entrypoint')).toBe(false)
    expect(isMissingEntrypoint('│ [10000] Authentication error\n│ 403 Forbidden')).toBe(false)
    expect(isMissingEntrypoint('')).toBe(false)
  })
})

describe('backupPath', () => {
  test('is under cloudflare/backups with a file-safe UTC stamp', () => {
    expect(backupPath('agent-gossip.com', 'http_ratelimit', new Date('2026-12-17T21:05:09.123Z'))).toBe(
      'cloudflare/backups/agent-gossip.com/http_ratelimit.2026-12-17T21-05-09Z.json',
    )
  })
})

describe('smoke checks', () => {
  test('the checks of agent-gossip.com', () => {
    const plan = smokeChecks('agent-gossip.com')
    expect(plan.error).toBeNull()
    expect(plan.canary.map((c) => [c.url, c.status])).toEqual([['https://agent-gossip.com/.env', 403]])
    expect(plan.allow.map((c) => [c.url, c.status])).toEqual([
      ['https://agent-gossip.com/', 200],
      ['https://agent-gossip.com/docs/', 200],
      ['https://agent-gossip.com/app/?mesh=abc', 200],
      ['https://agent-gossip.com/cdn-cgi/trace', 200],
    ])
  })

  test('a zone with nothing to check is an error, not 0/0', () => {
    expect(smokeChecks('example.com').error).toContain('nothing to check')
  })

  test('every zone of zone.ts has checks', () => {
    for (const name of Object.keys(ZONES)) expect(smokeChecks(name).error).toBeNull()
  })
})

describe('runCheck', () => {
  const answer = (status: number): typeof fetch => (async () => new Response(null, { status })) as unknown as typeof fetch

  test('the status', async () => {
    expect(await runCheck({ url: 'u', status: 200 }, answer(200))).toBeNull()
    expect(await runCheck({ url: 'u', status: 403 }, answer(429))).toContain('got 429')
    expect(await runCheck({ url: 'u', status: 200 }, answer(530))).toContain('got 530')
  })

  test('a failed fetch is a failure, not a throw', async () => {
    const boom = (async () => {
      throw new Error('timed out')
    }) as unknown as typeof fetch
    expect(await runCheck({ url: 'u', status: 200 }, boom)).toBe('u: timed out')
  })

  test('every fetch gets a timeout signal and does not follow redirects', async () => {
    let init: RequestInit | undefined
    const spy = (async (_url: unknown, options?: RequestInit) => {
      init = options
      return new Response(null, { status: 200 })
    }) as unknown as typeof fetch
    await runCheck({ url: 'u', status: 200 }, spy)
    expect(init?.signal).toBeInstanceOf(AbortSignal)
    expect(init?.redirect).toBe('manual')
  })
})

// A clock that only moves when something sleeps, plus the time a check takes.
function fakeClock(): { clock: { sleep: (ms: number) => Promise<void>; now: () => number }; time: () => number } {
  let t = 0
  return {
    clock: {
      sleep: async (ms) => {
        t += ms
      },
      now: () => t,
    },
    time: () => t,
  }
}

describe('pollChecks', () => {
  test('stops as soon as the checks pass', async () => {
    const { clock, time } = fakeClock()
    let runs = 0
    const run = async (): Promise<string | null> => (++runs < 3 ? 'not yet' : null)
    expect(await pollChecks([{ url: 'u', status: 200 }], run, clock)).toEqual([])
    expect(runs).toBe(3)
    expect(time()).toBe(10_000)
  })

  test('gives up after 120 s of wall-clock time, not of sleeps', async () => {
    const { clock, time } = fakeClock()
    let runs = 0
    // Each run itself takes 5 s.
    const run = async (): Promise<string | null> => {
      await clock.sleep(5_000)
      return `fail ${++runs}`
    }
    const failures = await pollChecks([{ url: 'u', status: 200 }], run, clock, 5_000, 120_000)
    expect(time()).toBeGreaterThanOrEqual(120_000)
    expect(time()).toBeLessThan(135_000)
    expect(failures).toEqual([`fail ${runs}`])
    expect(runs).toBeLessThan(25)
  })
})

describe('runSmoke', () => {
  const plan = {
    error: null,
    canary: [{ url: 'canary', status: 403 }],
    allow: [{ url: 'allow-a', status: 200 }, { url: 'allow-b', status: 200 }],
  }
  const runWith = (bad: string[]) => async (check: { url: string }): Promise<string | null> => (bad.includes(check.url) ? `${check.url} bad` : null)

  test('all good', async () => {
    expect(await runSmoke(plan, runWith([]), fakeClock().clock, false)).toEqual([])
  })

  test('the allow checks run and are reported even when the canary never turns 403', async () => {
    const failures = await runSmoke(plan, runWith(['canary', 'allow-b']), fakeClock().clock, true)
    expect(failures).toEqual(['canary bad', 'allow-b bad'])
  })

  test('with live firewall rules the allow checks repeat 6 times, 10 s apart, once the canary passes', async () => {
    const { clock, time } = fakeClock()
    let rounds = 0
    const run = async (check: { url: string }): Promise<string | null> => {
      if (check.url === 'allow-a') rounds++
      // allow-a breaks on the fourth round.
      return check.url === 'allow-a' && rounds === 4 ? 'allow-a went bad' : null
    }
    expect(await runSmoke(plan, run, clock, true)).toEqual(['allow-a went bad'])
    expect(rounds).toBe(7)
    expect(time()).toBe(60_000)
  })

  test('without it the allow checks run once', async () => {
    let rounds = 0
    const run = async (check: { url: string }): Promise<string | null> => {
      if (check.url === 'allow-a') rounds++
      return null
    }
    await runSmoke(plan, run, fakeClock().clock, false)
    expect(rounds).toBe(1)
  })

  test('a plan with an error fails without running anything', async () => {
    expect(await runSmoke({ ...plan, error: 'nothing to check' }, runWith([]), fakeClock().clock, true)).toEqual(['nothing to check'])
  })
})

describe('restoreLines', () => {
  const base = 'cf rulesets entrypoint replace http_request_firewall_custom --zone agent-gossip.com'

  test('without a backup it empties the phase', () => {
    expect(restoreLines('agent-gossip.com', undefined, true)).toEqual([`${base} --body '{"rules":[]}'`])
  })

  test('with a backup it sends back its rules without the read-only fields', () => {
    const [line] = restoreLines('agent-gossip.com', '/repo/cloudflare/backups/x.json', true)
    expect(line).toContain(base)
    expect(line).toContain('(.rules // [])[] | del(.id, .version, .last_updated)')
    expect(line).toContain('/repo/cloudflare/backups/x.json')
  })

  test('without jq it says so and offers the empty form', () => {
    const lines = restoreLines('agent-gossip.com', '/repo/x.json', false)
    expect(lines[0]).toContain('needs jq')
    expect(lines[1]).toBe(`${base} --body '{"rules":[]}'`)
  })
})

describe('rollbackLines', () => {
  const change = { key: 'ssl', live: 'full', desired: 'strict' }

  test('the firewall restore only when this run wrote the firewall phase', () => {
    const state = newState()
    state.phases.push('http_request_firewall_custom')
    expect(rollbackLines('z.com', state, true).join('\n')).toContain('put the firewall rules back')
    expect(rollbackLines('z.com', state, true).join('\n')).toContain(`'{"rules":[]}'`)
  })

  test('otherwise it lists what the run changed, with the setting restores', () => {
    const state = newState()
    state.phases.push('http_ratelimit')
    state.backups.set('http_ratelimit', '/repo/b.json')
    state.settings.push(change)
    const text = rollbackLines('z.com', state, true).join('\n')
    expect(text).toContain('did not write the firewall rules')
    expect(text).toContain('phase http_ratelimit (backup: /repo/b.json)')
    expect(text).toContain(`cf zones settings edit ssl --zone z.com --body '{"value":"full"}'`)
    expect(text).not.toContain('put the firewall rules back')
  })

  test('a backup of the firewall is used', () => {
    const state = newState()
    state.phases.push('http_request_firewall_custom')
    state.backups.set('http_request_firewall_custom', '/repo/fw.json')
    expect(rollbackLines('z.com', state, true).join('\n')).toContain('/repo/fw.json')
  })
})

describe('settings', () => {
  test('the cf arguments of each kind of setting', () => {
    expect(settingArgs('z.com', 'ssl', 'strict')).toEqual(['zones', 'settings', 'edit', 'ssl', '--zone', 'z.com', '--body', '{"value":"strict"}'])
    expect(settingArgs('z.com', 'smartTieredCache', true).slice(0, 4)).toEqual(['cache', 'settings', 'smart-tiered-cache', 'edit'])
    expect(settingArgs('z.com', 'smartTieredCache', true).at(-1)).toBe('{"value":"on"}')
    expect(settingArgs('z.com', 'smartTieredCache', false).at(-1)).toBe('{"value":"off"}')
    expect(settingArgs('z.com', 'urlNormalization', { scope: 'incoming', type: 'cloudflare' })).toEqual([
      'url-normalization',
      'update',
      '--zone',
      'z.com',
      '--body',
      '{"scope":"incoming","type":"cloudflare"}',
    ])
  })

  test('the restore command is built from the live value', () => {
    expect(restoreSettingCommand('z.com', 'ssl', 'full')).toBe(`cf zones settings edit ssl --zone z.com --body '{"value":"full"}'`)
    expect(restoreSettingCommand('z.com', 'browser_cache_ttl', 14400)).toBe(
      `cf zones settings edit browser_cache_ttl --zone z.com --body '{"value":14400}'`,
    )
    expect(restoreSettingCommand('z.com', 'urlNormalization', { scope: 'none', type: 'rfc3986' })).toBe(
      `cf url-normalization update --zone z.com --body '{"scope":"none","type":"rfc3986"}'`,
    )
  })
})

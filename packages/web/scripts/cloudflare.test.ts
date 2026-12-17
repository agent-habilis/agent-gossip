import { describe, expect, test } from 'bun:test'
import { ZONES } from '../cloudflare/zone.ts'
import {
  ALLOWLIST_TEST,
  ALLOWLIST_TEST_TIMEOUT_MS,
  APPLY_ORDER,
  backupPath,
  isMissingEntrypoint,
  orderPhases,
  parseArgs,
  homeFindings,
  homePageWithRetry,
  freshSetting,
  linkedImages,
  liveAssets,
  pollChecks,
  newState,
  restoreLines,
  rollbackLines,
  record,
  runSmoke,
  smokeReport,
  restoreSettingCommand,
  settingArgs,
  shellQuote,
  statusesOf,
  runCheck,
  smokeChecks,
} from './cloudflare.ts'

test('the allowlist test runs with the build required, and is killed after 120 s', () => {
  expect([...ALLOWLIST_TEST]).toEqual(['bun', 'test', 'cloudflare'])
  expect(ALLOWLIST_TEST_TIMEOUT_MS).toBe(120_000)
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

  test('smoke needs --zone and takes no --yes', () => {
    expect(parseArgs(['smoke', '--zone', 'a.com'])).toEqual({ ok: true, args: { command: 'smoke', zone: 'a.com', yes: false } })
    expect(parseArgs(['smoke'])).toMatchObject({ ok: false })
    expect(parseArgs(['smoke', '--zone', 'a.com', '--yes'])).toEqual({ ok: false, error: '--yes only goes with apply' })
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
    const plan = smokeChecks('agent-gossip.com', ['/_next/static/a.js'])
    expect(plan.error).toBeNull()
    expect(plan.canary.map((c) => [c.url, c.status])).toEqual([['https://agent-gossip.com/.env', 403]])
    expect(plan.allow.map((c) => [c.url, c.status])).toEqual([
      ['https://agent-gossip.com/', 200],
      ['https://agent-gossip.com/docs/', 200],
      ['https://agent-gossip.com/app/?mesh=abc', 200],
      ['https://agent-gossip.com/cdn-cgi/trace', 200],
      ['https://agent-gossip.com/_next/static/a.js', 200],
      ['https://agent-gossip.com/og.png', [200, 301]],
      ['https://agent-gossip.com/app?mesh=abc', 308],
      ['http://agent-gossip.com/app?mesh=abc', 301],
    ])
  })

  test('og.png is checked as a 200 when the page links it, else as a 200 or a 301', () => {
    const linked = smokeChecks('agent-gossip.com', ['/og.png']).allow.filter((c) => c.url.endsWith('/og.png'))
    expect(linked.map((c) => c.status)).toEqual([200])
    const alias = smokeChecks('agent-gossip.com').allow.filter((c) => c.url.endsWith('/og.png'))
    expect(alias.map((c) => c.status)).toEqual([[200, 301]])
  })

  test('the redirects must keep the query', () => {
    const plan = smokeChecks('agent-gossip.com')
    expect(plan.allow.at(-2)).toMatchObject({ header: 'location', headerValue: '/app/?mesh=abc' })
    expect(plan.allow.at(-1)).toMatchObject({ header: 'location', headerValue: 'https://agent-gossip.com/app?mesh=abc' })
  })

  test('a zone with nothing to check is an error, not 0/0', () => {
    expect(smokeChecks('example.com').error).toContain('nothing to check')
  })

  test('every zone of zone.ts has checks', () => {
    for (const name of Object.keys(ZONES)) expect(smokeChecks(name).error).toBeNull()
  })
})

describe('liveAssets', () => {
  const html = `<!DOCTYPE html><html><head>
    <link rel="stylesheet" href="/_next/static/chunks/aaa.css"/>
    <script src="/_next/static/chunks/bbb.js?v=1" async=""></script>
    <a href="/docs/">docs</a><img src="/video/x.png">
  </head></html>`

  test('the first _next/static URL of the page, the app entry and pagefind', () => {
    expect(liveAssets(html)).toEqual({
      paths: ['/_next/static/chunks/aaa.css', '/app/main.js', '/_pagefind/pagefind.js'],
      problems: [],
    })
  })

  test('a page with no _next/static URL is a problem, the fixed files are still checked', () => {
    const { paths, problems } = liveAssets('<a href="/docs/">docs</a><p>/_next/static/x.js</p>')
    expect(paths).toEqual(['/app/main.js', '/_pagefind/pagefind.js'])
    expect(problems).toEqual(['the home page references no /_next/static/ file to check'])
  })
})

describe('linkedImages', () => {
  const html = `<head>
    <link rel="icon" href="/favicon.svg"/>
    <link rel="stylesheet" href="/_next/static/a.css"/>
    <link rel="shortcut icon" href="https://agent-gossip.com/fav.ico?v=2">
    <meta property="og:image" content="https://agent-gossip.com/og.png"/>
    <meta property="og:image:width" content="1200"/>
    <meta name="twitter:image" content="https://agent-gossip.com/og.png"/>
    <meta content="https://elsewhere.example/x.png" property="og:image"/>
    <meta name="twitter:card" content="summary_large_image"/>
  </head>`

  test('og:image, twitter:image and icons on the host, once each, as paths', () => {
    expect(linkedImages(html, 'agent-gossip.com')).toEqual({ paths: ['/favicon.svg', '/fav.ico?v=2', '/og.png'], notes: [] })
  })

  test('another host, other tags and the size metas are left out', () => {
    expect(linkedImages(html, 'agent-gossip.com').paths).not.toContain('/x.png')
    expect(linkedImages('<meta property="og:image:width" content="1200"/>', 'agent-gossip.com').paths).toEqual([])
  })

  test('a malformed value is skipped with a note, not thrown', () => {
    const { paths, notes } = linkedImages(
      '<meta property="og:image" content="http://[bad"/><meta name="twitter:image" content="/t.png"/><link rel="icon" href="/i.svg"/>',
      'agent-gossip.com',
    )
    expect(paths).toEqual(['/t.png', '/i.svg'])
    expect(notes).toEqual(['skipped a malformed og:image: http://[bad'])
  })

  test('a page with none says so, once for each kind', () => {
    expect(linkedImages('<p>hi</p>', 'agent-gossip.com')).toEqual({
      paths: [],
      notes: ['the home page has no og:image', 'the home page has no twitter:image', 'the home page has no icon'],
    })
  })
})

describe('homeFindings', () => {
  const page = '<script src="/_next/static/a.js"></script><link rel="icon" href="/i.svg"/>'

  test('a page that reads gives its files, the linked images and the notes', () => {
    const found = homeFindings({ html: page, problem: null }, 'agent-gossip.com')
    expect(found.paths).toEqual(['/_next/static/a.js', '/app/main.js', '/_pagefind/pagefind.js', '/i.svg'])
    expect(found.problems).toEqual([])
    expect(found.notes).toEqual(['the home page has no og:image', 'the home page has no twitter:image'])
  })

  test('a page that cannot be read is one problem, with no second one and no notes', () => {
    const found = homeFindings({ html: '', problem: 'https://z.com/: got 503, expected 200' }, 'agent-gossip.com')
    expect(found.problems).toEqual(['https://z.com/: got 503, expected 200'])
    expect(found.notes).toEqual([])
  })
})

describe('runCheck', () => {
  const answer = (status: number): typeof fetch => (async () => new Response(null, { status })) as unknown as typeof fetch

  test('the status', async () => {
    expect(await runCheck({ url: 'u', status: 200 }, answer(200))).toBeNull()
    expect(await runCheck({ url: 'u', status: 403 }, answer(429))).toContain('got 429')
    expect(await runCheck({ url: 'u', status: 200 }, answer(530))).toContain('got 530')
  })

  test('a check may accept several statuses', async () => {
    const check = { url: 'u', status: [200, 301] }
    expect(await runCheck(check, answer(200))).toBeNull()
    expect(await runCheck(check, answer(301))).toBeNull()
    expect(await runCheck(check, answer(404))).toBe('u: got 404, expected 200 or 301')
  })

  test('the header and its value, when one is expected', async () => {
    const withHeader = (headers: Record<string, string>): typeof fetch =>
      (async () => new Response(null, { status: 308, headers })) as unknown as typeof fetch
    const check = { url: 'u', status: 308, header: 'location', headerValue: '/app/?mesh=abc' }
    expect(await runCheck(check, withHeader({ location: '/app/?mesh=abc' }))).toBeNull()
    expect(await runCheck(check, withHeader({}))).toContain('no location header')
    expect(await runCheck(check, withHeader({ location: '/app/' }))).toContain('expected "/app/?mesh=abc"')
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

describe('failuresOf through pollChecks', () => {
  test('hands a check to the runner alone, so the index is not its fetcher', async () => {
    const seen: unknown[][] = []
    const run = async (...args: unknown[]): Promise<string | null> => {
      seen.push(args)
      return null
    }
    await pollChecks([{ url: 'a', status: 200 }, { url: 'b', status: 200 }], run, fakeClock().clock)
    expect(seen.map((args) => args.length)).toEqual([1, 1])
  })
})

describe('homePageWithRetry', () => {
  const bad = { html: '', problem: 'unreadable' }
  const good = { html: '<p>ok</p>', problem: null }

  test('returns the first good read without waiting', async () => {
    const { clock, time } = fakeClock()
    expect(await homePageWithRetry(async () => good, clock)).toEqual(good)
    expect(time()).toBe(0)
  })

  test('tries again, 5 s apart, and gives up after 3 retries', async () => {
    const { clock, time } = fakeClock()
    let reads = 0
    expect(await homePageWithRetry(async () => (++reads, bad), clock)).toEqual(bad)
    expect(reads).toBe(4)
    expect(time()).toBe(15_000)
  })

  test('stops at the first good read', async () => {
    const { clock, time } = fakeClock()
    let reads = 0
    expect(await homePageWithRetry(async () => (++reads < 3 ? bad : good), clock)).toEqual(good)
    expect(time()).toBe(10_000)
  })
})

describe('smokeReport', () => {
  const plan = {
    error: null,
    canary: [{ url: 'https://z.com/.env', status: 403 }],
    allow: [{ url: 'https://z.com/', status: 200 }, { url: 'https://z.com/docs/', status: 200 }],
  }

  test('every check is listed, with its status or its failure, and the totals', () => {
    const results = new Map<string, string | null>([
      ['https://z.com/.env', null],
      ['https://z.com/', 'https://z.com/: got 500, expected 200'],
      ['https://z.com/docs/', null],
    ])
    expect(smokeReport(plan, results)).toEqual({
      lines: ['  ok    403 https://z.com/.env', '  FAIL  https://z.com/: got 500, expected 200', '  ok    200 https://z.com/docs/'],
      passed: 2,
      total: 3,
    })
  })

  test('a check that never ran says so and does not count as passed', () => {
    const report = smokeReport(plan, new Map())
    expect(report.passed).toBe(0)
    expect(report.lines[0]).toBe('  not run  https://z.com/.env')
  })

  test('a home page problem is a failed check in the total', () => {
    const results = new Map<string, string | null>([
      ['https://z.com/.env', null],
      ['https://z.com/', null],
      ['https://z.com/docs/', null],
    ])
    const report = smokeReport(plan, results, ['https://z.com/: got 503, expected 200'])
    expect(report.lines.at(-1)).toBe('  FAIL  https://z.com/: got 503, expected 200')
    expect([report.passed, report.total]).toEqual([3, 4])
  })
})

describe('record', () => {
  const plan = { error: null, canary: [{ url: 'canary', status: 403 }], allow: [{ url: 'allow', status: 200 }] }

  test('a canary keeps its last result: it may fail until the rules have spread', () => {
    const results = new Map<string, string | null>()
    record(plan, results, plan.canary[0]!, 'canary: not yet')
    record(plan, results, plan.canary[0]!, null)
    expect(results.get('canary')).toBeNull()
  })

  test('an allow check keeps any failure, even when a later round passes', () => {
    const results = new Map<string, string | null>()
    record(plan, results, plan.allow[0]!, null)
    record(plan, results, plan.allow[0]!, 'allow: 530')
    record(plan, results, plan.allow[0]!, null)
    expect(results.get('allow')).toBe('allow: 530')
  })
})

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
    expect(failures).toEqual(['canary: canary bad', 'round 1/7: allow-b bad'])
  })

  test('with live firewall rules the allow checks repeat 6 times, 10 s apart, once the canary passes', async () => {
    const { clock, time } = fakeClock()
    let rounds = 0
    const run = async (check: { url: string }): Promise<string | null> => {
      if (check.url === 'allow-a') rounds++
      // allow-a breaks on the fourth round.
      return check.url === 'allow-a' && rounds === 4 ? 'allow-a went bad' : null
    }
    expect(await runSmoke(plan, run, clock, true)).toEqual(['round 4/7: allow-a went bad'])
    expect(rounds).toBe(7)
    expect(time()).toBe(60_000)
  })

  test('a canary limit of 0 tries the canary once', async () => {
    const { clock, time } = fakeClock()
    let tries = 0
    const run = async (check: { url: string }): Promise<string | null> => {
      if (check.url === 'canary') tries++
      return check.url === 'canary' ? 'canary bad' : null
    }
    expect(await runSmoke(plan, run, clock, false, 0)).toEqual(['canary: canary bad'])
    expect(tries).toBe(1)
    expect(time()).toBe(0)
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
  const firewall = 'http_request_firewall_custom'

  test('without a backup it empties the phase', () => {
    expect(restoreLines('agent-gossip.com', firewall, undefined, true)).toEqual([`${base} --body '{"rules":[]}'`])
  })

  test('with a backup it sends back its rules without the read-only fields', () => {
    const [line] = restoreLines('agent-gossip.com', firewall, '/repo/cloudflare/backups/x.json', true)
    expect(line).toContain(base)
    expect(line).toContain('(.rules // [])[] | del(.id, .version, .last_updated)')
    expect(line).toContain(`'/repo/cloudflare/backups/x.json'`)
  })

  test('cf runs only when jq succeeded, so a failed read cannot send an empty body', () => {
    const [line] = restoreLines('agent-gossip.com', firewall, '/repo/x.json', true)
    expect(line).toMatch(/^body=\$\(jq -c .* '\/repo\/x\.json'\) && cf rulesets entrypoint replace /)
    expect(line).toEndWith('--body "$body"')
  })

  test('a backup path with a space or a quote is one shell word', () => {
    const [spaced] = restoreLines('agent-gossip.com', firewall, '/my repo/x y.json', true)
    expect(spaced).toContain(`'/my repo/x y.json'`)
    const [quoted] = restoreLines('agent-gossip.com', firewall, `/it's/x.json`, true)
    expect(quoted).toContain(`'/it'\\''s/x.json'`)
  })

  test('without jq it says so and offers the empty form', () => {
    const lines = restoreLines('agent-gossip.com', firewall, '/repo/x.json', false)
    expect(lines[0]).toContain('needs jq')
    expect(lines[1]).toBe(`${base} --body '{"rules":[]}'`)
  })

  test('names the phase it restores', () => {
    expect(restoreLines('z.com', 'http_request_cache_settings', undefined, true)[0]).toContain('replace http_request_cache_settings --zone z.com')
  })
})

describe('rollbackLines', () => {
  const change = { key: 'ssl', live: 'full', desired: 'strict' }
  const firewall = 'http_request_firewall_custom'

  test('the firewall restore when this run wrote the firewall phase', () => {
    const state = newState()
    state.phases.push(firewall)
    expect(rollbackLines('z.com', state, true).join('\n')).toContain('put the firewall rules back')
    expect(rollbackLines('z.com', state, true).join('\n')).toContain(`'{"rules":[]}'`)
  })

  test('with the firewall written, every other backup of the run is listed with its restore', () => {
    const state = newState()
    state.phases.push('http_request_cache_settings', firewall)
    state.backups.set('http_request_cache_settings', '/repo/cache.json')
    const text = rollbackLines('z.com', state, true).join('\n')
    expect(text).toContain('put the firewall rules back')
    expect(text).toContain('to put http_request_cache_settings back:')
    expect(text).toContain('replace http_request_cache_settings --zone z.com --body "$body"')
    expect(text).toContain('/repo/cache.json')
  })

  test('a phase without a backup says that its restore empties it', () => {
    const state = newState()
    state.phases.push('http_ratelimit')
    const text = rollbackLines('z.com', state, true).join('\n')
    expect(text).toContain('to put http_ratelimit back (it had no live ruleset, so this empties it):')
    expect(text).toContain(`replace http_ratelimit --zone z.com --body '{"rules":[]}'`)
  })

  test('without the firewall it lists what the run changed, with the setting restores', () => {
    const state = newState()
    state.phases.push('http_ratelimit')
    state.backups.set('http_ratelimit', '/repo/b.json')
    state.settings.push(change)
    const text = rollbackLines('z.com', state, true).join('\n')
    expect(text).toContain('did not write the firewall rules')
    expect(text).toContain('/repo/b.json')
    expect(text).toContain(`cf zones settings edit ssl --zone z.com --body '{"value":"full"}'`)
    expect(text).not.toContain('put the firewall rules back')
  })

  test('a backup of the firewall is used', () => {
    const state = newState()
    state.phases.push(firewall)
    state.backups.set(firewall, '/repo/fw.json')
    expect(rollbackLines('z.com', state, true).join('\n')).toContain('/repo/fw.json')
  })

  test('it starts with the advice to look again before restoring', () => {
    const state = newState()
    state.phases.push(firewall)
    expect(rollbackLines('z.com', state, true)[0]).toBe(
      'one slow answer can fail a round: run `bun run cf:smoke --zone z.com` again before restoring anything',
    )
  })

  test('every written phase and setting is listed under the firewall line, each with its restore', () => {
    const state = newState()
    state.phases.push('http_request_cache_settings', 'http_ratelimit', firewall)
    state.backups.set('http_request_cache_settings', '/repo/cache.json')
    state.settings.push(change)
    const lines = rollbackLines('z.com', state, true)
    const text = lines.join('\n')
    const at = (needle: string): number => lines.findIndex((line) => line.includes(needle))
    // The settings come first, then the firewall, then the other phases.
    expect(at('settings (a 5xx')).toBeLessThan(at('to put the firewall rules back:'))
    expect(at('to put the firewall rules back:')).toBeLessThan(at('to put http_request_cache_settings back'))
    expect(text).toContain('most likely ssl')
    expect(text).toContain('replace http_request_cache_settings --zone z.com')
    expect(text).toContain(`replace http_ratelimit --zone z.com --body '{"rules":[]}'`)
    expect(text).toContain(`cf zones settings edit ssl --zone z.com --body '{"value":"full"}'`)
  })

  test('nothing written yet', () => {
    expect(rollbackLines('z.com', newState(), true).join('\n')).toContain('nothing was written yet')
  })
})

describe('shellQuote', () => {
  test('one word, whatever the string holds', () => {
    expect(shellQuote('/a b/c')).toBe(`'/a b/c'`)
    expect(shellQuote(`it's`)).toBe(`'it'\\''s'`)
    expect(shellQuote('$(rm -rf x)')).toBe(`'$(rm -rf x)'`)
  })
})

describe('freshSetting', () => {
  test('the live value is read at the write, not taken from the plan', async () => {
    const planned = { key: 'ssl', live: 'full', desired: 'strict' }
    const fresh = await freshSetting(planned, async (key) => (key === 'ssl' ? 'flexible' : undefined))
    expect(fresh).toEqual({ key: 'ssl', live: 'flexible', desired: 'strict' })
    expect(planned.live).toBe('full')
  })
})

describe('statusesOf', () => {
  test('one status or several', () => {
    expect(statusesOf({ url: 'u', status: 200 })).toEqual([200])
    expect(statusesOf({ url: 'u', status: [200, 301] })).toEqual([200, 301])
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

import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import { rm } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'

import { createVersionService, rateLimitKey } from './server'

// Runs the real server against its real document root, so the fixtures are
// written into out/ under a name no build produces, and removed afterwards.
const DIST = fileURLToPath(new URL('./out/', import.meta.url))
const FIXTURE = '__server-test__'
const CHUNK = `_next/static/${FIXTURE}.js`
// Below the OS ephemeral range, and apart from each other.
const PORT = 20000 + Math.floor(Math.random() * 5000)
// A range of its own, so parallel runs never meet on 9090 or on each other.
const METRICS_PORT = 25000 + Math.floor(Math.random() * 5000)

const TARGETS = [
  'x86_64-unknown-linux-gnu',
  'aarch64-unknown-linux-gnu',
  'aarch64-apple-darwin',
  'x86_64-apple-darwin',
]

type ReleaseOptions = { draft?: boolean; prerelease?: boolean; missing?: string }

const release = (tag: string, options: ReleaseOptions = {}) => ({
  tag_name: tag,
  draft: options.draft ?? false,
  prerelease: options.prerelease ?? false,
  assets: TARGETS.filter((target) => target !== options.missing).map((target) => ({
    name: `agent-gossip-${tag}-${target}.tar.gz`,
  })),
})

let server: ReturnType<typeof Bun.spawn>
// Stands in for the GitHub releases API: the spawned server cannot take an
// injected fetch, so it is pointed at this through GITHUB_RELEASES_URL.
const githubHits: (string | null)[] = []
const github = Bun.serve({
  port: 0,
  async fetch(req) {
    githubHits.push(req.headers.get('user-agent'))
    // A data: URL through Bun's own fetch yields a native Response; the global
    // one is happy-dom's, which Bun.serve refuses.
    const body = encodeURIComponent(JSON.stringify([release('v0.21.0'), release('v0.20.2')]))
    return Bun.fetch(`data:application/json,${body}`)
  },
})

// Bun's own fetch, not the global: the workspace preload registers happy-dom,
// whose fetch replaces it and never reaches a real socket.
const get = (path: string, headers?: Record<string, string>) =>
  Bun.fetch(`http://127.0.0.1:${PORT}${path}`, { headers, redirect: 'manual' })

beforeAll(async () => {
  await Bun.write(`${DIST}${FIXTURE}/page/index.html`, '<p>fixture</p>')
  await Bun.write(`${DIST}${CHUNK}`, '')
  server = Bun.spawn(['bun', fileURLToPath(new URL('./server.ts', import.meta.url))], {
    env: {
      ...process.env,
      PORT: String(PORT),
      METRICS_PORT: String(METRICS_PORT),
      GITHUB_RELEASES_URL: `http://127.0.0.1:${github.port}/releases`,
    },
    stdout: 'ignore',
  })
  for (let attempt = 0; ; attempt++) {
    try {
      await get('/')
      await getMetrics()
      return
    } catch (error) {
      if (attempt > 100) throw error
      await Bun.sleep(50)
    }
  }
})

afterAll(async () => {
  server.kill()
  await github.stop(true)
  await rm(`${DIST}${FIXTURE}`, { recursive: true, force: true })
  await rm(`${DIST}${CHUNK}`, { force: true })
})

describe('server', () => {
  test('redirects a directory path to its slashed form', async () => {
    const res = await get(`/${FIXTURE}/page?q=1`)
    expect(res.status).toBe(308)
    expect(res.headers.get('location')).toBe(`/${FIXTURE}/page/?q=1`)
  })

  test('serves the directory index at the slashed path', async () => {
    const res = await get(`/${FIXTURE}/page/`)
    expect(res.status).toBe(200)
    expect(await res.text()).toBe('<p>fixture</p>')
  })

  test('redirects the old changelog page to the GitHub releases', async () => {
    for (const path of ['/docs/changelog', '/docs/changelog/', '/docs/changelog/index.html']) {
      const res = await get(path)
      expect({ path, status: res.status }).toEqual({ path, status: 308 })
      expect(res.headers.get('location')).toBe('https://github.com/agent-habilis/agent-gossip/releases')
    }
  })

  test('still 404s a path with neither a file nor an index', async () => {
    expect((await get(`/${FIXTURE}/nope`)).status).toBe(404)
  })

  // The site is a static export, so there is no dynamic path left to serve: a
  // bare segment that no exported file matches is simply not a page.
  test('404s a bare segment rather than falling back to an app shell', async () => {
    expect((await get('/room')).status).toBe(404)
  })

  test("caches Next's content-hashed chunks forever", async () => {
    const res = await get(`/${CHUNK}`)
    expect(res.headers.get('cache-control')).toContain('immutable')
  })

  // A Location built from the request rather than from disk is an open
  // redirect: `%5C` decodes to a backslash, which the URL standard reads as a
  // slash, so `/\evil.com/../x/` resolves against evil.com. Asserting the shape
  // rather than one payload is what makes this catch the next variant too.
  test('never puts a request-controlled host in a redirect', async () => {
    for (const path of [
      `/%5Cevil.com%2f..%2f${FIXTURE}%2fpage`,
      `//${FIXTURE}/page`,
      `/${FIXTURE}%2f%0d%0aX-Injected:1%2f..%2f${FIXTURE}/page`,
    ]) {
      const location = (await get(path)).headers.get('location')
      if (location === null) continue
      expect({ path, location }).toEqual({ path, location: `/${FIXTURE}/page/` })
    }
  })

  test('rejects a malformed path rather than throwing', async () => {
    expect((await get('/%E0%A4%A')).status).toBe(400)
    expect((await get('/docs%00')).status).toBe(400)
  })

  // The guard is on the resolved file, so an encoded traversal cannot reach
  // outside the document root whatever it spells.
  test('keeps an encoded traversal inside the document root', async () => {
    expect((await get('/..%2fserver.ts')).status).toBe(403)
    expect((await get('/../server.ts')).status).toBe(404)
  })

  // The policy has to read the resolved path, not the requested one, or a
  // traversal back out of /video/ borrows its year-long immutable header.
  test('decides the cache policy on the resolved path', async () => {
    const res = await get(`/video/..%2f${CHUNK}%2f..%2f..%2f..%2f${FIXTURE}/page/`)
    expect(res.status).toBe(200)
    expect(res.headers.get('cache-control')).not.toContain('immutable')
  })

  // A page keeps its URL across deploys, so a shared cache that held it for
  // longer would serve the previous build to everyone until someone purged.
  test('lets a shared cache hold a page for a minute only', async () => {
    const res = await get(`/${FIXTURE}/page/`)
    expect(res.headers.get('cache-control')).toBe('public, max-age=60, s-maxage=60')
  })

  test('caches a page by name but not a range of it', async () => {
    const res = await get(`/${FIXTURE}/page/`, { Range: 'bytes=0-3' })
    expect(res.status).toBe(206)
    expect(res.headers.get('cache-control')).not.toContain('immutable')
  })

  // A player asks for fixed-size chunks, so the last one usually runs past the
  // end of the file; RFC 9110 has the server clamp it rather than refuse it.
  test('clamps a range that runs past the end of the file', async () => {
    const res = await get(`/${FIXTURE}/page/`, { Range: 'bytes=0-999' })
    expect(res.status).toBe(206)
    expect(res.headers.get('content-range')).toBe('bytes 0-13/14')
  })

  test('clamps a suffix range longer than the file', async () => {
    const res = await get(`/${FIXTURE}/page/`, { Range: 'bytes=-500' })
    expect(res.status).toBe(206)
    expect(res.headers.get('content-range')).toBe('bytes 0-13/14')
  })

  test('refuses a range that starts past the end of the file', async () => {
    const res = await get(`/${FIXTURE}/page/`, { Range: 'bytes=14-' })
    expect(res.status).toBe(416)
    expect(res.headers.get('content-range')).toBe('bytes */14')
  })

  // A shared cache must not hold a miss: the file it is missing is usually one
  // the next deploy adds.
  test('does not let a shared cache pin a 404', async () => {
    const res = await get(`/${FIXTURE}/nope`)
    expect(res.status).toBe(404)
    expect(res.headers.get('cache-control') ?? '').not.toContain('s-maxage=31536000')
  })
})

const getMetrics = () => Bun.fetch(`http://127.0.0.1:${METRICS_PORT}/metrics`)

describe('server: update check', () => {
  // Runs first on purpose: nothing has hit the endpoint yet.
  test('serves every fixed series at 0 on the first scrape', async () => {
    const text = await (await getMetrics()).text()
    for (const series of [
      'agent_gossip_github_fetches_total{result="ok"} 0',
      'agent_gossip_github_fetches_total{result="error"} 0',
      'agent_gossip_version_checks_uncounted_total{reason="bad_version"} 0',
      'agent_gossip_version_checks_uncounted_total{reason="user_agent"} 0',
      'agent_gossip_version_checks_rate_limited_total 0',
    ]) {
      expect(text).toContain(series)
    }
    expect(text).not.toContain('agent_gossip_latest_version_info{')
  })

  test('answers a check and counts it', async () => {
    const res = await get('/api/version?current=0.20.2', { 'User-Agent': 'agent-gossip/0.20.2' })
    expect(res.status).toBe(200)
    expect(res.headers.get('cache-control')).toBe('no-store')
    expect(await res.json()).toEqual({
      latest: '0.21.0',
      outdated: true,
      url: 'https://agent-gossip.com/docs/updating/',
    })
    await get('/api/version?current=0.21.0', { 'User-Agent': 'agent-gossip/0.21.0' })

    expect(githubHits).toEqual(['agent-gossip.com'])
    const text = await (await getMetrics()).text()
    expect(text).toContain('agent_gossip_version_checks_total{client_version="0.20.2",outdated="true"} 1')
    expect(text).toContain('agent_gossip_version_checks_total{client_version="0.21.0",outdated="false"} 1')
    expect(text).toContain('agent_gossip_github_fetches_total{result="ok"} 1')
    expect(text).toContain('agent_gossip_latest_version_info{version="0.21.0"} 1')
  })

  test('serves /metrics on its own port only', async () => {
    expect((await get('/metrics')).status).toBe(404)
    const res = await getMetrics()
    expect(res.status).toBe(200)
    expect(res.headers.get('content-type')).toContain('text/plain')
    expect((await Bun.fetch(`http://127.0.0.1:${METRICS_PORT}/`)).status).toBe(404)
    expect(
      (await Bun.fetch(`http://127.0.0.1:${METRICS_PORT}/metrics`, { method: 'POST' })).status,
    ).toBe(404)
  })

  test('answers 400 and 405 with no-store', async () => {
    const bad = await get('/api/version?current=nope')
    expect(bad.status).toBe(400)
    expect(bad.headers.get('cache-control')).toBe('no-store')
    const post = await Bun.fetch(`http://127.0.0.1:${PORT}/api/version?current=0.1.0`, { method: 'POST' })
    expect(post.status).toBe(405)
    expect(post.headers.get('allow')).toBe('GET')
    expect(post.headers.get('cache-control')).toBe('no-store')
  })

  test('leaves other /api/ paths to the static 404', async () => {
    expect((await get('/api/other')).status).toBe(404)
  })
})

const HOUR = 60 * 60 * 1000
const MINUTE = 60 * 1000

type Responder = () => Response | Promise<Response>

function harness(responder: Responder = () => Response.json([release('v0.21.0')]), extra = {}) {
  let time = 1_000_000
  const calls: { url: string; init: RequestInit }[] = []
  let respond = responder
  const service = createVersionService({
    fetch: async (url, init) => {
      calls.push({ url, init })
      return respond()
    },
    now: () => time,
    ...extra,
  })
  return {
    service,
    calls,
    advance: (ms: number) => {
      time += ms
    },
    respondWith: (next: Responder) => {
      respond = next
    },
  }
}

type CheckOptions = { ip?: string | null; userAgent?: string | null; method?: string; header?: boolean }

function check(
  service: ReturnType<typeof createVersionService>,
  current = '0.20.2',
  { ip = '203.0.113.7', userAgent, method = 'GET', header = true }: CheckOptions = {},
) {
  const headers: Record<string, string> = {}
  const agent = userAgent === undefined ? `agent-gossip/${current}` : userAgent
  if (agent !== null) headers['user-agent'] = agent
  if (ip !== null && header) headers['cf-connecting-ip'] = ip
  return service.handle(
    new Request(`http://localhost/api/version?current=${current}`, { method, headers }),
    header ? null : ip,
  )
}

function metric(service: ReturnType<typeof createVersionService>, series: string): number | null {
  for (const line of service.metrics().split('\n')) {
    if (line.startsWith(`${series} `)) return Number(line.slice(series.length + 1))
  }
  return null
}

describe('version service', () => {
  test('rejects a missing or malformed current and starts no fetch', async () => {
    const { service, calls } = harness()
    for (const current of ['', 'x', '1.2', '1.2.3.4', 'v1.2.3', '0.020.2', '01.2.3', '1.2.03', '1.2.3-rc1', '1.2.3 ', `1.2.${'9'.repeat(70)}`]) {
      const res = await service.handle(
        new Request(`http://localhost/api/version?current=${encodeURIComponent(current)}`),
        '203.0.113.7',
      )
      expect({ current, status: res.status }).toEqual({ current, status: 400 })
      expect(await res.json()).toEqual({ error: 'invalid version' })
    }
    const missing = await service.handle(new Request('http://localhost/api/version'), '203.0.113.7')
    expect(missing.status).toBe(400)
    expect(calls).toHaveLength(0)
    expect(metric(service, 'agent_gossip_version_checks_uncounted_total{reason="bad_version"}')).toBe(12)
  })

  test('ignores a release tag with a leading zero', async () => {
    const { service } = harness(() => Response.json([release('v0.030.0'), release('v0.21.0')]))
    expect((await (await check(service)).json()).latest).toBe('0.21.0')
  })

  test('says outdated only when latest is newer', async () => {
    const { service } = harness(() => Response.json([release('v0.21.0')]))
    const outdated = async (current: string) => (await (await check(service, current)).json()).outdated
    expect(await outdated('0.20.2')).toBe(true)
    expect(await outdated('0.9.9')).toBe(true)
    expect(await outdated('0.21.0')).toBe(false)
    expect(await outdated('0.21.1')).toBe(false)
    expect(await outdated('1.0.0')).toBe(false)
  })

  test('holds the latest for an hour, then fetches once more', async () => {
    const { service, calls, advance } = harness()
    await check(service)
    advance(HOUR - 1)
    await check(service)
    expect(calls).toHaveLength(1)
    advance(1)
    await check(service)
    expect(calls).toHaveLength(2)
  })

  test('makes one fetch for any number of concurrent cold requests', async () => {
    const { service, calls } = harness(async () => {
      await Bun.sleep(20)
      return Response.json([release('v0.21.0')])
    })
    const answers = await Promise.all(Array.from({ length: 25 }, () => check(service)))
    expect(answers.map((res) => res.status)).toEqual(Array(25).fill(200))
    expect(calls).toHaveLength(1)
  })

  test('sends the headers GitHub needs, and a token only when set', async () => {
    const plain = harness()
    await check(plain.service)
    const headers = plain.calls[0]?.init.headers as Record<string, string>
    expect(headers['User-Agent']).toBe('agent-gossip.com')
    expect(headers['Accept']).toBe('application/vnd.github+json')
    expect(headers['Authorization']).toBeUndefined()
    expect(plain.calls[0]?.url).toContain('/repos/agent-habilis/agent-gossip/releases?per_page=10')
    expect(plain.calls[0]?.init.signal).toBeDefined()

    const authed = harness(undefined, { githubToken: 'secret' })
    await check(authed.service)
    expect((authed.calls[0]?.init.headers as Record<string, string>)['Authorization']).toBe('Bearer secret')
  })

  test('serves the stale value when GitHub fails, and backs off for 5 minutes', async () => {
    const { service, calls, advance, respondWith } = harness()
    await check(service)
    advance(HOUR)
    respondWith(() => new Response('boom', { status: 500 }))
    for (let attempt = 0; attempt < 3; attempt++) {
      const res = await check(service)
      expect(res.status).toBe(200)
      expect((await res.json()).latest).toBe('0.21.0')
    }
    expect(calls).toHaveLength(2)
    advance(5 * MINUTE - 1)
    await check(service)
    expect(calls).toHaveLength(2)
    advance(1)
    await check(service)
    expect(calls).toHaveLength(3)
    expect(metric(service, 'agent_gossip_github_fetches_total{result="error"}')).toBe(2)
  })

  test('answers 503 on a cold cache and still counts the check', async () => {
    const { service, calls, advance, respondWith } = harness(() => {
      throw new Error('network down')
    })
    const res = await check(service)
    expect(res.status).toBe(503)
    expect(res.headers.get('cache-control')).toBe('no-store')
    expect(await res.json()).toEqual({ error: 'unavailable' })
    expect(metric(service, 'agent_gossip_version_checks_total{client_version="0.20.2",outdated="unknown"}')).toBe(1)

    await check(service, '0.20.2', { userAgent: 'curl/8' })
    expect(metric(service, 'agent_gossip_version_checks_uncounted_total{reason="user_agent"}')).toBe(1)

    expect(calls).toHaveLength(1)
    advance(5 * MINUTE)
    respondWith(() => Response.json([release('v0.21.0')]))
    expect((await check(service)).status).toBe(200)
  })

  test('picks the newest release that is complete and published', async () => {
    const { service } = harness(() =>
      Response.json([
        release('v0.24.0', { draft: true }),
        release('v0.23.0', { prerelease: true }),
        release('v0.22.0', { missing: 'x86_64-apple-darwin' }),
        release('nightly'),
        release('v0.21.0'),
        release('v0.20.2'),
      ]),
    )
    expect((await (await check(service)).json()).latest).toBe('0.21.0')
  })

  test('keeps the cached value when the list has no qualifying release', async () => {
    const { service, advance, respondWith } = harness()
    await check(service)
    advance(HOUR)
    respondWith(() => Response.json([release('v0.22.0', { missing: 'aarch64-apple-darwin' })]))
    expect((await (await check(service)).json()).latest).toBe('0.21.0')
    expect(metric(service, 'agent_gossip_github_fetches_total{result="error"}')).toBe(1)
  })

  test('answers 503 when nothing qualifies and nothing is cached', async () => {
    const { service } = harness(() => Response.json([]))
    expect((await check(service)).status).toBe(503)
  })

  test('maps IPv6 to a /64 key and IPv4-mapped to IPv4', () => {
    expect(rateLimitKey('2001:db8::1')).toBe(rateLimitKey('2001:db8:0:0:ffff::2'))
    expect(rateLimitKey('2001:db8::1')).not.toBe(rateLimitKey('2001:db9::1'))
    expect(rateLimitKey('2001:db8:1:2:3:4:5:6')).toBe(rateLimitKey('2001:DB8:1:2::9'))
    expect(rateLimitKey('::ffff:1.2.3.4')).toBe('1.2.3.4')
    expect(rateLimitKey('::ffff:102:304')).toBe('1.2.3.4')
    expect(rateLimitKey('1.2.3.4')).toBe('1.2.3.4')
    expect(rateLimitKey('::1')).toBe(rateLimitKey('0:0:0:0:0:0:0:2'))
  })

  test('limits the 61st request in a minute and leaves another key alone', async () => {
    const { service, calls } = harness()
    for (let request = 0; request < 60; request++) {
      expect((await check(service)).status).toBe(200)
    }
    const res = await check(service)
    expect(res.status).toBe(429)
    expect(res.headers.get('retry-after')).toBe('60')
    expect(res.headers.get('cache-control')).toBe('no-store')
    expect(await res.json()).toEqual({ error: 'rate limited' })
    expect((await check(service, '0.20.2', { ip: '198.51.100.1' })).status).toBe(200)
    expect(calls).toHaveLength(1)
  })

  test('moves only the rate-limited counter on a limited request', async () => {
    const { service } = harness()
    for (let request = 0; request < 60; request++) await check(service)
    const before = service.metrics()
    await check(service, 'junk')
    await check(service, '0.20.2', { userAgent: 'curl/8' })
    const after = service.metrics()
    expect(metric(service, 'agent_gossip_version_checks_rate_limited_total')).toBe(2)
    expect(after.replace(/rate_limited_total \d+/, '')).toBe(before.replace(/rate_limited_total \d+/, ''))
  })

  test('shares one bucket across an IPv6 /64', async () => {
    const { service } = harness()
    for (let request = 0; request < 60; request++) {
      await check(service, '0.20.2', { ip: `2001:db8:0:0:${request}::1` })
    }
    expect((await check(service, '0.20.2', { ip: '2001:db8::ffff' })).status).toBe(429)
    expect((await check(service, '0.20.2', { ip: '2001:db8:0:1::1' })).status).toBe(200)
  })

  test('falls back to the socket address with no CF-Connecting-IP', async () => {
    const { service } = harness()
    for (let request = 0; request < 60; request++) {
      await check(service, '0.20.2', { ip: '192.0.2.9', header: false })
    }
    expect((await check(service, '0.20.2', { ip: '192.0.2.9', header: false })).status).toBe(429)
    expect((await check(service, '0.20.2', { ip: '192.0.2.10', header: false })).status).toBe(200)
  })

  test('resets the window after a minute, and the sweep drops old entries', async () => {
    const { service, advance } = harness()
    for (let request = 0; request < 61; request++) await check(service)
    expect(service.trackedClients()).toBe(1)
    advance(MINUTE - 1)
    expect((await check(service)).status).toBe(429)
    advance(1)
    service.sweep()
    expect(service.trackedClients()).toBe(0)
    expect((await check(service)).status).toBe(200)
  })

  test('bounds the rate-limit map at its cap and then stops limiting new keys', async () => {
    const cap = 50
    const { service } = harness(undefined, { rateMapCap: cap })
    for (let request = 0; request < cap * 10; request++) {
      await check(service, '0.20.2', { ip: `10.0.${Math.floor(request / 250)}.${request % 250}` })
    }
    expect(service.trackedClients()).toBe(cap)
    expect((await check(service, '0.20.2', { ip: '172.16.0.1' })).status).toBe(200)
  })

  test('bounds the client_version series and counts the rest as other', async () => {
    const cap = 5
    const { service } = harness(undefined, { maxClientVersions: cap })
    for (let version = 0; version < cap * 10; version++) {
      await check(service, `1.0.${version}`, { ip: `10.1.${Math.floor(version / 250)}.${version % 250}` })
    }
    const series = service.metrics().split('\n').filter((line) => line.startsWith('agent_gossip_version_checks_total{'))
    expect(series).toHaveLength(cap + 1)
    expect(metric(service, 'agent_gossip_version_checks_total{client_version="other",outdated="false"}')).toBe(
      cap * 9,
    )
  })

  test('answers a mismatched or missing User-Agent but counts it apart', async () => {
    const { service } = harness()
    for (const userAgent of [null, 'curl/8', 'agent-gossip/0.20.1']) {
      const res = await check(service, '0.20.2', { userAgent })
      expect(res.status).toBe(200)
    }
    expect(metric(service, 'agent_gossip_version_checks_uncounted_total{reason="user_agent"}')).toBe(3)
    expect(service.metrics()).not.toContain('agent_gossip_version_checks_total{')
  })

  test('puts no-store on every status, and Allow on a 405', async () => {
    const ok = harness()
    const cold = harness(() => new Response('', { status: 500 }))
    const responses = [
      await check(ok.service),
      await check(ok.service, 'bad'),
      await check(ok.service, '0.20.2', { method: 'POST' }),
      await check(cold.service),
    ]
    expect(responses.map((res) => res.status)).toEqual([200, 400, 405, 503])
    for (const res of responses) expect(res.headers.get('cache-control')).toBe('no-store')
    expect(responses[2]?.headers.get('allow')).toBe('GET')
    for (let request = 0; request < 60; request++) await check(ok.service)
    expect((await check(ok.service)).headers.get('cache-control')).toBe('no-store')
  })

  test('shows only the cached version in latest_version_info', async () => {
    const { service, advance, respondWith } = harness()
    expect(service.metrics()).not.toContain('latest_version_info{')
    await check(service)
    expect(service.metrics()).toContain('agent_gossip_latest_version_info{version="0.21.0"} 1')
    advance(HOUR)
    respondWith(() => Response.json([release('v0.22.0')]))
    await check(service)
    const text = service.metrics()
    expect(text).toContain('agent_gossip_latest_version_info{version="0.22.0"} 1')
    expect(text).not.toContain('version="0.21.0"')
  })
})

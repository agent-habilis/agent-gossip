import { join, normalize, relative } from 'node:path'
import { fileURLToPath } from 'node:url'

/** A path built from disk, made safe to put in a Location header. */
const encodePath = (path: string) => path.split('/').map(encodeURIComponent).join('/')

// The document root, and deliberately not the directory this file sits in:
// everything reachable over HTTP is exported into out/, so server.ts, the
// webapp sources, package.json and .env all stay outside it and the guard below
// turns them into a 403.
//
// out/ is produced by `bun run build`: the Next static export, which already
// carries public/ — media, icons and the bundled webapp — inside it. It is
// gitignored, so a fresh checkout must build before serving.
const ROOT = fileURLToPath(new URL('./out/', import.meta.url))
const PORT = Number(process.env['PORT']) || 3000
const METRICS_PORT = Number(process.env['METRICS_PORT']) || 9090

// The changelog was a page of this site; bookmarks and search results still
// point at it.
const CHANGELOG_PATHS = new Set(['/docs/changelog', '/docs/changelog/index.html'])
const RELEASES = 'https://github.com/agent-habilis/agent-gossip/releases'

const RANGE = /^bytes=(\d*)-(\d*)$/

// Content-addressed or content-stable and referenced by name.
const CACHE_IMMUTABLE = 'public, max-age=31536000, immutable'
// These URLs survive a deploy with new content behind them, and nothing purges
// the edge after one, so Cloudflare gets the same minute as a browser.
const CACHE_REVALIDATE = 'public, max-age=60, s-maxage=60'
// A miss is the one answer a shared cache must not hold: the file it is missing
// is usually one a deploy is about to add.
const CACHE_MISS = 'public, max-age=60'

// Only what provably changes name with its content. The webapp's own entry is
// unhashed so the route can link it by name, so it revalidates like any page;
// the wasm beside it is content-addressed and is the one asset big enough for
// that to matter.
function cachePolicy(pathname: string): string {
  const immutable =
    pathname.startsWith('/video/') ||
    pathname.startsWith('/_next/static/') ||
    (pathname.startsWith('/app/') && pathname.endsWith('.wasm'))
  return immutable ? CACHE_IMMUTABLE : CACHE_REVALIDATE
}

// Safari refuses to start a <video> unless the server answers a range request
// with a 206, and seeking is broken everywhere without one. The demos are
// minutes long, so this is not optional.
function ranged(file: Bun.BunFile, header: string, cacheControl: string): Response {
  const size = file.size
  const match = RANGE.exec(header.trim())
  if (!match) return new Response('Range Not Satisfiable', { status: 416 })

  const [, rawStart = '', rawEnd = ''] = match
  // `bytes=-500` means the last 500 bytes, not "from 0 to 500".
  const start = rawStart === '' ? Math.max(0, size - Number(rawEnd)) : Number(rawStart)
  const end = rawStart === '' || rawEnd === '' ? size - 1 : Math.min(Number(rawEnd), size - 1)

  if (!(start >= 0 && end < size && start <= end)) {
    return new Response('Range Not Satisfiable', {
      status: 416,
      headers: { 'Content-Range': `bytes */${size}` },
    })
  }

  return new Response(file.slice(start, end + 1), {
    status: 206,
    headers: {
      'Content-Range': `bytes ${start}-${end}/${size}`,
      'Accept-Ranges': 'bytes',
      // Passed in rather than decided here: this branch returns before the
      // block below, and a 206 that stamped `immutable` on whatever was asked
      // for would pin a year of cache onto index.html for any client that sent
      // a Range header.
      'Cache-Control': cacheControl,
    },
  })
}

async function serveStatic(req: Request): Promise<Response> {
  const raw = new URL(req.url).pathname
  let pathname: string
  try {
    // Throws on malformed percent-encoding (`/%E0%A4%A`). Unhandled, that is
    // a 500 and a stack trace for anything a scanner cares to send.
    pathname = decodeURIComponent(raw)
  } catch {
    console.log(`400 ${req.method} ${raw}`)
    return new Response('Bad Request', { status: 400 })
  }
  // A NUL cannot appear in a path on disk, and node's path functions silently
  // accept it.
  if (pathname.includes('\0')) {
    console.log(`400 ${req.method} ${raw}`)
    return new Response('Bad Request', { status: 400 })
  }
  if (pathname.endsWith('/')) pathname += 'index.html'

  const filePath = normalize(join(ROOT, pathname))
  if (!filePath.startsWith(ROOT)) {
    console.log(`403 ${req.method} ${pathname}`)
    return new Response('Forbidden', { status: 403 })
  }

  // The one path every branch below reads: derived from disk after
  // normalization, never echoed from the request. Three readers of three
  // slightly different strings is what let `/video/..%2findex.html` be cached
  // as immutable and `/%5Cevil.com%2f..%2fdocs` redirect off-site.
  const canonical = `/${relative(ROOT, filePath)}`

  if (CHANGELOG_PATHS.has(canonical)) {
    console.log(`308 ${req.method} ${canonical}`)
    return new Response(null, { headers: { Location: RELEASES }, status: 308 })
  }

  const file = Bun.file(filePath)
  if (!(await file.exists())) {
    // The site is exported with trailingSlash, so its pages are
    // docs/x/index.html and every link it writes is `/docs/x/`. A hand-typed
    // `/docs/x` is sent there rather than 404ing.
    if (await Bun.file(join(filePath, 'index.html')).exists()) {
      console.log(`308 ${req.method} ${canonical}`)
      return new Response(null, {
        // From `canonical`, never from the request. Echoing the request path
        // is an open redirect: `/%5Cevil.com%2f..%2fdocs` decodes to a
        // backslash, which the URL standard reads as a slash, so
        // `/\evil.com/../docs/` resolves to `https://evil.com/docs/`.
        // Per-segment encoding also keeps CR and LF out of the header.
        headers: { Location: `${encodePath(canonical)}/${new URL(req.url).search}` },
        status: 308,
      })
    }

    // Nothing on disk, and nothing owns paths dynamically: the site
    // is a static export, so every URL that exists is a file the export
    // wrote. A mesh is joined at /app/?mesh=<id>, which is that one exported
    // page plus a query string the server never sees.
    console.log(`404 ${req.method} ${canonical}`)
    const notFound = Bun.file(join(ROOT, '404.html'))
    if (await notFound.exists()) {
      return new Response(notFound, {
        // CACHE_MISS, not the page policy, so a miss stays short even if pages
        // are ever given a longer edge lifetime: a page requested once before
        // the deploy that adds it would stay a 404 for that long, and any
        // client could fill the edge with misses under invented paths.
        headers: { 'Cache-Control': CACHE_MISS, 'Content-Type': 'text/html;charset=utf-8' },
        status: 404,
      })
    }
    return new Response('Not Found', { headers: { 'Cache-Control': CACHE_MISS }, status: 404 })
  }

  const cacheControl = cachePolicy(canonical)

  const range = req.headers.get('range')
  if (range) {
    const res = ranged(file, range, cacheControl)
    console.log(`${res.status} ${req.method} ${pathname} ${range}`)
    return res
  }

  console.log(`200 ${req.method} ${pathname}`)
  // Content-Type is inferred from the extension.
  const res = new Response(file, { headers: { 'Accept-Ranges': 'bytes' } })
  res.headers.set('Cache-Control', cacheControl)
  return res
}

// The update check: /api/version answers whether a binary is out of date, and
// the counters behind it are served on a second port that is never public.
// Everything is injected (fetch, clock) so the tests run it without a network
// or a real wait.

const VERSION_PATH = '/api/version'
const UPDATE_DOCS_URL = 'https://agent-gossip.com/docs/updating/'
const DEFAULT_RELEASES_URL =
  'https://api.github.com/repos/agent-habilis/agent-gossip/releases?per_page=10'
// The targets of the matrix in .github/workflows/release.yml. A release counts
// as latest only once all four archives are attached: knope publishes it
// 15 to 25 minutes before release.yml finishes uploading.
const RELEASE_TARGETS = [
  'x86_64-unknown-linux-gnu',
  'aarch64-unknown-linux-gnu',
  'aarch64-apple-darwin',
  'x86_64-apple-darwin',
]

// No leading zeros, as in semver: 0.020.2 is not a version, and would let one
// version take several client_version slots.
const VERSION_PATTERN = /^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/
// Longer than any real version; keeps a junk value out of a label.
const MAX_VERSION_LENGTH = 64

const CACHE_TTL_MS = 60 * 60 * 1000
const FETCH_BACKOFF_MS = 5 * 60 * 1000
const FETCH_TIMEOUT_MS = 5000

const RATE_WINDOW_MS = 60 * 1000
const RATE_LIMIT = 60
// One entry per client key, each living at most a window before the sweep.
// When full, new keys go unlimited instead of refusing everyone: masking IPv6
// to /64 makes filling it expensive.
const RATE_MAP_CAP = 100_000
// Only a request whose User-Agent equals agent-gossip/<current> gets a
// client_version label, and an attacker can forge that for any version. Past
// this many distinct versions the rest count under "other", so the series set
// cannot grow without bound.
const MAX_CLIENT_VERSIONS = 1000
const OTHER_VERSION = 'other'

type Version = readonly [bigint, bigint, bigint]

function parseVersion(text: string): Version | null {
  if (text.length > MAX_VERSION_LENGTH || !VERSION_PATTERN.test(text)) return null
  const [major = '0', minor = '0', patch = '0'] = text.split('.')
  return [BigInt(major), BigInt(minor), BigInt(patch)]
}

function compareVersions(left: Version, right: Version): number {
  for (let index = 0; index < 3; index++) {
    const a = left[index] ?? 0n
    const b = right[index] ?? 0n
    if (a !== b) return a < b ? -1 : 1
  }
  return 0
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null

/** The newest published, non-prerelease release that has every archive, as X.Y.Z. */
function pickLatest(releases: unknown): string | null {
  if (!Array.isArray(releases)) return null
  let best: { text: string; version: Version } | null = null
  for (const release of releases as unknown[]) {
    if (!isRecord(release) || release['draft'] !== false || release['prerelease'] !== false) continue
    const tag = release['tag_name']
    if (typeof tag !== 'string') continue
    const text = tag.startsWith('v') ? tag.slice(1) : tag
    const version = parseVersion(text)
    if (version === null) continue
    const assets = Array.isArray(release['assets']) ? (release['assets'] as unknown[]) : []
    const names = new Set(assets.map((asset) => (isRecord(asset) ? asset['name'] : undefined)))
    if (!RELEASE_TARGETS.every((target) => names.has(`agent-gossip-${tag}-${target}.tar.gz`))) continue
    if (best === null || compareVersions(version, best.version) > 0) best = { text, version }
  }
  return best?.text ?? null
}

function expandIpv6(address: string): number[] | null {
  let text = address
  const lastColon = text.lastIndexOf(':')
  const tail = text.slice(lastColon + 1)
  if (tail.includes('.')) {
    const octets = tail.split('.')
    if (octets.length !== 4 || !octets.every((octet) => /^\d{1,3}$/.test(octet))) return null
    const [a = 0, b = 0, c = 0, d = 0] = octets.map(Number)
    if (Math.max(a, b, c, d) > 255) return null
    text = `${text.slice(0, lastColon + 1)}${((a << 8) | b).toString(16)}:${((c << 8) | d).toString(16)}`
  }
  const halves = text.split('::')
  if (halves.length > 2) return null
  const groups = (part: string | undefined) => (part ? part.split(':') : [])
  const left = groups(halves[0])
  const right = halves.length === 2 ? groups(halves[1]) : []
  const missing = 8 - left.length - right.length
  if (halves.length === 1 ? missing !== 0 : missing < 1) return null
  const all = [...left, ...Array<string>(missing).fill('0'), ...right]
  if (!all.every((group) => /^[0-9a-f]{1,4}$/.test(group))) return null
  return all.map((group) => Number.parseInt(group, 16))
}

/**
 * The rate-limit bucket of a client address: IPv4 as is, IPv6 masked to its /64
 * (the unit Cloudflare limits by), and an IPv4-mapped IPv6 address as plain IPv4.
 */
export function rateLimitKey(address: string): string {
  let text = address.trim().toLowerCase()
  const zone = text.indexOf('%')
  if (zone >= 0) text = text.slice(0, zone)
  if (!text.includes(':')) return text
  const hextets = expandIpv6(text)
  if (hextets === null) return text
  const [h0 = 0, h1 = 0, h2 = 0, h3 = 0, h4 = 0, h5 = 0, h6 = 0, h7 = 0] = hextets
  if (h0 === 0 && h1 === 0 && h2 === 0 && h3 === 0 && h4 === 0 && h5 === 0xffff) {
    return `${h6 >> 8}.${h6 & 255}.${h7 >> 8}.${h7 & 255}`
  }
  return [h0, h1, h2, h3].map((hextet) => hextet.toString(16)).join(':') + '::/64'
}

export type VersionServiceOptions = {
  fetch: (url: string, init: RequestInit) => Promise<Response>
  now: () => number
  releasesUrl?: string
  githubToken?: string
  // Lowered by the tests to prove the bounds without 100k requests.
  rateMapCap?: number
  maxClientVersions?: number
}

export type VersionService = {
  handle(req: Request, socketAddress: string | null): Promise<Response>
  metrics(): string
  sweep(): void
  trackedClients(): number
}

export function createVersionService(options: VersionServiceOptions): VersionService {
  const releasesUrl = options.releasesUrl ?? DEFAULT_RELEASES_URL
  const rateMapCap = options.rateMapCap ?? RATE_MAP_CAP
  const maxClientVersions = options.maxClientVersions ?? MAX_CLIENT_VERSIONS

  let cache: { latest: string; fetchedAt: number } | null = null
  let inflight: Promise<void> | null = null
  let backoffUntil = 0

  const windows = new Map<string, { windowStart: number; count: number }>()

  // Bounded: github results and the two uncounted reasons are fixed sets,
  // and checks is capped by MAX_CLIENT_VERSIONS.
  const fetches = { ok: 0, error: 0 }
  const uncounted = { bad_version: 0, user_agent: 0 }
  let rateLimited = 0
  const checks = new Map<string, number>()
  const clientVersions = new Set<string>()

  const json = (status: number, body: unknown, headers: Record<string, string> = {}) =>
    new Response(JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json', 'Cache-Control': 'no-store', ...headers },
    })

  async function refresh(): Promise<void> {
    try {
      const headers: Record<string, string> = {
        Accept: 'application/vnd.github+json',
        'User-Agent': 'agent-gossip.com',
      }
      if (options.githubToken) headers['Authorization'] = `Bearer ${options.githubToken}`
      const res = await options.fetch(releasesUrl, {
        headers,
        signal: AbortSignal.timeout(FETCH_TIMEOUT_MS),
      })
      if (!res.ok) throw new Error(`status ${res.status}`)
      const latest = pickLatest(await res.json())
      if (latest === null) throw new Error('no qualifying release')
      cache = { latest, fetchedAt: options.now() }
      fetches.ok++
      console.log(`github fetch ok: latest ${latest}`)
    } catch (error) {
      fetches.error++
      // Also with nothing cached: GitHub allows 60 unauthenticated calls an
      // hour, and an outage must not spend them on every request.
      backoffUntil = options.now() + FETCH_BACKOFF_MS
      console.log(`github fetch error: ${error instanceof Error ? error.message : String(error)}`)
    }
  }

  async function latest(): Promise<string | null> {
    if (cache !== null && options.now() - cache.fetchedAt < CACHE_TTL_MS) return cache.latest
    if (inflight === null && options.now() >= backoffUntil) {
      inflight = refresh().finally(() => {
        inflight = null
      })
    }
    if (inflight !== null) await inflight
    return cache?.latest ?? null
  }

  function limited(key: string): boolean {
    const now = options.now()
    const entry = windows.get(key)
    if (entry === undefined) {
      if (windows.size < rateMapCap) windows.set(key, { windowStart: now, count: 1 })
      return false
    }
    if (now - entry.windowStart >= RATE_WINDOW_MS) {
      entry.windowStart = now
      entry.count = 0
    }
    entry.count++
    return entry.count > RATE_LIMIT
  }

  function count(current: string, outdated: 'true' | 'false' | 'unknown') {
    let label = current
    if (!clientVersions.has(label)) {
      if (clientVersions.size < maxClientVersions) clientVersions.add(label)
      else label = OTHER_VERSION
    }
    const key = `${label}\0${outdated}`
    checks.set(key, (checks.get(key) ?? 0) + 1)
  }

  async function handle(req: Request, socketAddress: string | null): Promise<Response> {
    if (req.method !== 'GET') {
      return json(405, { error: 'method not allowed' }, { Allow: 'GET' })
    }

    const address = req.headers.get('cf-connecting-ip') ?? socketAddress ?? 'unknown'
    if (limited(rateLimitKey(address))) {
      rateLimited++
      return json(429, { error: 'rate limited' }, { 'Retry-After': '60' })
    }

    const current = new URL(req.url).searchParams.get('current') ?? ''
    const currentVersion = parseVersion(current)
    if (currentVersion === null) {
      uncounted.bad_version++
      return json(400, { error: 'invalid version' })
    }

    const newest = await latest()

    const robot = req.headers.get('user-agent') !== `agent-gossip/${current}`
    if (newest === null) {
      if (robot) uncounted.user_agent++
      else count(current, 'unknown')
      return json(503, { error: 'unavailable' })
    }

    const newestVersion = parseVersion(newest) ?? currentVersion
    const outdated = compareVersions(newestVersion, currentVersion) > 0
    if (robot) uncounted.user_agent++
    else count(current, outdated ? 'true' : 'false')
    return json(200, { latest: newest, outdated, url: UPDATE_DOCS_URL })
  }

  function metrics(): string {
    const lines: string[] = []
    const family = (name: string, help: string, type: 'counter' | 'gauge') => {
      lines.push(`# HELP ${name} ${help}`, `# TYPE ${name} ${type}`)
    }

    family('agent_gossip_version_checks_total', 'Counted version checks.', 'counter')
    for (const [key, total] of [...checks].sort(([a], [b]) => a.localeCompare(b))) {
      const [version = '', outdated = ''] = key.split('\0')
      lines.push(
        `agent_gossip_version_checks_total{client_version="${version}",outdated="${outdated}"} ${total}`,
      )
    }

    family('agent_gossip_version_checks_uncounted_total', 'Version checks left out of the count.', 'counter')
    lines.push(
      `agent_gossip_version_checks_uncounted_total{reason="bad_version"} ${uncounted.bad_version}`,
      `agent_gossip_version_checks_uncounted_total{reason="user_agent"} ${uncounted.user_agent}`,
    )

    family('agent_gossip_version_checks_rate_limited_total', 'Version checks refused by the rate limit.', 'counter')
    lines.push(`agent_gossip_version_checks_rate_limited_total ${rateLimited}`)

    family('agent_gossip_github_fetches_total', 'Calls to the GitHub releases API.', 'counter')
    lines.push(
      `agent_gossip_github_fetches_total{result="ok"} ${fetches.ok}`,
      `agent_gossip_github_fetches_total{result="error"} ${fetches.error}`,
    )

    family('agent_gossip_latest_version_info', 'The latest release the server holds.', 'gauge')
    if (cache !== null) lines.push(`agent_gossip_latest_version_info{version="${cache.latest}"} 1`)

    return `${lines.join('\n')}\n`
  }

  function sweep(): void {
    const now = options.now()
    for (const [key, entry] of windows) {
      if (now - entry.windowStart >= RATE_WINDOW_MS) windows.delete(key)
    }
  }

  return { handle, metrics, sweep, trackedClients: () => windows.size }
}

if (import.meta.main) {
  const versions = createVersionService({
    fetch: (url, init) => fetch(url, init),
    now: Date.now,
    // Only the tests set this.
    releasesUrl: process.env['GITHUB_RELEASES_URL'] || undefined,
    githubToken: process.env['GITHUB_TOKEN'] || undefined,
  })
  setInterval(() => versions.sweep(), RATE_WINDOW_MS).unref()

  Bun.serve({
    port: PORT,
    async fetch(req: Request, server): Promise<Response> {
      if (new URL(req.url).pathname === VERSION_PATH) {
        return versions.handle(req, server.requestIP(req)?.address ?? null)
      }
      return serveStatic(req)
    },
  })

  // A separate port, so /metrics is never reachable through the tunnel that
  // fronts PORT. Published to no host port; Alloy scrapes it over the bridge.
  Bun.serve({
    port: METRICS_PORT,
    fetch(req: Request): Response {
      const { pathname } = new URL(req.url)
      if (req.method === 'GET' && pathname === '/metrics') {
        return new Response(versions.metrics(), {
          headers: { 'Content-Type': 'text/plain; version=0.0.4; charset=utf-8' },
        })
      }
      return new Response('Not Found', { status: 404 })
    },
  })

  console.log(`listening on :${PORT}, metrics on :${METRICS_PORT}`)
}

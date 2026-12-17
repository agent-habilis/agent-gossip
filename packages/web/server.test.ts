import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import { rm } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'

// Runs the real server against its real document root, so the fixtures are
// written into out/ under a name no build produces, and removed afterwards.
const DIST = fileURLToPath(new URL('./out/', import.meta.url))
const FIXTURE = '__server-test__'
const CHUNK = `_next/static/${FIXTURE}.js`
const PORT = 20000 + Math.floor(Math.random() * 20000)

let server: ReturnType<typeof Bun.spawn>

// Bun's own fetch, not the global: the workspace preload registers happy-dom,
// whose fetch replaces it and never reaches a real socket.
const get = (path: string, headers?: Record<string, string>) =>
  Bun.fetch(`http://127.0.0.1:${PORT}${path}`, { headers, redirect: 'manual' })

beforeAll(async () => {
  await Bun.write(`${DIST}${FIXTURE}/page/index.html`, '<p>fixture</p>')
  await Bun.write(`${DIST}${CHUNK}`, '')
  server = Bun.spawn(['bun', fileURLToPath(new URL('./server.ts', import.meta.url))], {
    env: { ...process.env, PORT: String(PORT) },
    stdout: 'ignore',
  })
  for (let attempt = 0; ; attempt++) {
    try {
      await get('/')
      return
    } catch (error) {
      if (attempt > 100) throw error
      await Bun.sleep(50)
    }
  }
})

afterAll(async () => {
  server.kill()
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

  // The edge matches the raw path, so an encoded slash or dot segment passes
  // its prefix rule and only decodes into another file here. None of these is
  // a page, and none may be cached.
  test.each([
    ['/docs/..%2f..%2findex.txt', 404],
    ['/..%2fserver.ts', 404],
    [`/video/..%2f${CHUNK}%2f..%2f..%2f..%2f${FIXTURE}/page/`, 404],
    ['/docs//a/', 404],
    ['/docs/%2e%2e%2fx', 404],
    // The encoded separator is a second cache key for the same file.
    ['/docs/x%2findex.html', 404],
    ['/docs/x%2Findex.html', 404],
    ['/docs%5cx', 404],
    ['/docs%5Cx', 404],
    ['/index.html%2f', 404],
    ['/docs/nope.js', 404],
    ['/docs%5c..%5cx', 404],
    ['/app/%ff', 400],
    ['/_next/x%00', 400],
    ['/%E0%A4%A', 400],
  ])('refuses %s with %d and no-store', async (path, status) => {
    const res = await get(path)
    expect(res.status).toBe(status)
    expect(res.headers.get('cache-control')).toBe('no-store')
  })

  // Bun folds a literal dot segment before the handler runs (as does the edge),
  // so `/x/./page/` reaches it as `/x/page/` and is the same page. The fixture
  // page is used, not out/index.html, which only a build writes.
  test('serves a literal dot segment as the page it folds into', async () => {
    const folded = await get(`/${FIXTURE}/./page/`)
    const plain = await get(`/${FIXTURE}/page/`)
    expect(plain.status).toBe(200)
    expect(folded.status).toBe(200)
    expect(folded.headers.get('cache-control')).toBe(plain.headers.get('cache-control'))
    expect(folded.headers.get('cache-control')).not.toBe('no-store')
  })

  // Pages deployed before the rename link /og.png, and a clean build has no
  // such file.
  test('redirects the legacy og.png to the current image', async () => {
    const res = await get('/og.png')
    expect(res.status).toBe(301)
    expect(res.headers.get('location')).toBe('/og-v2.png')
    expect(res.headers.get('cache-control')).toBe('public, max-age=60, s-maxage=60')
    expect((await get('/og.png/')).headers.get('location')).toBeNull()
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
  test('lets no cache hold a 404, with or without the 404 page', async () => {
    for (const path of [`/${FIXTURE}/nope`, '/docs/nope.js', '/room']) {
      const res = await get(path)
      expect({ path, status: res.status }).toEqual({ path, status: 404 })
      expect(res.headers.get('cache-control')).toBe('no-store')
    }
  })

  test('lets no cache hold a refused range', async () => {
    for (const range of ['bytes=14-', 'items=0-3']) {
      const res = await get(`/${FIXTURE}/page/`, { Range: range })
      expect(res.status).toBe(416)
      expect(res.headers.get('cache-control')).toBe('no-store')
    }
  })

  // A redirect is cached by the same rules as what it points at.
  test('gives the trailing-slash redirect the page policy', async () => {
    const res = await get(`/${FIXTURE}/page`)
    expect(res.status).toBe(308)
    expect(res.headers.get('cache-control')).toBe('public, max-age=60, s-maxage=60')
  })

  test('lets the changelog redirect be cached for an hour', async () => {
    const res = await get('/docs/changelog')
    expect(res.headers.get('cache-control')).toBe('public, max-age=3600')
  })
})

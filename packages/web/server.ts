import { join, normalize, relative } from 'node:path'
import { fileURLToPath } from 'node:url'

// An answer to a path no page can have.
function refuse(req: Request, status: 400 | 404, path: string): Response {
  console.log(`${status} ${req.method} ${path}`)
  return new Response(status === 400 ? 'Bad Request' : 'Not Found', {
    headers: { 'Cache-Control': NO_STORE },
    status,
  })
}

/** A path built from disk, made safe to put in a Location header. */
const encodePath = (path: string) => path.split('/').map(encodeURIComponent).join('/')

// The document root, and deliberately not the directory this file sits in:
// everything reachable over HTTP is exported into out/, so server.ts, the
// webapp sources, package.json and .env all stay outside it: a decoded `..`
// segment is refused before it is joined, and the joined path is checked again.
//
// out/ is produced by `bun run build`: the Next static export, which already
// carries public/ — media, icons and the bundled webapp — inside it. It is
// gitignored, so a fresh checkout must build before serving.
const ROOT = fileURLToPath(new URL('./out/', import.meta.url))
const PORT = Number(process.env['PORT']) || 3000

// The changelog was a page of this site; bookmarks and search results still
// point at it.
const CHANGELOG_PATHS = new Set(['/docs/changelog', '/docs/changelog/index.html'])
const RELEASES = 'https://github.com/agent-habilis/agent-gossip/releases'

const LEGACY_OG = '/og.png'
const OG = '/og-v2.png'

const RANGE = /^bytes=(\d*)-(\d*)$/

// Content-addressed or content-stable and referenced by name.
const CACHE_IMMUTABLE = 'public, max-age=31536000, immutable'
// These URLs survive a deploy with new content behind them, and nothing purges
// the edge after one, so Cloudflare gets the same minute as a browser.
const CACHE_REVALIDATE = 'public, max-age=60, s-maxage=60'
// The redirect to GitHub is the one answer that is not a page of this site, and
// it does not change with a deploy.
const CACHE_REDIRECT = 'public, max-age=3600'
// Every 4xx: a miss is usually a file the next deploy adds, and a shared cache
// that held one would also let any client fill it with invented paths.
const NO_STORE = 'no-store'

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
  if (!match) return new Response('Range Not Satisfiable', { headers: { 'Cache-Control': NO_STORE }, status: 416 })

  const [, rawStart = '', rawEnd = ''] = match
  // `bytes=-500` means the last 500 bytes, not "from 0 to 500".
  const start = rawStart === '' ? Math.max(0, size - Number(rawEnd)) : Number(rawStart)
  const end = rawStart === '' || rawEnd === '' ? size - 1 : Math.min(Number(rawEnd), size - 1)

  if (!(start >= 0 && end < size && start <= end)) {
    return new Response('Range Not Satisfiable', {
      status: 416,
      headers: { 'Cache-Control': NO_STORE, 'Content-Range': `bytes */${size}` },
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

Bun.serve({
  port: PORT,
  async fetch(req: Request): Promise<Response> {
    const raw = new URL(req.url).pathname
    // The edge leaves %2f and %5c alone, and decoding them would serve one file
    // under a second cache key (`/docs/x%2findex.html`). No page is named with
    // either, so the encoded form is never a page.
    if (/%2f|%5c/i.test(raw)) return refuse(req, 404, raw)
    let pathname: string
    try {
      // Throws on malformed percent-encoding (`/%E0%A4%A`). Unhandled, that is
      // a 500 and a stack trace for anything a scanner cares to send.
      pathname = decodeURIComponent(raw)
    } catch {
      return refuse(req, 400, raw)
    }
    // A NUL cannot appear in a path on disk, and node's path functions silently
    // accept it.
    if (pathname.includes('\0')) return refuse(req, 400, raw)
    // Every URL the export writes is plain segments, so an empty or dot segment
    // is never a page. Encoded separators are refused above, and Bun folds a
    // literal or %2e dot segment before this code sees the URL, so this is the
    // check that stays if either of those ever changes.
    if (pathname.includes('//') || pathname.split('/').some((segment) => segment === '.' || segment === '..')) {
      return refuse(req, 404, raw)
    }
    if (pathname.endsWith('/')) pathname += 'index.html'

    const filePath = normalize(join(ROOT, pathname))
    // Unreachable while the segment check above holds. It stays as the second
    // line: the one thing that must never happen is a read outside the root.
    if (!filePath.startsWith(ROOT)) return refuse(req, 404, raw)

    // The one path every branch below reads: derived from disk after
    // normalization, never echoed from the request. Three readers of three
    // slightly different strings is what let `/video/..%2findex.html` be cached
    // as immutable and `/%5Cevil.com%2f..%2fdocs` redirect off-site.
    const canonical = `/${relative(ROOT, filePath)}`

    // Pages deployed before the image was renamed link /og.png, and links
    // shared since keep pointing at it; a clean build has no such file.
    if (canonical === LEGACY_OG) {
      console.log(`301 ${req.method} ${canonical}`)
      return new Response(null, { headers: { 'Cache-Control': CACHE_REVALIDATE, Location: OG }, status: 301 })
    }

    if (CHANGELOG_PATHS.has(canonical)) {
      console.log(`308 ${req.method} ${canonical}`)
      return new Response(null, { headers: { 'Cache-Control': CACHE_REDIRECT, Location: RELEASES }, status: 308 })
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
          // The same policy as the page it points to: it changes when that does.
          headers: {
            'Cache-Control': CACHE_REVALIDATE,
            Location: `${encodePath(canonical)}/${new URL(req.url).search}`,
          },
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
          headers: { 'Cache-Control': NO_STORE, 'Content-Type': 'text/html;charset=utf-8' },
          status: 404,
        })
      }
      return new Response('Not Found', { headers: { 'Cache-Control': NO_STORE }, status: 404 })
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
  },
})

console.log(`listening on :${PORT}`)

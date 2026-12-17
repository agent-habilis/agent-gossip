import { beforeAll, describe, expect, test } from 'bun:test'
import { existsSync } from 'node:fs'
import { readdir } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'
import { EXACT_PATHS, WILDCARD_PATHS, methodExpression, pathExpression } from './allowlist.ts'

const OUT = fileURLToPath(new URL('../out', import.meta.url))

// Cloudflare's `strict wildcard`: `*` matches any run of characters, "/"
// included, the whole path has to match, and case matters.
function wildcard(pattern: string, path: string): boolean {
  const source = pattern
    .split('*')
    .map((part) => part.replace(/[.+?^${}()|[\]\\]/g, '\\$&'))
    .join('.*')
  return new RegExp(`^${source}$`, 's').test(path)
}

function allowed(path: string): boolean {
  return (EXACT_PATHS as readonly string[]).includes(path) || WILDCARD_PATHS.some((pattern) => wildcard(pattern, path))
}

async function files(dir: string, prefix = ''): Promise<string[]> {
  const found: string[] = []
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    if (entry.isDirectory()) found.push(...(await files(`${dir}/${entry.name}`, `${prefix}${entry.name}/`)))
    else found.push(`${prefix}${entry.name}`)
  }
  return found
}

// What server.test.ts writes into out/ and removes afterwards; a run that was
// killed leaves them behind, and they are not something the build writes. Exact
// files: a prefix would also hide a real file with a similar name.
const TEST_FIXTURES = ['__server-test__/page/index.html', '_next/static/__server-test__.js']

// A build is minutes (Next plus the wasm), so a missing out/ skips the tests
// that read it instead of failing every fresh checkout. The deploy step runs this
// with REQUIRE_OUT=1 after a build, so a deploy cannot pass without them.
const hasOut = existsSync(OUT)
if (!hasOut && process.env['REQUIRE_OUT'] === '1') {
  throw new Error(`${OUT} is missing and REQUIRE_OUT=1: run \`bun run build\` in packages/ first`)
}
if (!hasOut) console.warn(`skipping the out/ tests: build first with \`bun run build\` in packages/`)
const whenBuilt = hasOut ? test : test.skip

let built: string[] = []
beforeAll(async () => {
  if (!hasOut) return
  built = (await files(OUT)).filter((file) => !TEST_FIXTURES.includes(file))
})

describe('the allowlist matcher', () => {
  test('matches like strict wildcard', () => {
    expect(wildcard('/docs/*', '/docs/a/b/')).toBe(true)
    expect(wildcard('/docs/*', '/Docs/a')).toBe(false)
    expect(wildcard('/__next.*.txt', '/__next.docs.txt')).toBe(true)
    expect(wildcard('/__next.*.txt', '/__next.docs.txt.php')).toBe(false)
  })
})

describe('what the build writes', () => {
  whenBuilt('out/ has files', () => {
    expect(built.length).toBeGreaterThan(0)
  })

  whenBuilt('every file is an allowed URL', () => {
    const blocked: string[] = []
    for (const file of built) {
      const urls = [`/${file}`]
      if (file === 'index.html' || file.endsWith('/index.html')) {
        const folder = `/${file.slice(0, -'index.html'.length)}`
        urls.push(folder)
        // server.ts 308s the folder without its slash to the slashed URL.
        if (folder !== '/') urls.push(folder.slice(0, -1))
      }
      for (const url of urls) if (!allowed(url)) blocked.push(url)
    }
    expect(blocked).toEqual([])
  })
})

describe('urls', () => {
  test('a mesh join, the changelog redirect and the search index pass', () => {
    expect(allowed('/app/')).toBe(true)
    expect(allowed('/app')).toBe(true)
    expect(allowed('/docs/changelog')).toBe(true)
    expect(allowed('/docs/changelog/')).toBe(true)
    expect(allowed('/_pagefind/pagefind.js')).toBe(true)
    expect(allowed('/cdn-cgi/trace')).toBe(true)
  })

  test('the slashed folder URLs are listed whole', () => {
    for (const url of ['/app/', '/docs/', '/blog/']) expect(EXACT_PATHS as readonly string[]).toContain(url)
  })

  test('og.png passes, as the deployed build links it', () => {
    expect(allowed('/og.png')).toBe(true)
  })

  test('robots.txt passes, as the edge serves it', () => {
    expect(allowed('/robots.txt')).toBe(true)
  })

  test.each([
    '/.env',
    '/.git/config',
    '/wp-login.php',
    '/admin.php',
    '/.aws/credentials',
    '/server.ts',
    '/package.json',
    '/Robots.txt',
    '/video',
  ])('%s is blocked', (path) => {
    expect(allowed(path)).toBe(false)
  })
})

describe('the expressions', () => {
  test('no pattern contains **', () => {
    expect(WILDCARD_PATHS.some((pattern) => pattern.includes('**'))).toBe(false)
    expect(pathExpression()).not.toContain('**')
  })

  test('the path expression fits in 4096 characters', () => {
    expect(pathExpression().length).toBeLessThan(4096)
  })

  test('the path expression has the expected shape', () => {
    const expression = pathExpression()
    expect(expression.startsWith('(http.host eq "agent-gossip.com" and not (')).toBe(true)
    expect(expression.endsWith('))')).toBe(true)
    expect(expression).toContain('http.request.uri.path in {"/" "/index.html"')
    expect(expression).toContain('http.request.uri.path strict wildcard "/docs/*"')
  })

  test('the method expression', () => {
    expect(methodExpression()).toBe('http.host eq "agent-gossip.com" and not http.request.method in {"GET" "HEAD"}')
  })
})

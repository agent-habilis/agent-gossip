// The edge blocks every path that is not listed here, before it reaches the
// origin. allowlist.test.ts checks the list against everything `bun run build`
// writes to out/, so a new kind of file fails the test until it is listed.

export const HOST = 'agent-gossip.com'

/** Paths matched as a whole, with `in {...}`. */
export const EXACT_PATHS = [
  '/',
  '/index.html',
  '/index.txt',
  '/404',
  '/404.html',
  '/favicon.svg',
  '/og.svg',
  '/og-v2.png',
  // Not in out/: the deployed build's og:image and twitter:image are this file.
  // Keep it for good: links already shared on other sites keep pointing at
  // /og.png after the next deploy.
  '/og.png',
  // Not in out/: Cloudflare's managed robots.txt is served by the edge, and a
  // block here would stop it.
  '/robots.txt',
  // The pages, unslashed: server.ts 308s each to its slashed URL.
  '/_not-found',
  '/app',
  '/docs',
  '/blog',
  // The slashed folder URLs, so they do not rely on `*` matching nothing.
  '/app/',
  '/docs/',
  '/blog/',
] as const

/**
 * Patterns for `strict wildcard`, which is case-sensitive. `*` matches any
 * run of characters, "/" included. Never `**`: Cloudflare has no such token.
 */
export const WILDCARD_PATHS = [
  // The RSC payloads Next writes beside index.html.
  '/__next.*.txt',
  '/_next/*',
  // Cloudflare's own endpoints on the zone: the challenge platform, trace.
  '/cdn-cgi/*',
  '/_not-found/*',
  '/404/*',
  // Pagefind's search index and its scripts, from the postbuild step.
  '/_pagefind/*',
  '/app/*',
  // Includes /docs/changelog, which server.ts 308s to the GitHub releases.
  '/docs/*',
  '/blog/*',
  '/video/*',
] as const

/** The methods the site answers: it is read-only. */
export const METHODS = ['GET', 'HEAD'] as const

const quote = (value: string): string => `"${value}"`

/** The expression of the rule that blocks every path that is not listed. */
export function pathExpression(): string {
  const exact = `http.request.uri.path in {${EXACT_PATHS.map(quote).join(' ')}}`
  const wildcards = WILDCARD_PATHS.map((pattern) => `http.request.uri.path strict wildcard ${quote(pattern)}`)
  return `(http.host eq ${quote(HOST)} and not (${[exact, ...wildcards].join(' or ')}))`
}

/** The expression of the rule that blocks every method but GET and HEAD. */
export function methodExpression(): string {
  return `http.host eq ${quote(HOST)} and not http.request.method in {${METHODS.map(quote).join(' ')}}`
}

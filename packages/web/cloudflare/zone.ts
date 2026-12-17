// The desired Cloudflare config of the zone, as plain data. Nothing here talks
// to Cloudflare: the rules are in the shape of the rulesets API
// (`PUT /zones/{id}/rulesets/phases/{phase}/entrypoint`), keyed by zone name
// and then by phase, so a deploy step can replace each phase as it is.
import { HOST, methodExpression, pathExpression } from './allowlist.ts'

export interface Rule {
  ref: string
  description: string
  expression: string
  action: string
  action_parameters?: Record<string, unknown>
  ratelimit?: Record<string, unknown>
  enabled: true
}

export interface Zone {
  phases: Record<string, Rule[]>
  settings: Record<string, string | number | boolean>
  /** Tiered cache has its own API, so it is not one of `settings`. */
  smartTieredCache?: boolean
  /** The zone's URL normalization, its own API as well. */
  urlNormalization?: { scope: 'incoming' | 'both' | 'none'; type: 'cloudflare' | 'rfc3986' }
}

const quote = (value: string): string => `"${value}"`
const set = (values: readonly string[]): string => `{${values.map(quote).join(' ')}}`

// The allowlist matches the path after Cloudflare's URL normalization, which
// converts a backslash to "/", merges "//", decodes the unreserved characters (so %2e)
// and removes dot segments before the WAF custom rules run. Without it a path
// like "/docs/../.env" could pass "/docs/*". It does not decode %2f or %5c,
// and the origin still gets the original URL: server.ts refuses those.
// https://developers.cloudflare.com/rules/normalization/
const URL_NORMALIZATION = { scope: 'incoming', type: 'cloudflare' } as const

const SITE = `http.host eq ${quote(HOST)}`

export const ZONES: Record<string, Zone> = {
  [HOST]: {
    phases: {
      http_request_firewall_custom: [
        {
          ref: 'site-paths',
          description: 'Block every path of the site that is not in the allowlist',
          expression: pathExpression(),
          action: 'block',
          enabled: true,
        },
        {
          ref: 'site-methods',
          description: 'Block every method of the site but GET and HEAD',
          expression: methodExpression(),
          action: 'block',
          enabled: true,
        },
        {
          ref: 'other-hosts',
          description: 'Block every host that is not served here',
          // The zone has one proxied name, the apex. Not its dotted form: the
          // edge strips the trailing dot from http.host, and allowing it here
          // would let a dotted Host skip every site rule.
          expression: `not http.host in ${set([HOST])}`,
          action: 'block',
          enabled: true,
        },
      ],
      http_request_cache_settings: [
        {
          ref: 'site-cache',
          description: 'Cache the site at the edge for as long as the origin says',
          expression: SITE,
          action: 'set_cache_settings',
          action_parameters: {
            cache: true,
            edge_ttl: { mode: 'respect_origin' },
            browser_ttl: { mode: 'respect_origin' },
          },
          enabled: true,
        },
      ],
      http_request_transform: [
        {
          ref: 'site-strip-query',
          description: 'Drop the query string, so a random one cannot bypass the cache',
          // A rewrite is server-side, so the browser URL keeps its query and
          // the page still reads `mesh` from /app/?mesh=<id>. Only the unslashed
          // /app keeps its query at the origin: server.ts copies it into the
          // 308 to /app/?mesh=<id>. /cdn-cgi/ is Cloudflare's own endpoint and
          // is left alone.
          expression:
            `(${SITE} and http.request.uri.query ne "" and http.request.uri.path ne "/app" ` +
            'and not starts_with(http.request.uri.path, "/cdn-cgi/"))',
          action: 'rewrite',
          // No other route reads a query string. A future dynamic route that
          // needs its query must be excluded in this expression.
          action_parameters: { uri: { query: { value: '' } } },
          enabled: true,
        },
      ],
      http_response_headers_transform: [
        {
          ref: 'site-hsts',
          description: 'Send HSTS for the site',
          expression: SITE,
          action: 'rewrite',
          // No includeSubDomains: the zone has no subdomain to commit to HTTPS.
          action_parameters: {
            headers: { 'Strict-Transport-Security': { operation: 'set', value: 'max-age=31536000' } },
          },
          enabled: true,
        },
      ],
      http_request_dynamic_redirect: [
        {
          ref: 'site-https',
          description: 'Redirect plain HTTP to HTTPS, query included',
          expression: `(${SITE} and not ssl)`,
          action: 'redirect',
          action_parameters: {
            from_value: {
              status_code: 301,
              preserve_query_string: true,
              target_url: { expression: 'concat("https://", http.host, http.request.uri.path)' },
            },
          },
          enabled: true,
        },
      ],
      http_ratelimit: [
        {
          ref: 'site-rate',
          description: 'Rate limit the zone per colo and client IP',
          // On Free, a rate-limit expression may use only the path and verified
          // bot fields, not http.host, so the rule is zone-wide; the zone has
          // one host, and the path is always set.
          // https://developers.cloudflare.com/waf/rate-limiting-rules/#availability
          expression: 'http.request.uri.path ne ""',
          action: 'block',
          // Cached requests count too, and a docs page with its videos makes
          // many range requests, so the limit is 120 per 10 s. The period and
          // the timeout are the only values the Free plan accepts.
          ratelimit: {
            characteristics: ['cf.colo.id', 'ip.src'],
            period: 10,
            requests_per_period: 120,
            mitigation_timeout: 10,
          },
          enabled: true,
        },
      ],
    },
    settings: {
      // 0 respects the headers the origin sends.
      browser_cache_ttl: 0,
      min_tls_version: '1.2',
      ssl: 'strict',
      // Pinned to what the zone has today, so nobody turns it on in the
      // dashboard: the site has its own redirect rule, which keeps the query.
      always_use_https: 'off',
    },
    smartTieredCache: true,
    urlNormalization: { ...URL_NORMALIZATION },
  },
}

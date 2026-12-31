import meta from '../content/docs/_meta.ts'

export const GITHUB = 'https://github.com/agent-habilis/agent-gossip'
export const HOME = '/'
export const DOCS = '/docs/'
export const START = '/docs/getting-started/'
export const INSTALL = 'brew install agent-habilis/tap/agent-gossip && agent-gossip plug'
export const EXTERNAL = { target: '_blank', rel: 'noopener noreferrer' } as const

export const SIBLINGS = [
  ['agent-tunnel', 'https://agent-tunnel.net'],
  ['agent-graph', 'https://github.com/agent-habilis/agent-graph'],
  ['agent-inject', 'https://github.com/agent-habilis/agent-inject'],
] as const

/** The last group of the menus of the docs: outside links, and no pages of the site. */
export const DOC_LINKS = [
  ['GitHub', GITHUB],
  ['Changelog', `${GITHUB}/releases`],
  ['Discord', 'https://discord.gg/Y88YJwEeuZ'],
] as const

/** The pages of the docs. Their order and titles are the docs' own `_meta`. */
export const DOC_PAGES = Object.entries(meta).map(([key, title]) => {
  const slug = key === 'index' ? '' : key
  return { slug, title, href: slug ? `${DOCS}${slug}/` : DOCS }
})

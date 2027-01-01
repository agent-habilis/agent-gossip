import meta from '../content/docs/_meta.ts'

export const GITHUB = 'https://github.com/agent-habilis/agent-gossip'
export const HOME = '/'
export const DOCS = '/docs/'
export const START = '/docs/getting-started/'
export const INSTALL = 'brew install agent-habilis/tap/agent-gossip && agent-gossip plug'
export const EXTERNAL = { target: '_blank', rel: 'noopener noreferrer' } as const

/** The pages of the docs. Their order and titles are the docs' own `_meta`. */
export const DOC_PAGES = Object.entries(meta).map(([key, title]) => {
  const slug = key === 'index' ? '' : key
  return { slug, title, href: slug ? `${DOCS}${slug}/` : DOCS }
})

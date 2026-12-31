export const GITHUB = 'https://github.com/agent-habilis/agent-gossip'
export const DISCORD = 'https://discord.gg/Y88YJwEeuZ'
export const DOCS = '/docs/'
export const START = '/docs/getting-started/'
export const LICENSE = `${GITHUB}/blob/main/LICENSE`
export const INSTALL = 'brew install agent-habilis/tap/agent-gossip && agent-gossip plug'
export const EXTERNAL = { target: '_blank', rel: 'noopener noreferrer' } as const

export const SIBLINGS = [
  ['agent-graph', 'https://github.com/agent-habilis/agent-graph'],
  ['agent-inject', 'https://github.com/agent-habilis/agent-inject'],
  ['agent-share', 'https://github.com/agent-habilis/agent-share'],
  ['habilis-network', 'https://github.com/agent-habilis/habilis-network'],
  ['agent-habilis.com', 'https://agent-habilis.com'],
] as const

import { DISCORD, DOCS, EXTERNAL, GITHUB, LICENSE, SIBLINGS } from '../links.ts'

const LINKS = [
  ['GitHub', GITHUB],
  ['Discord', DISCORD],
  ['Docs', DOCS],
  ['License', LICENSE],
] as const

const list = (label: string, links: readonly (readonly [string, string])[]) => (
  <nav class="stack stack--sm" attrs={{ 'aria-label': label }}>
    <h2 class="eyebrow">{label}</h2>
    <div class="foot-links">
      {links.map(([name, href]) => (
        <a class="btn btn--sm" href={href} attrs={href.startsWith('/') ? {} : EXTERNAL}>
          {name}
        </a>
      ))}
    </div>
  </nav>
)

export const Footer = () => (
  <footer class="card span-12 site-footer">
    <img src="/logo/app-icon.svg" alt="" class="footer-icon" attrs={{ width: '72', height: '72', loading: 'lazy' }} />
    {list('Links', LINKS)}
    {list('agent-habilis', SIBLINGS)}
  </footer>
)

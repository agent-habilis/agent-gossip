import { DOCS, HOME } from '../links.ts'

// Only the first level of the site: home and docs, with a pill on the one that is open.
// The same markup as components/Shell.tsx, which is React.
export const SiteBar = ({ home }: { home?: boolean }) => {
  const current = home ? { 'aria-current': 'page' } : {}
  return (
    <header class="sitebar">
      <nav class="sitebar-box" attrs={{ 'aria-label': 'Main' }}>
        <a class="sitebar-name" href={HOME}>
          <img class="brand-mark" src="/logo/mark.svg" alt="" attrs={{ width: '36', height: '34' }} />
          agent-gossip
        </a>
        <a class="pill" href={HOME} attrs={current}>
          Home
        </a>
        <a class="pill" href={DOCS}>
          Docs
        </a>
      </nav>
    </header>
  )
}

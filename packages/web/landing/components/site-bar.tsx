import { DOC_PAGES, DOCS, HOME } from '../links.ts'

// Only the first level of the site: home and docs, with a pill on the one that is open.
// The same markup as components/{Shell,SiteMenu}.tsx, which are React.
export const SiteBar = ({ home }: { home?: boolean }) => {
  const current = home ? { 'aria-current': 'page' } : {}
  return (
    <header class="sitebar">
      <nav class="sitebar-box" attrs={{ 'aria-label': 'Main' }}>
        <a class="sitebar-name" href={HOME}>
          <img class="brand-mark" src="/logo/mark.svg" alt="" attrs={{ width: '38', height: '32' }} />
          agent-gossip
        </a>
        <a class="pill sitebar-link" href={HOME} attrs={current}>
          Home
        </a>
        <a class="pill sitebar-link" href={DOCS}>
          Docs
        </a>
        <details class="site-menu">
          <summary class="icon-btn" attrs={{ 'aria-label': 'Menu' }}>
            <span class="i i-menu" attrs={{ 'aria-hidden': 'true' }} />
          </summary>
          <div class="site-menu-panel">
            <a class="pill" href={HOME} attrs={current}>
              Home
            </a>
            <hr class="rule" />
            <span class="eyebrow">Docs</span>
            {DOC_PAGES.map(({ href, title }) => (
              <a class="pill" href={href}>
                {title}
              </a>
            ))}
          </div>
        </details>
      </nav>
    </header>
  )
}

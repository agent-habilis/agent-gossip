import { DISCORD, DOCS, EXTERNAL, GITHUB } from '../links.ts'

export const SiteBar = () => (
  <header class="sitebar">
    <nav class="sitebar-box" attrs={{ 'aria-label': 'Main' }}>
      <a class="sitebar-name" href="/">
        <img class="brand-mark" src="/logo/mark.svg" alt="" attrs={{ width: '38', height: '32' }} />
        agent-gossip
      </a>
      <span class="sitebar-links row row--tight">
        <a class="pill" href="/#install">
          Install
        </a>
        <a class="pill" href="/#demo">
          Demo
        </a>
        <a class="pill" href="/#features">
          Features
        </a>
        <a class="pill" href={DISCORD} attrs={EXTERNAL}>
          Discord
        </a>
      </span>
      <a class="btn btn--ghost" href={GITHUB} attrs={EXTERNAL}>
        GitHub
      </a>
      <a class="btn btn--primary" href={DOCS}>
        Docs
      </a>
    </nav>
  </header>
)

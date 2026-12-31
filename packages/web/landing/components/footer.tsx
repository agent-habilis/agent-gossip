import { EXTERNAL, SIBLINGS } from '../links.ts'

// The footer of every agent-habilis site, as agent-tunnel.net draws it.
export const Footer = () => (
  <footer class="card row row--wrap row--between site-footer">
    <a class="row habilis-link" href="https://agent-habilis.com" attrs={EXTERNAL}>
      <img class="habilis-logo" src="/logo/agent-habilis.svg" alt="" />
      <span class="stack stack--tight">
        <span class="strong">agent-habilis</span>
        <span class="label quiet">primitives for agents</span>
      </span>
    </a>
    <nav class="foot-links" attrs={{ 'aria-label': 'agent-habilis' }}>
      {SIBLINGS.map(([name, href]) => (
        <a class="btn btn--sm" href={href} attrs={EXTERNAL}>
          {name}
        </a>
      ))}
    </nav>
  </footer>
)

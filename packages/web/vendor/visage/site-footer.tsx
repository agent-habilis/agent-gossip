/** @jsxImportSource visage-dom */
/**
 * The footer of every agent-habilis site: the logo and the name, which link to
 * agent-habilis.com, and the other projects. The page puts it last, and `class`
 * places it in the layout of that page. Its look is `.site-footer` in system.css.
 *
 * The line above is for a site that bundles this file from node_modules: there
 * Bun does not read the JSX options that a tsconfig gets through `extends`.
 */

import { component, svg } from 'visage-dom'

export type SiteName = 'agent-gossip' | 'agent-graph' | 'agent-inject' | 'agent-share' | 'agent-tunnel'

/** The projects, in the order shown. agent-share is not shown for now: to show it, add its line. */
const PROJECTS: readonly (readonly [SiteName, string])[] = [
  ['agent-gossip', 'https://agent-gossip.com'],
  ['agent-graph', 'https://github.com/agent-habilis/agent-graph'],
  ['agent-inject', 'https://github.com/agent-habilis/agent-inject'],
  ['agent-tunnel', 'https://agent-tunnel.net'],
]

/** The figure of the logo, on a grid of 16 by 16. */
const FIGURE =
  'M10 7h2v1h-2zM9 8h4v1h-4zM7 9h7v1h-7zM10 10h2v1h-2zM13 10h1v1h-1zM10 11h2v1h-2zM9 12h1v1h-1zM12 12h1v1h-1zM9 13h1v1h-1zM12 13h1v1h-1z'

export interface SiteFooterProps {
  /** The site that the footer stands on. It is left out of the projects. */
  site: SiteName
  class?: string
}

export const SiteFooter = component<SiteFooterProps>(function* SiteFooter(props) {
  yield () => (
    <footer class={`card row row--wrap row--between site-footer${props.class ? ` ${props.class}` : ''}`}>
      <a class="row habilis-link" href="https://agent-habilis.com" target="_blank" rel="noopener noreferrer">
        {/* Hidden: the name of the link is the text beside it. */}
        {svg.svg(
          { class: 'habilis-logo', viewBox: '0 0 16 16', attrs: { 'aria-hidden': 'true' } },
          svg.rect({ width: 16, height: 16, rx: 3.5, fill: '#414141' }),
          svg.rect({ x: 2, y: 2, width: 4, height: 12, rx: 0.75, fill: '#fefefe' }),
          svg.path({ d: FIGURE, fill: '#b8b8b8', 'shape-rendering': 'crispEdges' }),
        )}
        <span class="stack stack--tight">
          <span class="strong">agent-habilis</span>
          <span class="label quiet">primitives for agents</span>
        </span>
      </a>
      <nav class="foot-links" attrs={{ 'aria-label': 'agent-habilis' }}>
        {PROJECTS.filter(([name]) => name !== props.site).map(([name, href]) => (
          <a class="btn btn--sm" href={href} target="_blank" rel="noopener noreferrer">
            {name}
          </a>
        ))}
      </nav>
    </footer>
  )
})

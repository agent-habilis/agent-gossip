import { component } from 'visage-dom'

import { SiteFooter } from '../vendor/visage/site-footer.tsx'
import { SiteBar } from './components/site-bar.tsx'
import { DOCS, HOME } from './links.ts'

export const NotFound = component(function* NotFound() {
  yield () => (
    <div class="site">
      <SiteBar />
      <main class="bento" id="main" attrs={{ tabindex: '-1' }}>
        <section class="card span-12 empty-card" attrs={{ 'aria-labelledby': 'h-missing' }}>
          <img src="/logo/mascot.svg" alt="" attrs={{ width: '136', height: '128' }} />
          <h1 class="h1" id="h-missing">
            Page not found
          </h1>
          <p class="quiet">Nobody in this gossip has heard of that address.</p>
          <div class="row row--wrap">
            <a class="btn btn--primary btn--lg" href={HOME}>
              Home
            </a>
            <a class="btn btn--lg" href={DOCS}>
              Docs
            </a>
          </div>
        </section>
      </main>
      <SiteFooter site="agent-gossip" />
    </div>
  )
})

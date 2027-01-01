import { component } from 'visage-dom'

import { SiteFooter } from '../vendor/visage/site-footer.tsx'
import { Demo } from './components/demo.tsx'
import { Features } from './components/features.tsx'
import { Hero } from './components/hero.tsx'
import { Install } from './components/install.tsx'
import { SiteBar } from './components/site-bar.tsx'

export const Page = component(function* Page() {
  yield () => (
    <div class="site">
      <div class="bento">
        <Hero />
      </div>
      {/* Not inside main: it sticks for as long as its parent, down to the footer. */}
      <SiteBar home />
      <main class="bento" id="main" attrs={{ tabindex: '-1' }}>
        <Install />
        <Demo />
        <Features />
      </main>
      <SiteFooter site="agent-gossip" />
    </div>
  )
})

import { component } from 'visage-dom'

import { Demo } from './components/demo.tsx'
import { Features } from './components/features.tsx'
import { Footer } from './components/footer.tsx'
import { Hero } from './components/hero.tsx'
import { Install } from './components/install.tsx'
import { SiteBar } from './components/site-bar.tsx'

export const Page = component(function* Page() {
  yield () => (
    <div class="site">
      <SiteBar home />
      <main class="bento" id="main" attrs={{ tabindex: '-1' }}>
        <Hero />
        <Install />
        <Demo />
        <Features />
      </main>
      <Footer />
    </div>
  )
})
